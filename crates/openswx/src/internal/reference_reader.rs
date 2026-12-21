//! Extractor for UTF-16LE Windows CAD document paths from binary streams.

use std::collections::HashSet;

use crate::internal::byte_reader::read_u16_le_at;

fn is_path_start(data: &[u8], offset: usize) -> bool {
    let Some(end) = offset.checked_add(6) else {
        return false;
    };
    let Some(s) = data.get(offset..end) else {
        return false;
    };
    let (Some(&b0), Some(&b1), Some(&b2), Some(&b3), Some(&b4), Some(&b5)) =
        (s.first(), s.get(1), s.get(2), s.get(3), s.get(4), s.get(5))
    else {
        return false;
    };

    let drive_path =
        b0.is_ascii_alphabetic() && b1 == 0 && b2 == b':' && b3 == 0 && b4 == b'\\' && b5 == 0;
    let unc_path = b0 == b'\\' && b1 == 0 && b2 == b'\\' && b3 == 0;
    drive_path || unc_path
}

fn has_cad_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".sldprt") || lower.ends_with(".sldasm")
}

/// Extracts unique absolute Windows paths ending in `.SLDPRT` or `.SLDASM`
/// from binary streams storing UTF-16LE reference history.
pub(crate) fn extract_utf16_cad_references(data: &[u8]) -> Vec<String> {
    let mut references = Vec::new();
    let mut seen = HashSet::new();

    let mut offset = 0usize;
    while offset.checked_add(6).is_some_and(|end| end <= data.len()) {
        if !is_path_start(data, offset) {
            offset = offset.saturating_add(1);
            continue;
        }

        let mut path = String::new();
        let mut cursor = offset;
        while let Some(cp) = read_u16_le_at(data, cursor) {
            if cp < 0x20 || cp == 0xFFFF {
                break;
            }
            if let Some(ch) = char::from_u32(u32::from(cp)) {
                path.push(ch);
            }
            if has_cad_extension(&path) {
                if seen.insert(path.to_ascii_lowercase()) {
                    references.push(path);
                }
                offset = cursor.saturating_add(1);
                break;
            }
            cursor = cursor.saturating_add(2);
        }
        offset = offset.saturating_add(1);
    }

    references
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_utf16_le(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in s.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn extracts_drive_and_unc_paths_deduplicating_case_insensitively() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0x00, 0x01, 0x02]);
        buf.extend_from_slice(&encode_utf16_le(r"C:\Parts\Bracket.SLDPRT"));
        buf.extend_from_slice(&[0x00, 0x00]);
        buf.extend_from_slice(&encode_utf16_le(r"c:\parts\bracket.sldprt"));
        buf.extend_from_slice(&[0x00, 0x00]);
        buf.extend_from_slice(&encode_utf16_le(r"\\server\share\Assy.SLDASM"));

        let refs = extract_utf16_cad_references(&buf);
        assert_eq!(
            refs,
            vec![
                r"C:\Parts\Bracket.SLDPRT".to_string(),
                r"\\server\share\Assy.SLDASM".to_string(),
            ]
        );
    }
}
