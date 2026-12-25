//! External reference replacement across SolidWorks XML and binary streams.
//!
//! SolidWorks finds referenced documents through the paths in `Header2`.
//! `SwDocMgrTempStorage/ReplaceRef` tells it to update the paths in the model data.
//! The other streams are updated for readers of the file:
//! - `swXmlContents/COMPINSTANCETREE` (`swPath="..."` attributes)
//! - `swXmlContents/KeyWords` (`<View ...>path</View>` text nodes)
//! - `docProps/ISolidWorksInformation.xml` and other binary streams

use roxmltree::Document as XmlDocument;

use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};
use crate::internal::property_writer::{push_xml_escaped, validate_xml_text};

/// Longer strings have a different length field, which `SolidWorks` was never seen to write.
const MAX_PATH_UNITS: usize = 254;

/// Summary of how many external reference occurrences were replaced per stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ReferenceReplacementReport {
    /// Replacements made in `swXmlContents/COMPINSTANCETREE`.
    pub compinstancetree_hits: usize,
    /// Replacements made in `swXmlContents/KeyWords`.
    pub keywords_hits: usize,
    /// Replacements made in `SwDocMgrTempStorage/ReplaceRef`.
    pub replace_ref_hits: usize,
    /// Replacements made in `Header2`.
    pub header2_hits: usize,
    /// Replacements made in `Contents/Config-*-ModelHeader`.
    pub model_header_hits: usize,
    /// Replacements made in `Contents/DisplayLists`.
    pub display_lists_hits: usize,
    /// Replacements made in `SwDocContentMgr/SwDocContentMgrInfo`.
    pub doc_content_mgr_hits: usize,
    /// Replacements made in `Contents/Definition`.
    pub definition_hits: usize,
    /// Replacements made in `Contents/VBLists`.
    pub vblists_hits: usize,
    /// Replacements made in `docProps/ISolidWorksInformation.xml`.
    pub sw_info_hits: usize,
}

impl ReferenceReplacementReport {
    /// Returns the total number of replaced reference occurrences across all streams.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.compinstancetree_hits
            .saturating_add(self.keywords_hits)
            .saturating_add(self.replace_ref_hits)
            .saturating_add(self.header2_hits)
            .saturating_add(self.model_header_hits)
            .saturating_add(self.display_lists_hits)
            .saturating_add(self.doc_content_mgr_hits)
            .saturating_add(self.definition_hits)
            .saturating_add(self.vblists_hits)
            .saturating_add(self.sw_info_hits)
    }
}

/// A checked replacement of one reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replacement<'a> {
    /// Path as stored in `Header2`.
    pub(crate) old_path: String,
    pub(crate) new_path: &'a str,
    /// Whether no other reference has the file name of `old_path`.
    pub(crate) has_unique_name: bool,
}

impl<'a> Replacement<'a> {
    /// Finds the reference in `Header2`. `old_path` is compared without regard to case;
    /// without an exact match, a reference with the same file name is used.
    ///
    /// Returns `None` if there is no such reference.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `new_path` is not a valid path, if the extensions
    /// differ, or if several references have the file name.
    pub(crate) fn resolve(
        header2: &[u8],
        old_path: &str,
        new_path: &'a str,
    ) -> Result<Option<Self>> {
        validate_new_path(new_path)?;
        if !same_text(file_extension(old_path), file_extension(new_path)) {
            return Err(Error::InvalidArgument {
                reason: "old and new path must have the same extension".to_owned(),
            });
        }
        let mut references: Vec<String> = Vec::new();
        for path in model_paths(header2) {
            if !references.iter().any(|known| same_text(known, &path)) {
                references.push(path);
            }
        }
        let same_name: Vec<&String> = references
            .iter()
            .filter(|path| same_text(windows_file_name(path), windows_file_name(old_path)))
            .collect();
        let has_unique_name = same_name.len() == 1;
        let exact = same_name.iter().find(|path| same_text(path, old_path));
        let stored = match (exact, same_name.first()) {
            (Some(path), _) => path,
            (None, None) => return Ok(None),
            (None, Some(path)) if has_unique_name => path,
            (None, Some(_)) => {
                return Err(Error::InvalidArgument {
                    reason: format!(
                        "several references have the file name '{}'",
                        windows_file_name(old_path)
                    ),
                });
            }
        };
        Ok(Some(Self {
            old_path: (*stored).clone(),
            new_path,
            has_unique_name,
        }))
    }

    /// Returns the replacement for a path or bare file name in an XML stream. Its folder can
    /// differ from that in `Header2`.
    fn for_xml(&self, value: &str) -> Option<&'a str> {
        let name = windows_file_name(value);
        let matches = if self.has_unique_name {
            same_text(name, windows_file_name(&self.old_path))
        } else {
            same_text(value, &self.old_path)
        };
        matches.then(|| {
            if name.len() == value.len() {
                windows_file_name(self.new_path)
            } else {
                self.new_path
            }
        })
    }
}

fn validate_new_path(path: &str) -> Result<()> {
    validate_xml_text("new_path", path)?;
    let mut chars = path.chars();
    let has_drive =
        chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && path.get(1..3) == Some(r":\");
    // The colon after the drive letter is the only one allowed.
    let rest = if has_drive {
        path.get(2..).unwrap_or("")
    } else {
        path
    };
    if !is_model_path(path)
        || path.encode_utf16().count() > MAX_PATH_UNITS
        || rest.contains(['/', '"', '<', '>', '|', '?', '*', ':', '\t', '\r', '\n'])
    {
        return Err(Error::InvalidArgument {
            reason: format!(
                "'{path}' is not an absolute Windows path of a part or assembly with at most \
                 {MAX_PATH_UNITS} characters"
            ),
        });
    }
    Ok(())
}

/// Returns `true` for absolute paths of parts and assemblies.
fn is_model_path(path: &str) -> bool {
    let absolute = path.starts_with(r"\\")
        || (path.starts_with(|c: char| c.is_ascii_alphabetic()) && path.get(1..3) == Some(r":\"));
    let extension = file_extension(path);
    absolute
        && windows_file_name(path).len() > extension.len()
        && (extension.eq_ignore_ascii_case(".sldprt") || extension.eq_ignore_ascii_case(".sldasm"))
}

/// Returns the paths of parts and assemblies among the MFC strings of a stream.
fn model_paths(data: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut cursor = 0usize;
    while cursor < data.len() {
        if let Some((text, consumed)) = read_mfc_cstring(data, cursor)
            && is_model_path(&text)
        {
            paths.push(text);
            cursor = cursor.saturating_add(consumed);
        } else {
            cursor = cursor.saturating_add(1);
        }
    }
    paths
}

/// Compares without regard to the case of ASCII and Latin-1 letters.
fn same_text(a: &str, b: &str) -> bool {
    a.chars().map(fold_char).eq(b.chars().map(fold_char))
}

fn fold_char(c: char) -> char {
    match c {
        'A'..='Z' | 'À'..='Ö' | 'Ø'..='Þ' => c.to_lowercase().next().unwrap_or(c),
        _ => c,
    }
}

/// Replaces `swPath="..."` attributes of files in `swXmlContents/COMPINSTANCETREE`.
pub(crate) fn replace_compinstancetree_path(
    xml_bytes: &[u8],
    replacement: &Replacement<'_>,
) -> (Vec<u8>, usize) {
    let Ok(text) = std::str::from_utf8(xml_bytes) else {
        return (xml_bytes.to_vec(), 0);
    };
    let needle = "swPath=\"";
    let mut out = String::with_capacity(text.len());
    let mut hits = 0usize;
    let mut parts = text.split(needle);
    out.push_str(parts.next().unwrap_or(""));
    for part in parts {
        out.push_str(needle);
        if let Some((value, rest)) = part.split_once('"')
            && let Some(new_value) = replacement.for_xml(&unescape_xml_basic(value))
        {
            push_xml_escaped(&mut out, new_value);
            out.push('"');
            out.push_str(rest);
            hits = hits.saturating_add(1);
        } else {
            out.push_str(part);
        }
    }
    (out.into_bytes(), hits)
}

/// Replaces `<View>...</View>` text nodes in `swXmlContents/KeyWords`, preserving any leading
/// binary prefix bytes before `<`.
pub(crate) fn replace_keywords_path(
    stream_bytes: &[u8],
    replacement: &Replacement<'_>,
) -> (Vec<u8>, usize) {
    let unchanged = || (stream_bytes.to_vec(), 0);
    let Some((prefix, xml)) = stream_bytes
        .iter()
        .position(|&b| b == b'<')
        .and_then(|offset| stream_bytes.split_at_checked(offset))
    else {
        return unchanged();
    };
    let Ok(text) = std::str::from_utf8(xml) else {
        return unchanged();
    };
    let Ok(doc) = XmlDocument::parse(text) else {
        return unchanged();
    };
    let edits: Vec<(std::ops::Range<usize>, &str)> = doc
        .descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "View")
        .flat_map(|view| view.children().filter(roxmltree::Node::is_text))
        .filter_map(|node| {
            let new_value = replacement.for_xml(node.text()?.trim())?;
            Some((node.range(), new_value))
        })
        .collect();
    let mut patched = text.to_owned();
    for (range, new_value) in edits.iter().rev() {
        let mut escaped = String::new();
        push_xml_escaped(&mut escaped, new_value);
        patched.replace_range(range.clone(), &escaped);
    }
    let mut out = prefix.to_vec();
    out.extend_from_slice(patched.as_bytes());
    (out, edits.len())
}

/// Replaces ASCII case-insensitive occurrences of `old_path` (in raw or XML-escaped form)
/// inside `docProps/ISolidWorksInformation.xml`.
pub(crate) fn replace_sw_information_path(
    xml_bytes: &[u8],
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let Ok(text) = std::str::from_utf8(xml_bytes) else {
        return (xml_bytes.to_vec(), 0);
    };
    let mut escaped_old = String::new();
    push_xml_escaped(&mut escaped_old, old_path);
    let mut escaped_new = String::new();
    push_xml_escaped(&mut escaped_new, new_path);

    let needle = escaped_old.as_bytes();
    if needle.is_empty() {
        return (xml_bytes.to_vec(), 0);
    }
    let hay = text.as_bytes();
    let mut out = Vec::with_capacity(hay.len());
    let mut cursor = 0usize;
    let mut hits = 0usize;

    while cursor < hay.len() {
        if hay
            .get(cursor..cursor.saturating_add(needle.len()))
            .is_some_and(|w| w.eq_ignore_ascii_case(needle))
        {
            out.extend_from_slice(escaped_new.as_bytes());
            cursor = cursor.saturating_add(needle.len());
            hits = hits.saturating_add(1);
        } else {
            if let Some(&b) = hay.get(cursor) {
                out.push(b);
            }
            cursor = cursor.saturating_add(1);
        }
    }
    (out, hits)
}

/// Replaces the MFC strings equal to `old_path`. Strings with the file name without extension
/// directly before a path or behind it (after a 2-byte tag) are updated as well.
pub(crate) fn replace_binary_path(data: &[u8], old_path: &str, new_path: &str) -> (Vec<u8>, usize) {
    let new_units: Vec<u16> = new_path.encode_utf16().collect();
    let old_stem = windows_file_stem(old_path);
    let new_stem: Vec<u16> = windows_file_stem(new_path).encode_utf16().collect();
    let mut stem_before = Vec::new();
    write_mfc_cstring(
        &mut stem_before,
        &old_stem.encode_utf16().collect::<Vec<u16>>(),
    );

    let mut out = Vec::with_capacity(data.len());
    let mut cursor = 0usize;
    let mut hits = 0usize;
    while let Some(&byte) = data.get(cursor) {
        let consumed = match read_mfc_cstring(data, cursor) {
            Some((text, consumed)) if same_text(&text, old_path) => consumed,
            _ => {
                out.push(byte);
                cursor = cursor.saturating_add(1);
                continue;
            }
        };
        if out.ends_with(&stem_before) {
            out.truncate(out.len().saturating_sub(stem_before.len()));
            write_mfc_cstring(&mut out, &new_stem);
        }
        write_mfc_cstring(&mut out, &new_units);
        cursor = cursor.saturating_add(consumed);
        hits = hits.saturating_add(1);

        let behind_tag = cursor.saturating_add(2);
        if let Some((text, consumed)) = read_mfc_cstring(data, behind_tag)
            && same_text(&text, old_stem)
        {
            out.extend_from_slice(data.get(cursor..behind_tag).unwrap_or(&[]));
            write_mfc_cstring(&mut out, &new_stem);
            cursor = behind_tag.saturating_add(consumed);
        }
    }
    (out, hits)
}

/// Creates or updates `SwDocMgrTempStorage/ReplaceRef` in the exact binary format
/// written by SolidWorks DocumentManager `ReplaceReference`:
/// `u32 LE pair_count` followed by `(old_path, new_path)` MFC Unicode `CString` pairs.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if an existing stream is damaged.
pub(crate) fn upsert_replace_ref_stream(
    existing: Option<&[u8]>,
    old_path: &str,
    new_path: &str,
) -> Result<Vec<u8>> {
    let mut pairs = match existing {
        None | Some([]) => Vec::new(),
        Some(bytes) => parse_replace_ref_pairs(bytes).ok_or_else(|| Error::InvalidFormat {
            reason: "damaged stream SwDocMgrTempStorage/ReplaceRef".to_owned(),
        })?,
    };
    // An earlier replacement by old_path now leads to new_path directly, because the model
    // data still has the earlier path.
    let mut updated = false;
    for (_, target) in &mut pairs {
        if same_text(target, old_path) {
            new_path.clone_into(target);
            updated = true;
        }
    }
    if !updated {
        pairs.push((old_path.to_owned(), new_path.to_owned()));
    }
    pairs.retain(|(old, new)| !same_text(old, new));
    Ok(encode_replace_ref_pairs(&pairs))
}

fn windows_file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Returns the extension with its dot, or an empty string.
fn file_extension(path: &str) -> &str {
    let name = windows_file_name(path);
    name.rfind('.')
        .and_then(|dot| name.get(dot..))
        .unwrap_or("")
}

fn windows_file_stem(path: &str) -> &str {
    let name = windows_file_name(path);
    name.strip_suffix(file_extension(path)).unwrap_or(name)
}

fn read_mfc_cstring_len(data: &[u8], pos: usize) -> Option<(usize, usize)> {
    if data.get(pos..pos.checked_add(3)?) != Some([0xFF, 0xFE, 0xFF].as_slice()) {
        return None;
    }
    let len_byte = *data.get(pos.checked_add(3)?)?;
    if len_byte < 0xFF {
        Some((usize::from(len_byte), 4))
    } else {
        let len_u16 = read_u16_le_at(data, pos.checked_add(4)?)?;
        Some((usize::from(len_u16), 6))
    }
}

fn read_mfc_cstring(data: &[u8], pos: usize) -> Option<(String, usize)> {
    let (units_len, header_len) = read_mfc_cstring_len(data, pos)?;
    let byte_len = units_len.checked_mul(2)?;
    let text_start = pos.checked_add(header_len)?;
    let text_end = text_start.checked_add(byte_len)?;
    if text_end > data.len() {
        return None;
    }
    let mut units = Vec::with_capacity(units_len);
    for i in 0..units_len {
        units.push(read_u16_le_at(
            data,
            text_start.saturating_add(i.saturating_mul(2)),
        )?);
    }
    let s = String::from_utf16(&units).ok()?;
    Some((s, header_len.saturating_add(byte_len)))
}

fn write_mfc_cstring(out: &mut Vec<u8>, units: &[u16]) {
    out.extend_from_slice(&[0xFF, 0xFE, 0xFF]);
    if let Ok(len_u8) = u8::try_from(units.len())
        && len_u8 < 0xFF
    {
        out.push(len_u8);
    } else {
        out.push(0xFF);
        let len_u16 = u16::try_from(units.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&len_u16.to_le_bytes());
    }
    for &u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

fn parse_replace_ref_pairs(data: &[u8]) -> Option<Vec<(String, String)>> {
    let count = usize::try_from(read_u32_le_at(data, 0)?).ok()?;
    let mut pos = 4usize;
    let mut pairs = Vec::new();
    for _ in 0..count {
        let (old_s, c1) = read_mfc_cstring(data, pos)?;
        pos = pos.checked_add(c1)?;
        let (new_s, c2) = read_mfc_cstring(data, pos)?;
        pos = pos.checked_add(c2)?;
        pairs.push((old_s, new_s));
    }
    if pos == data.len() { Some(pairs) } else { None }
}

fn encode_replace_ref_pairs(pairs: &[(String, String)]) -> Vec<u8> {
    let count_u32 = u32::try_from(pairs.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(4usize.saturating_add(pairs.len().saturating_mul(128)));
    out.extend_from_slice(&count_u32.to_le_bytes());
    for (old_s, new_s) in pairs {
        let old_units: Vec<u16> = old_s.encode_utf16().collect();
        let new_units: Vec<u16> = new_s.encode_utf16().collect();
        write_mfc_cstring(&mut out, &old_units);
        write_mfc_cstring(&mut out, &new_units);
    }
    out
}

fn unescape_xml_basic(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mfc(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        write_mfc_cstring(&mut out, &text.encode_utf16().collect::<Vec<u16>>());
        out
    }

    fn resolve<'a>(paths: &[&str], old: &str, new: &'a str) -> Result<Option<Replacement<'a>>> {
        let header: Vec<u8> = paths.iter().flat_map(|path| mfc(path)).collect();
        Replacement::resolve(&header, old, new)
    }

    #[test]
    fn resolves_references_by_path_or_unique_name() {
        let paths = [
            r"C:\1\a.SLDPRT",
            r"C:\2\a.SLDPRT",
            r"C:\1\Ö.SLDPRT",
            r"C:\1\D.SLDDRW",
        ];
        let new = r"D:\x.sldprt";
        let found = resolve(&paths, r"c:\2\A.sldprt", new).unwrap().unwrap();
        assert_eq!(found.old_path, paths[1]);
        assert!(!found.has_unique_name);
        let found = resolve(&paths, "ö.sldprt", new).unwrap().unwrap();
        assert_eq!(found.old_path, paths[2]);
        assert!(found.has_unique_name);
        assert!(resolve(&paths, "a.sldprt", new).is_err());
        assert_eq!(resolve(&paths, r"C:\1\b.sldprt", new).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_new_paths() {
        let long = |length: usize| format!(r"C:\{}.sldprt", "x".repeat(length - 10));
        let old = r"C:\a.SLDPRT";
        assert!(resolve(&[old], old, &long(254)).unwrap().is_some());
        for new in [
            "",
            "b.sldprt",
            "C:b.sldprt",
            r"C:\.sldprt",
            r"C:\b.txt",
            r"C:\b.sldasm",
            r"C:\b?.sldprt",
            r"C:\x:b.sldprt",
            r"C:\b/c.sldprt",
            &long(255),
        ] {
            assert!(resolve(&[old], old, new).is_err(), "{new}");
        }
    }

    #[test]
    fn replaces_paths_in_xml_with_other_folders() {
        let replacement = resolve(&[r"C:\old\a&b.SLDPRT"], "a&b.sldprt", r"D:\R&D\c.sldprt")
            .unwrap()
            .unwrap();
        let xml =
            br#"<h><swFile swPath="C:\else\A&amp;B.SLDPRT"/><swFile swPath="C:\b.SLDPRT"/></h>"#;
        let (patched, hits) = replace_compinstancetree_path(xml, &replacement);
        assert_eq!(hits, 1);
        assert_eq!(
            String::from_utf8(patched).unwrap(),
            r#"<h><swFile swPath="D:\R&amp;D\c.sldprt"/><swFile swPath="C:\b.SLDPRT"/></h>"#
        );
        let keywords =
            b"\x86<K><View>a&amp;b.sldprt</View><View/><View>C:\\x\\a&amp;b.sldprt</View></K>";
        let (patched, hits) = replace_keywords_path(keywords, &replacement);
        assert_eq!(hits, 2);
        assert_eq!(
            patched,
            b"\x86<K><View>c.sldprt</View><View/><View>D:\\R&amp;D\\c.sldprt</View></K>"
        );
    }

    #[test]
    fn replaces_whole_strings_with_neighbouring_stems() {
        let (old, new) = (r"C:\p1.SLDPRT", r"C:\new\Größe.SLDPRT");
        let data = |path: &str, stem: &str| {
            [
                mfc(stem),
                mfc(path),
                vec![0x44, 0x80],
                mfc(stem),
                mfc(r"C:\p1.SLDPRT.bak"),
            ]
            .concat()
        };
        let (patched, hits) = replace_binary_path(&data(old, "p1"), old, new);
        assert_eq!(hits, 1);
        assert_eq!(patched, data(new, "Größe"));
    }

    #[test]
    fn creates_and_chains_replace_ref_pairs() {
        let (a, b, c) = (r"C:\a.SLDPRT", r"C:\b.SLDPRT", r"C:\c.SLDPRT");
        let pair = |x: &str, y: &str| Some(vec![(x.to_owned(), y.to_owned())]);
        let first = upsert_replace_ref_stream(None, a, b).unwrap();
        assert_eq!(first, [vec![1, 0, 0, 0], mfc(a), mfc(b)].concat());
        let second = upsert_replace_ref_stream(Some(&first), b, c).unwrap();
        assert_eq!(parse_replace_ref_pairs(&second), pair(a, c));
        let reverted = upsert_replace_ref_stream(Some(&second), c, a).unwrap();
        assert_eq!(parse_replace_ref_pairs(&reverted), Some(Vec::new()));
        assert!(upsert_replace_ref_stream(first.get(..20), a, b).is_err());
    }
}
