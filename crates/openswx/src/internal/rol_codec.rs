//! ROL (Rotate Left) byte codec for SolidWorks 2015+ stream names.

/// Rotates `byte` left by `shift & 7` bits.
pub(crate) const fn rol_byte(byte: u8, shift: u32) -> u8 {
    byte.rotate_left(shift & 7)
}

/// Decodes a ROL-encoded byte slice into a string.
///
/// Non-ASCII bytes are mapped via `char::from` (Latin-1) so subsequent
/// [`is_valid_stream_name`] validation rejects non-ASCII bytes identically to C++.
pub(crate) fn rol_decode(encoded: &[u8], key: u32) -> String {
    let mut result = String::with_capacity(encoded.len());
    for &byte in encoded {
        result.push(char::from(rol_byte(byte, key)));
    }
    result
}

/// Encodes a printable ASCII stream name using the inverse of `decode_key`.
pub(crate) fn rol_encode(name: &str, decode_key: u32) -> Vec<u8> {
    let encode_shift = 8u32.saturating_sub(decode_key & 7) & 7;
    name.bytes().map(|b| rol_byte(b, encode_shift)).collect()
}

/// Returns `true` iff `name` is non-empty and consists strictly of printable ASCII (`0x20..0x7F`).
pub(crate) fn is_valid_stream_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    name.bytes().all(|b| (0x20..0x7F).contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rol_roundtrip_and_validation() {
        let original = b"docProps/custom.xml";
        let encoded: Vec<u8> = original.iter().map(|&b| rol_byte(b, 5)).collect();
        let decoded = rol_decode(&encoded, 3);
        assert_eq!(decoded, "docProps/custom.xml");
        assert!(is_valid_stream_name(&decoded));
        assert!(!is_valid_stream_name(""));
        assert!(!is_valid_stream_name("bad\x01name"));
        assert!(!is_valid_stream_name("bad\x7fname"));
    }
}
