//! Parser for the `Contents/CMgrHdr2` (and `Contents/CMgrHdr`) MFC `CArchive` stream.

use std::collections::BTreeMap;

use crate::internal::byte_reader::ByteReader;

const CFG_VER_UNK1: i32 = 0x053D; // 1341
const CFG_VER_PARENT: i32 = 0x07F5; // 2037
const CFG_VER_UNK2: i32 = 0x0858; // 2136
const CFG_VER_ALT_NAME: i32 = 0x0A32; // 2610
const CFG_VER_D10: i32 = 0x0F58; // 3928
const CFG_VER_D11: i32 = 0x2B86; // 11142
const CFG_VER_D12: i32 = 0x2F7B; // 12155
const CFG_VER_D13: i32 = 0x2FB8; // 12216

const MAX_CONFIG_COUNT: u32 = 10_000;
const NO_PARENT_ID: u32 = 0xFFFF_FFFF;

/// One `dmConfigHeader_c` record resolved by [`parse_cmgrhdr2`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CMgrHdr2Entry {
    /// Configuration name (field 2).
    pub(crate) name: String,
    /// Parent configuration index (field 6), or `None` if independent or absent.
    pub(crate) parent_index: Option<i32>,
}

fn read_cstring_unicode_len(r: &mut ByteReader<'_>) -> Option<usize> {
    let b2 = r.read_u8()?;
    if b2 != 0xFF {
        return Some(usize::from(b2));
    }
    let b3 = r.read_u8()?;
    if b3 == 0xFE {
        Some(usize::from(r.read_u16_le()?))
    } else if b3 == 0xFF {
        usize::try_from(r.read_u32_le()?).ok()
    } else {
        Some(usize::from(b3))
    }
}

fn read_cstring_inner(r: &mut ByteReader<'_>) -> Option<String> {
    let b0 = r.read_u8()?;
    if b0 == 0x00 {
        return Some(String::new());
    }
    if b0 == 0xFF {
        let b1 = r.read_u8()?;
        if b1 == 0xFE {
            let len = read_cstring_unicode_len(r)?;
            return r.read_utf16_le(len);
        }
        if b1 == 0xFF {
            let b2 = r.read_u8()?;
            if b2 == 0x00 {
                return Some(String::new());
            }
            return r.read_utf16_le(usize::from(b2));
        }
        let slice = r.read_slice(usize::from(b1))?;
        return Some(String::from_utf8_lossy(slice).into_owned());
    }
    let slice = r.read_slice(usize::from(b0))?;
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Reads an MFC `CString`, restoring the cursor on any failure.
fn read_cstring(r: &mut ByteReader<'_>) -> Option<String> {
    let start = r.pos();
    let result = read_cstring_inner(r);
    if result.is_none() {
        r.seek_to(start);
    }
    result
}

/// Reads an MFC `WriteObject` class tag, updating `class_map` for new classes.
fn read_class_tag(
    r: &mut ByteReader<'_>,
    class_map: &mut BTreeMap<usize, String>,
) -> Option<String> {
    let start = r.pos();
    let tag = r.read_u16_le()?;
    if tag == 0x0000 {
        return Some(String::new());
    }
    if tag <= 0x7FFF {
        return Some("<obj_ref>".to_owned());
    }
    if tag == 0xFFFF {
        let _schema = r.read_u16_le()?;
        let name_len = usize::from(r.read_u16_le()?);
        let Some(slice) = r.read_slice(name_len) else {
            r.seek_to(start);
            return None;
        };
        let name = String::from_utf8_lossy(slice).into_owned();
        let idx = class_map.len().saturating_add(1);
        class_map.insert(idx, name.clone());
        return Some(name);
    }
    let idx = usize::from(tag & 0x7FFF);
    let name = class_map
        .get(&idx)
        .cloned()
        .unwrap_or_else(|| "<class>".to_owned());
    Some(name)
}

fn read_optional_fields(r: &mut ByteReader<'_>, version: i32, entry: &mut CMgrHdr2Entry) {
    if version < CFG_VER_UNK1 || r.remaining() < 4 {
        return;
    }
    r.skip(4);

    if version < CFG_VER_PARENT {
        return;
    }
    if read_cstring(r).is_none() {
        return;
    }
    let Some(parent_id) = r.read_u32_le() else {
        return;
    };
    if parent_id != NO_PARENT_ID
        && let Ok(parent_i32) = i32::try_from(parent_id)
    {
        entry.parent_index = Some(parent_i32);
    }

    if version < CFG_VER_UNK2 || r.remaining() < 4 {
        return;
    }
    r.skip(4);

    if version < CFG_VER_ALT_NAME {
        return;
    }
    if read_cstring(r).is_none() || read_cstring(r).is_none() {
        return;
    }

    for threshold in [CFG_VER_D10, CFG_VER_D11, CFG_VER_D12, CFG_VER_D13] {
        if version < threshold || r.remaining() < 4 {
            return;
        }
        r.skip(4);
    }
}

/// Parses `Contents/CMgrHdr2` (or `Contents/CMgrHdr`) and returns a map of
/// `config_id -> CMgrHdr2Entry`.
pub(crate) fn parse_cmgrhdr2(stream: &[u8], version: i32) -> BTreeMap<i32, CMgrHdr2Entry> {
    if stream.is_empty() {
        return BTreeMap::new();
    }

    let mut r = ByteReader::new(stream);
    let mut class_map = BTreeMap::new();
    let mut result = BTreeMap::new();

    let Some(outer_class) = read_class_tag(&mut r, &mut class_map) else {
        return result;
    };
    if outer_class.is_empty() {
        return result;
    }

    let Some(w) = r.read_u16_le() else {
        return result;
    };
    let count = if w == 0xFFFF {
        let Some(d) = r.read_u32_le() else {
            return result;
        };
        d
    } else {
        u32::from(w)
    };
    if count == 0 || count > MAX_CONFIG_COUNT {
        return result;
    }

    for _ in 0..count {
        if read_class_tag(&mut r, &mut class_map).is_none() {
            break;
        }
        if r.read_u32_le().is_none() {
            break;
        }
        let Some(name) = read_cstring(&mut r) else {
            break;
        };
        let Some(config_id) = r.read_u32_le() else {
            break;
        };
        let Ok(cfg_idx) = i32::try_from(config_id) else {
            break;
        };

        let mut entry = CMgrHdr2Entry {
            name,
            parent_index: None,
        };
        read_optional_fields(&mut r, version, &mut entry);
        result.insert(cfg_idx, entry);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_class(buf: &mut Vec<u8>, name: &str) {
        buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
    }

    fn push_unicode_cstring(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(&[0xFF, 0xFE]);
        let units: Vec<u16> = s.encode_utf16().collect();
        buf.push(u8::try_from(units.len()).unwrap());
        for u in units {
            buf.extend_from_slice(&u.to_le_bytes());
        }
    }

    #[test]
    fn parses_independent_and_derived_configs() {
        let mut buf = Vec::new();
        push_class(&mut buf, "dmConfigMgrHeader_c");
        buf.extend_from_slice(&2u16.to_le_bytes());

        // Config 0 (independent)
        push_class(&mut buf, "dmConfigHeader_c");
        buf.extend_from_slice(&1u32.to_le_bytes());
        push_unicode_cstring(&mut buf, "Default");
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // field 4
        push_unicode_cstring(&mut buf, "Default"); // field 5
        buf.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // field 6 (independent)

        // Config 1 (derived from 0)
        buf.extend_from_slice(&0x8002u16.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        push_unicode_cstring(&mut buf, "DefaultSM-FLAT-PATTERN");
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        push_unicode_cstring(&mut buf, "DefaultSM-FLAT-PATTERN");
        buf.extend_from_slice(&0u32.to_le_bytes()); // parent = 0

        let map = parse_cmgrhdr2(&buf, CFG_VER_PARENT);
        assert_eq!(map.len(), 2);
        assert_eq!(map[&0].name, "Default");
        assert_eq!(map[&0].parent_index, None);
        assert_eq!(map[&1].name, "DefaultSM-FLAT-PATTERN");
        assert_eq!(map[&1].parent_index, Some(0));
    }
}
