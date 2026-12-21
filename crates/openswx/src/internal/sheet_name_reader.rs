//! Parser for the `SheetPreviews/SheetNames` binary stream in drawing files.

use crate::internal::byte_reader::ByteReader;

/// Parses `SheetPreviews/SheetNames` and returns sheet names as UTF-8.
///
/// Returns an empty vector if the stream is absent or malformed.
pub(crate) fn parse_sheet_names(data: &[u8]) -> Vec<String> {
    if data.is_empty() {
        return Vec::new();
    }

    let mut reader = ByteReader::new(data);
    let Some(count) = reader.read_u16_le() else {
        return Vec::new();
    };

    let mut names = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let (Some(0xFF), Some(0xFE)) = (reader.read_u8(), reader.read_u8()) else {
            break;
        };
        let Some(0xFF) = reader.read_u8() else {
            break;
        };
        let Some(len) = reader.read_u8() else {
            break;
        };
        let Some(name) = reader.read_utf16_le(usize::from(len)) else {
            break;
        };
        names.push(name);
    }

    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_sheet_names() {
        let mut data = Vec::new();
        data.extend_from_slice(&2u16.to_le_bytes());
        for name in ["Blatt1", "Sheet2"] {
            data.extend_from_slice(&[0xFF, 0xFE, 0xFF]);
            data.push(u8::try_from(name.len()).unwrap());
            for u in name.encode_utf16() {
                data.extend_from_slice(&u.to_le_bytes());
            }
        }
        assert_eq!(parse_sheet_names(&data), vec!["Blatt1", "Sheet2"]);
    }
}
