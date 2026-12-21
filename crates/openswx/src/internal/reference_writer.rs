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
}

impl ReferenceReplacementReport {
    /// Returns the total number of replaced reference occurrences across all streams.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.compinstancetree_hits
            .saturating_add(self.keywords_hits)
            .saturating_add(self.replace_ref_hits)
            .saturating_add(self.header2_hits)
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

    let mut ranges = Vec::new();
    for node in doc.descendants() {
        if node.is_element() && node.tag_name().name() == "View" {
            for child in node.children().filter(|c| c.is_text()) {
                if let Some(t) = child.text()
                    && t.trim().eq_ignore_ascii_case(old_path)
                {
                    ranges.push(child.range());
                }
            }
        }
    }
    if ranges.is_empty() {
        return (stream_bytes.to_vec(), 0);
    }

    let mut escaped_new = String::new();
    push_xml_escaped(&mut escaped_new, new_path);

    let mut patched = text.to_owned();
    let hits = ranges.len();
    for range in ranges.into_iter().rev() {
        if range.start <= range.end && range.end <= patched.len() {
            patched.replace_range(range, &escaped_new);
        }
    }

    let mut out = Vec::with_capacity(prefix.len().saturating_add(patched.len()));
    out.extend_from_slice(prefix);
    out.extend_from_slice(patched.as_bytes());
    (out, hits)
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
}
