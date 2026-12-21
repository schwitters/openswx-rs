//! External reference replacement across SolidWorks XML and binary streams.
//!
//! Supports updating Windows document paths in:
//! - `swXmlContents/COMPINSTANCETREE` (`swPath="..."` attributes)
//! - `swXmlContents/KeyWords` (`<View ...>path</View>` text nodes)
//! - `SwDocMgrTempStorage/ReplaceRef` and `Header2` (UTF-16LE binary paths)

use roxmltree::Document as XmlDocument;

use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};
use crate::internal::property_writer::push_xml_escaped;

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

/// Replaces `swPath="..."` attribute values matching `old_path` (ASCII case-insensitively)
/// in `swXmlContents/COMPINSTANCETREE`, preserving all other bytes unchanged.
pub(crate) fn replace_compinstancetree_path(
    xml_bytes: &[u8],
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let Ok(text) = std::str::from_utf8(xml_bytes) else {
        return (xml_bytes.to_vec(), 0);
    };
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut hits = 0usize;
    let needle = "swPath=\"";

    while let Some(tail) = text.get(cursor..) {
        let Some(rel) = tail.find(needle) else {
            out.push_str(tail);
            break;
        };
        let val_start = cursor.saturating_add(rel).saturating_add(needle.len());
        let Some(after_open) = text.get(val_start..) else {
            out.push_str(tail);
            break;
        };
        let Some(rel_end) = after_open.find('"') else {
            out.push_str(tail);
            break;
        };
        let val_end = val_start.saturating_add(rel_end);
        let prefix = text.get(cursor..val_start).unwrap_or("");
        let current_val = text.get(val_start..val_end).unwrap_or("");
        out.push_str(prefix);

        if unescape_xml_basic(current_val).eq_ignore_ascii_case(old_path) {
            push_xml_escaped(&mut out, new_path);
            hits = hits.saturating_add(1);
        } else {
            out.push_str(current_val);
        }
        cursor = val_end;
    }

    (out.into_bytes(), hits)
}

/// Replaces `<View>...</View>` text nodes matching `old_path` (ASCII case-insensitively)
/// in `swXmlContents/KeyWords`, preserving any leading binary prefix bytes before `<`.
pub(crate) fn replace_keywords_path(
    stream_bytes: &[u8],
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let Some(xml_offset) = stream_bytes.iter().position(|&b| b == b'<') else {
        return (stream_bytes.to_vec(), 0);
    };
    let prefix = stream_bytes.get(..xml_offset).unwrap_or(&[]);
    let xml_slice = stream_bytes.get(xml_offset..).unwrap_or(&[]);
    let Ok(text) = std::str::from_utf8(xml_slice) else {
        return (stream_bytes.to_vec(), 0);
    };
    let Ok(doc) = XmlDocument::parse(text) else {
        return (stream_bytes.to_vec(), 0);
    };

    let old_bare = windows_file_name(old_path);
    let new_bare = windows_file_name(new_path);
    let old_has_dir = old_bare.len() < old_path.len();

    let mut replacements: Vec<(std::ops::Range<usize>, &str)> = Vec::new();
    for node in doc.descendants() {
        if node.is_element() && node.tag_name().name() == "View" {
            for child in node.children().filter(|c| c.is_text()) {
                let Some(t) = child.text() else {
                    continue;
                };
                let trimmed = t.trim();
                if trimmed.eq_ignore_ascii_case(old_path) {
                    replacements.push((child.range(), new_path));
                } else if old_has_dir
                    && !old_bare.is_empty()
                    && !new_bare.is_empty()
                    && trimmed.eq_ignore_ascii_case(old_bare)
                {
                    replacements.push((child.range(), new_bare));
                }
            }
        }
    }
    if replacements.is_empty() {
        return (stream_bytes.to_vec(), 0);
    }

    let mut patched = text.to_owned();
    let hits = replacements.len();
    for (range, replacement) in replacements.into_iter().rev() {
        if range.start <= range.end && range.end <= patched.len() {
            let mut escaped = String::new();
            push_xml_escaped(&mut escaped, replacement);
            patched.replace_range(range, &escaped);
        }
    }

    let mut out = Vec::with_capacity(prefix.len().saturating_add(patched.len()));
    out.extend_from_slice(prefix);
    out.extend_from_slice(patched.as_bytes());
    (out, hits)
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

/// Replaces UTF-16LE occurrences of `old_path` (ASCII case-insensitively) in `Header2`,
/// and also updates any immediately following MFC stem string (`<2B tag> FF FE FF <len> <stem>`)
/// to match the SolidWorks DocumentManager `ReplaceReference` layout.
pub(crate) fn replace_header2_path(
    data: &[u8],
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let old_units: Vec<u16> = old_path.encode_utf16().collect();
    if old_units.is_empty() {
        return (data.to_vec(), 0);
    }
    let old_byte_len = old_units.len().saturating_mul(2);
    let new_units: Vec<u16> = new_path.encode_utf16().collect();
    let new_bytes = encode_utf16_le(&new_units);
    let old_stem: Vec<u16> = windows_file_stem(old_path).encode_utf16().collect();
    let new_stem: Vec<u16> = windows_file_stem(new_path).encode_utf16().collect();

    let mut out = Vec::with_capacity(data.len().saturating_add(16));
    let mut cursor = 0usize;
    let mut hits = 0usize;

    while cursor < data.len() {
        if matches_utf16_ci(data, cursor, &old_units) {
            if !try_replace_preceding_mfc_stem_and_path(
                &mut out, &old_units, &new_units, &old_stem, &new_stem,
            ) {
                patch_preceding_length_prefix(&mut out, old_units.len(), new_units.len());
                out.extend_from_slice(&new_bytes);
            }
            cursor = cursor.saturating_add(old_byte_len);
            hits = hits.saturating_add(1);
            if let Some(consumed) =
                try_replace_trailing_mfc_stem(data, cursor, &old_stem, &new_stem, &mut out)
            {
                cursor = cursor.saturating_add(consumed);
            }
        } else {
            if let Some(&b) = data.get(cursor) {
                out.push(b);
            }
            cursor = cursor.saturating_add(1);
        }
    }

    (out, hits)
}

/// Creates or updates `SwDocMgrTempStorage/ReplaceRef` in the exact binary format
/// written by SolidWorks DocumentManager `ReplaceReference`:
/// `u32 LE pair_count` followed by `(old_path, new_path)` MFC Unicode `CString` pairs.
///
/// If an existing stream does not match the structured pair table, falls back to
/// in-place UTF-16LE binary replacement.
pub(crate) fn upsert_replace_ref_stream(
    existing: Option<&[u8]>,
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let mut pairs = match existing {
        None | Some([]) => Vec::new(),
        Some(bytes) => {
            if let Some(parsed) = parse_replace_ref_pairs(bytes) {
                parsed
            } else {
                return replace_utf16_binary_path(bytes, old_path, new_path);
            }
        }
    };

    let mut updated = false;
    for pair in &mut pairs {
        if pair.1.eq_ignore_ascii_case(old_path) {
            pair.1 = new_path.to_owned();
            updated = true;
        }
    }
    if !updated {
        if let Some(pair) = pairs
            .iter_mut()
            .find(|(old, _)| old.eq_ignore_ascii_case(old_path))
        {
            pair.1 = new_path.to_owned();
        } else {
            pairs.push((old_path.to_owned(), new_path.to_owned()));
        }
    }
    pairs.retain(|(old, new)| !old.eq_ignore_ascii_case(new));

    (encode_replace_ref_pairs(&pairs), 1)
}

/// Replaces UTF-16LE occurrences of `old_path` (ASCII case-insensitively) in binary
/// streams such as `SwDocMgrTempStorage/ReplaceRef` and `Header2`.
///
/// When an immediately preceding MFC/SolidWorks length prefix matches `old_path`'s
/// code-unit or byte length, the prefix is updated to match `new_path`.
pub(crate) fn replace_utf16_binary_path(
    data: &[u8],
    old_path: &str,
    new_path: &str,
) -> (Vec<u8>, usize) {
    let old_units: Vec<u16> = old_path.encode_utf16().collect();
    if old_units.is_empty() {
        return (data.to_vec(), 0);
    }
    let old_byte_len = old_units.len().saturating_mul(2);
    let new_units: Vec<u16> = new_path.encode_utf16().collect();
    let new_bytes = encode_utf16_le(&new_units);

    let mut out = Vec::with_capacity(data.len());
    let mut cursor = 0usize;
    let mut hits = 0usize;

    while cursor < data.len() {
        if matches_utf16_ci(data, cursor, &old_units) {
            patch_preceding_length_prefix(&mut out, old_units.len(), new_units.len());
            out.extend_from_slice(&new_bytes);
            cursor = cursor.saturating_add(old_byte_len);
            hits = hits.saturating_add(1);
        } else {
            if let Some(&b) = data.get(cursor) {
                out.push(b);
            }
            cursor = cursor.saturating_add(1);
        }
    }

    (out, hits)
}

fn matches_utf16_ci(data: &[u8], offset: usize, target_units: &[u16]) -> bool {
    let Some(end) = offset.checked_add(target_units.len().saturating_mul(2)) else {
        return false;
    };
    if end > data.len() {
        return false;
    }
    for (idx, &expected) in target_units.iter().enumerate() {
        let Some(actual) = read_u16_le_at(data, offset.saturating_add(idx.saturating_mul(2)))
        else {
            return false;
        };
        if to_ascii_lower_u16(actual) != to_ascii_lower_u16(expected) {
            return false;
        }
    }
    true
}

const fn to_ascii_lower_u16(unit: u16) -> u16 {
    if matches!(unit, 0x0041..=0x005A) {
        unit.saturating_add(32)
    } else {
        unit
    }
}

fn encode_utf16_le(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len().saturating_mul(2));
    for &u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn patch_preceding_length_prefix(out: &mut [u8], old_units: usize, new_units: usize) {
    let len = out.len();
    if let Some(start) = len.checked_sub(4) {
        // MFC Unicode CString marker: FF FE FF <u8 char count>
        if out.get(start..start.saturating_add(3)) == Some([0xFF, 0xFE, 0xFF].as_slice())
            && let Some(slot) = out.get_mut(start.saturating_add(3))
            && usize::from(*slot) == old_units
            && let Ok(new_u8) = u8::try_from(new_units)
            && new_u8 < 0xFF
        {
            *slot = new_u8;
            return;
        }
        // 32-bit code-unit count or byte count
        if let Some(val) = read_u32_le_at(out, start) {
            let old_u32 = u32::try_from(old_units).ok();
            let old_bytes_u32 = u32::try_from(old_units.saturating_mul(2)).ok();
            if old_u32 == Some(val)
                && let Ok(new_u32) = u32::try_from(new_units)
                && let Some(dst) = out.get_mut(start..len)
            {
                dst.copy_from_slice(&new_u32.to_le_bytes());
                return;
            }
            if old_bytes_u32 == Some(val)
                && let Ok(new_bytes_u32) = u32::try_from(new_units.saturating_mul(2))
                && let Some(dst) = out.get_mut(start..len)
            {
                dst.copy_from_slice(&new_bytes_u32.to_le_bytes());
                return;
            }
        }
    }
    if let Some(start) = len.checked_sub(2)
        && let Some(val) = read_u16_le_at(out, start)
        && u16::try_from(old_units).ok() == Some(val)
        && let Ok(new_u16) = u16::try_from(new_units)
        && let Some(dst) = out.get_mut(start..len)
    {
        dst.copy_from_slice(&new_u16.to_le_bytes());
    }
}

fn windows_file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn windows_file_stem(path: &str) -> &str {
    let file_name = windows_file_name(path);
    match file_name.rfind('.') {
        Some(dot) if dot > 0 => file_name.get(..dot).unwrap_or(file_name),
        _ => file_name,
    }
}

fn try_replace_preceding_mfc_stem_and_path(
    out: &mut Vec<u8>,
    old_path: &[u16],
    new_path: &[u16],
    old_stem: &[u16],
    new_stem: &[u16],
) -> bool {
    if old_stem.is_empty() || new_stem.is_empty() {
        return false;
    }
    // Check if `out` ends with the MFC header for `old_path` preceded immediately by
    // an MFC CString equal to `old_stem` (as in `Contents/DisplayLists`).
    let path_hdr_len = if old_path.len() < 0xFF {
        4usize
    } else {
        6usize
    };
    let stem_hdr_len = if old_stem.len() < 0xFF {
        4usize
    } else {
        6usize
    };
    let stem_byte_len = old_stem.len().saturating_mul(2);
    let total_back = path_hdr_len
        .saturating_add(stem_byte_len)
        .saturating_add(stem_hdr_len);
    let Some(stem_start) = out.len().checked_sub(total_back) else {
        return false;
    };
    let path_hdr_start = out.len().saturating_sub(path_hdr_len);
    let Some((path_len, actual_path_hdr)) = read_mfc_cstring_len(out, path_hdr_start) else {
        return false;
    };
    if path_len != old_path.len() || actual_path_hdr != path_hdr_len {
        return false;
    }
    let Some((stem_len, actual_stem_hdr)) = read_mfc_cstring_len(out, stem_start) else {
        return false;
    };
    if stem_len != old_stem.len() || actual_stem_hdr != stem_hdr_len {
        return false;
    }
    let stem_text_start = stem_start.saturating_add(stem_hdr_len);
    if !matches_utf16_ci(out, stem_text_start, old_stem) {
        return false;
    }

    out.truncate(stem_start);
    write_mfc_cstring(out, new_stem);
    write_mfc_cstring(out, new_path);
    true
}

fn try_replace_trailing_mfc_stem(
    data: &[u8],
    cursor: usize,
    old_stem: &[u16],
    new_stem: &[u16],
    out: &mut Vec<u8>,
) -> Option<usize> {
    if old_stem.is_empty() || new_stem.is_empty() {
        return None;
    }
    let tag = data.get(cursor..cursor.checked_add(2)?)?;
    let mfc_pos = cursor.checked_add(2)?;
    let (stem_units_len, header_len) = read_mfc_cstring_len(data, mfc_pos)?;
    if stem_units_len != old_stem.len() {
        return None;
    }
    let text_pos = mfc_pos.checked_add(header_len)?;
    if !matches_utf16_ci(data, text_pos, old_stem) {
        return None;
    }
    out.extend_from_slice(tag);
    write_mfc_cstring(out, new_stem);
    Some(
        2usize
            .saturating_add(header_len)
            .saturating_add(old_stem.len().saturating_mul(2)),
    )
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
    if count > 10_000 {
        return None;
    }
    let mut pos = 4usize;
    let mut pairs = Vec::with_capacity(count);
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
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::reference_reader::extract_utf16_cad_references;

    #[test]
    fn replaces_paths_in_compinstancetree_keywords_and_utf16_binary() {
        let comp_xml = br#"<swSolidWorks><swHeader><swFile id="1" swPath="C:\Old\Part.SLDPRT"/></swHeader></swSolidWorks>"#;
        let (patched_comp, hits) =
            replace_compinstancetree_path(comp_xml, r"c:\old\part.sldprt", r"D:\New\Part2.SLDPRT");
        assert_eq!(hits, 1);
        assert!(
            std::str::from_utf8(&patched_comp)
                .unwrap()
                .contains(r#"swPath="D:\New\Part2.SLDPRT""#)
        );

        let kw = b"\x01\x02<Keywords><Sheet Type=\"Sheet\" Name=\"S1\"><View Name=\"V1\" Description=\"Default\">C:\\Old\\Part.SLDPRT</View></Sheet></Keywords>";
        let (patched_kw, kw_hits) =
            replace_keywords_path(kw, r"c:\old\part.sldprt", r"D:\New\Part2.SLDPRT");
        assert_eq!(kw_hits, 1);
        assert_eq!(&patched_kw[..2], b"\x01\x02");
        assert!(
            std::str::from_utf8(&patched_kw[2..])
                .unwrap()
                .contains(r"D:\New\Part2.SLDPRT")
        );

        let old = r"C:\Old\Part.SLDPRT";
        let new = r"D:\NewFolder\Part2.SLDPRT";
        let mut bin = Vec::new();
        bin.extend_from_slice(&[0xFF, 0xFE, 0xFF, u8::try_from(old.len()).unwrap()]);
        for u in old.encode_utf16() {
            bin.extend_from_slice(&u.to_le_bytes());
        }
        bin.extend_from_slice(&[0, 0]);

        let (patched_bin, bin_hits) = replace_utf16_binary_path(&bin, old, new);
        assert_eq!(bin_hits, 1);
        assert_eq!(patched_bin[3], u8::try_from(new.len()).unwrap());
        let refs = extract_utf16_cad_references(&patched_bin);
        assert_eq!(refs, vec![new.to_owned()]);
    }

    #[test]
    fn creates_and_chains_swdm_replace_ref_stream_and_patches_header2_stem() {
        let old = r"c:\work\ws\p1.SLDPRT";
        let mid = r"c:\work\ws\p1x.SLDPRT";
        let final_p = r"c:\work\ws\p1y.SLDPRT";

        // 1. Create ReplaceRef from scratch (exact SWDM binary format)
        let (rr1, h1) = upsert_replace_ref_stream(None, old, mid);
        assert_eq!(h1, 1);
        assert_eq!(
            parse_replace_ref_pairs(&rr1),
            Some(vec![(old.to_owned(), mid.to_owned())])
        );

        // 2. Chain A -> B -> C into A -> C
        let (rr2, h2) = upsert_replace_ref_stream(Some(&rr1), mid, final_p);
        assert_eq!(h2, 1);
        assert_eq!(
            parse_replace_ref_pairs(&rr2),
            Some(vec![(old.to_owned(), final_p.to_owned())])
        );

        // 3. Revert C -> A drops the no-op pair
        let (rr3, _) = upsert_replace_ref_stream(Some(&rr2), final_p, old);
        assert_eq!(parse_replace_ref_pairs(&rr3), Some(Vec::new()));

        // 4. Header2 patches both full UTF-16LE path and trailing MFC stem
        let mut h2_bin = Vec::new();
        h2_bin.extend_from_slice(b"andle_c");
        write_mfc_cstring(&mut h2_bin, &old.encode_utf16().collect::<Vec<u16>>());
        h2_bin.extend_from_slice(&[0x44, 0x80]);
        write_mfc_cstring(&mut h2_bin, &"p1".encode_utf16().collect::<Vec<u16>>());

        let (patched_h2, hits) = replace_header2_path(&h2_bin, old, mid);
        assert_eq!(hits, 1);
        assert_eq!(patched_h2.len(), h2_bin.len() + 4);
        assert_eq!(
            extract_utf16_cad_references(&patched_h2),
            vec![mid.to_owned()]
        );
        let stem_off = 7 + 4 + mid.len() * 2 + 2;
        assert_eq!(
            read_mfc_cstring(&patched_h2, stem_off).map(|(s, _)| s),
            Some("p1x".to_owned())
        );
    }
}
