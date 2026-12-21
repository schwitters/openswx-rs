//! Parser for binary Microsoft OLE Property Set (OLEPS) streams in legacy
//! pre-2015 SolidWorks OLE2/CFB files.
//!
//! Handles `ISolidWorksInformation`, `Config-N-Properties`, `SummaryInformation`,
//! and `DocumentSummaryInformation`.

use std::collections::BTreeMap;

use crate::internal::byte_reader::{
    read_f32_le_at, read_f64_le_at, read_i16_le_at, read_i32_le_at, read_i64_le_at, read_u16_le_at,
    read_u32_le_at, read_u64_le_at,
};

const OLEPS_BYTE_ORDER: u16 = 0xFFFE;
const HEADER_LEN: usize = 28;
const SECTION_DESC_LEN: usize = 20;
const MAX_PROPERTIES: usize = 16_384;

/// FMTID `{D5CDD505-2E9C-101B-9397-08002B2CF9AE}` (UserDefinedProperties).
const FMTID_USER_DEFINED: [u8; 16] = [
    0x05, 0xD5, 0xCD, 0xD5, 0x9C, 0x2E, 0x1B, 0x10, 0x93, 0x97, 0x08, 0x00, 0x2B, 0x2C, 0xF9, 0xAE,
];

/// FMTID `{F29F85E0-4FF9-1068-AB91-08002B27B3D9}` (SummaryInformation).
const FMTID_SUMMARY_INFO: [u8; 16] = [
    0xE0, 0x85, 0x9F, 0xF2, 0xF9, 0x4F, 0x68, 0x10, 0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3, 0xD9,
];

/// Parses the `UserDefinedProperties` section (FMTID `D5CDD505-...`) of an OLEPS stream.
pub(crate) fn parse_oleps_user_defined(payload: &[u8]) -> BTreeMap<String, String> {
    let Some(section) = find_section(payload, &FMTID_USER_DEFINED) else {
        return BTreeMap::new();
    };
    parse_named_section(section)
}

/// Parses the `SummaryInformation` section (FMTID `F29F85E0-...`) into canonical
/// SolidWorks global property names (`Title`, `Subject`, `Author`, `Keywords`,
/// `Comments`, `LastSavedBy`).
pub(crate) fn parse_oleps_summary_info(payload: &[u8]) -> BTreeMap<String, String> {
    let Some(section) = find_section(payload, &FMTID_SUMMARY_INFO) else {
        return BTreeMap::new();
    };
    let Some((codepage, entries)) = parse_section_directory(section) else {
        return BTreeMap::new();
    };

    let mut out = BTreeMap::new();
    for (pid, offset) in entries {
        let key = match pid {
            2 => "Title",
            3 => "Subject",
            4 => "Author",
            5 => "Keywords",
            6 => "Comments",
            8 => "LastSavedBy",
            _ => continue,
        };
        if let Some(val) = decode_typed_value(section, offset, codepage)
            && !val.is_empty()
        {
            out.entry(key.to_owned()).or_insert(val);
        }
    }
    out
}

fn find_section<'a>(payload: &'a [u8], target_fmtid: &[u8; 16]) -> Option<&'a [u8]> {
    if payload.len() < HEADER_LEN {
        return None;
    }
    if read_u16_le_at(payload, 0)? != OLEPS_BYTE_ORDER {
        return None;
    }
    let version = read_u16_le_at(payload, 2)?;
    if version > 1 {
        return None;
    }
    let section_count = usize::try_from(read_u32_le_at(payload, 24)?).ok()?;
    if section_count == 0 || section_count > 16 {
        return None;
    }

    for idx in 0..section_count {
        let desc_off = HEADER_LEN.checked_add(idx.checked_mul(SECTION_DESC_LEN)?)?;
        let fmtid_end = desc_off.checked_add(16)?;
        let fmtid = payload.get(desc_off..fmtid_end)?;
        if fmtid != target_fmtid.as_slice() {
            continue;
        }
        let sec_offset = usize::try_from(read_u32_le_at(payload, fmtid_end)?).ok()?;
        let sec_size = usize::try_from(read_u32_le_at(payload, sec_offset)?).ok()?;
        let sec_end = sec_offset.checked_add(sec_size)?;
        return payload.get(sec_offset..sec_end);
    }
    None
}

fn parse_section_directory(section: &[u8]) -> Option<(u16, Vec<(u32, usize)>)> {
    if section.len() < 8 {
        return None;
    }
    let count = usize::try_from(read_u32_le_at(section, 4)?).ok()?;
    if count > MAX_PROPERTIES {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    let mut codepage = 1252u16;
    for idx in 0..count {
        let rec_off = 8usize.checked_add(idx.checked_mul(8)?)?;
        let pid = read_u32_le_at(section, rec_off)?;
        let val_off = usize::try_from(read_u32_le_at(section, rec_off.checked_add(4)?)?).ok()?;
        if val_off >= section.len() {
            continue;
        }
        if pid == 1
            && read_u16_le_at(section, val_off) == Some(2)
            && let Some(cp) = read_u16_le_at(section, val_off.checked_add(4)?)
        {
            codepage = cp;
        }
        entries.push((pid, val_off));
    }
    Some((codepage, entries))
}

fn parse_named_section(section: &[u8]) -> BTreeMap<String, String> {
    let Some((codepage, entries)) = parse_section_directory(section) else {
        return BTreeMap::new();
    };
    let Some(&(_, dict_off)) = entries.iter().find(|&&(pid, _)| pid == 0) else {
        return BTreeMap::new();
    };
    let names = parse_dictionary(section, dict_off, codepage);
    if names.is_empty() {
        return BTreeMap::new();
    }

    let mut out = BTreeMap::new();
    for (pid, val_off) in entries {
        if pid < 2 {
            continue;
        }
        let Some(name) = names.get(&pid) else {
            continue;
        };
        let value = decode_typed_value(section, val_off, codepage).unwrap_or_default();
        out.entry(name.clone()).or_insert(value);
    }
    out
}

fn parse_dictionary(section: &[u8], dict_off: usize, codepage: u16) -> BTreeMap<u32, String> {
    let Some(entry_count) = read_u32_le_at(section, dict_off).and_then(|c| usize::try_from(c).ok())
    else {
        return BTreeMap::new();
    };
    if entry_count > MAX_PROPERTIES {
        return BTreeMap::new();
    }
    let mut cursor = dict_off.saturating_add(4);
    let mut map = BTreeMap::new();

    for _ in 0..entry_count {
        let Some(pid) = read_u32_le_at(section, cursor) else {
            break;
        };
        let Some(char_count) = cursor
            .checked_add(4)
            .and_then(|o| read_u32_le_at(section, o))
            .and_then(|c| usize::try_from(c).ok())
        else {
            break;
        };
        cursor = cursor.saturating_add(8);
        let unit_size = if codepage == 1200 { 2usize } else { 1usize };
        let Some(byte_len) = char_count.checked_mul(unit_size) else {
            break;
        };
        let Some(raw) = cursor
            .checked_add(byte_len)
            .and_then(|end| section.get(cursor..end))
        else {
            break;
        };
        cursor = cursor.saturating_add(byte_len);
        if codepage == 1200 {
            let rel = cursor.saturating_sub(dict_off);
            let pad = (4usize.saturating_sub(rel % 4)) % 4;
            cursor = cursor.saturating_add(pad);
        }
        let name = decode_text(raw, codepage);
        if !name.is_empty() {
            map.entry(pid).or_insert(name);
        }
    }
    map
}

fn decode_typed_value(section: &[u8], val_off: usize, codepage: u16) -> Option<String> {
    let vt = read_u16_le_at(section, val_off)?;
    let body = val_off.checked_add(4)?;
    match vt {
        0 | 1 => Some(String::new()),
        2 => Some(read_i16_le_at(section, body)?.to_string()),
        3 => Some(read_i32_le_at(section, body)?.to_string()),
        4 => Some(read_f32_le_at(section, body)?.to_string()),
        5 => Some(read_f64_le_at(section, body)?.to_string()),
        11 => Some(if read_i16_le_at(section, body)? == 0 {
            "false".to_owned()
        } else {
            "true".to_owned()
        }),
        16 => {
            let b = *section.get(body)?;
            Some(i8::from_le_bytes([b]).to_string())
        }
        17 => Some(section.get(body)?.to_string()),
        18 => Some(read_u16_le_at(section, body)?.to_string()),
        19 => Some(read_u32_le_at(section, body)?.to_string()),
        20 => Some(read_i64_le_at(section, body)?.to_string()),
        21 | 64 => Some(read_u64_le_at(section, body)?.to_string()),
        30 => decode_lp_string(section, body, codepage),
        31 => decode_lp_string(section, body, 1200),
        _ => None,
    }
}

fn decode_lp_string(section: &[u8], body: usize, codepage: u16) -> Option<String> {
    let count = usize::try_from(read_u32_le_at(section, body)?).ok()?;
    let unit_size = if codepage == 1200 { 2usize } else { 1usize };
    let byte_len = count.checked_mul(unit_size)?;
    let start = body.checked_add(4)?;
    let end = start.checked_add(byte_len)?;
    let raw = section.get(start..end)?;
    Some(decode_text(raw, codepage))
}

fn decode_text(raw: &[u8], codepage: u16) -> String {
    if codepage == 1200 {
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .filter_map(|c| c.try_into().ok().map(u16::from_le_bytes))
            .take_while(|&u| u != 0)
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let nul_pos = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let trimmed = raw.get(..nul_pos).unwrap_or(&[]);
    if codepage == 65001
        && let Ok(s) = std::str::from_utf8(trimmed)
    {
        return s.to_owned();
    }
    trimmed.iter().map(|&b| char::from(b)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap_oleps_section(fmtid: [u8; 16], sec: &[u8]) -> Vec<u8> {
        let mut stream = Vec::new();
        stream.extend_from_slice(&OLEPS_BYTE_ORDER.to_le_bytes());
        stream.extend_from_slice(&0u16.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(&[0u8; 16]);
        stream.extend_from_slice(&1u32.to_le_bytes());
        stream.extend_from_slice(&fmtid);
        stream.extend_from_slice(&48u32.to_le_bytes());
        stream.extend_from_slice(sec);
        stream
    }

    fn build_user_defined_oleps(props: &[(&str, &str)]) -> Vec<u8> {
        let mut sec = Vec::new();
        // Placeholder section size (4) + property count (4): PID 0 (dict) + PID 1 (cp) + props
        let prop_count = u32::try_from(props.len().saturating_add(2)).unwrap();
        sec.extend_from_slice(&0u32.to_le_bytes());
        sec.extend_from_slice(&prop_count.to_le_bytes());
        // Reserve directory: 8 bytes per entry
        let dir_start = sec.len();
        sec.resize(
            dir_start.saturating_add(usize::try_from(prop_count).unwrap().saturating_mul(8)),
            0,
        );

        let mut dir_entries: Vec<(u32, u32)> = Vec::new();

        // PID 1: codepage = 65001 (UTF-8)
        let cp_off = u32::try_from(sec.len()).unwrap();
        sec.extend_from_slice(&2u16.to_le_bytes());
        sec.extend_from_slice(&0u16.to_le_bytes());
        sec.extend_from_slice(&65001u16.to_le_bytes());
        sec.extend_from_slice(&0u16.to_le_bytes());
        dir_entries.push((1, cp_off));

        // PID 0: dictionary
        let dict_off = u32::try_from(sec.len()).unwrap();
        sec.extend_from_slice(&u32::try_from(props.len()).unwrap().to_le_bytes());
        for (i, (name, _)) in props.iter().enumerate() {
            let pid = u32::try_from(i.saturating_add(2)).unwrap();
            let mut bytes = name.as_bytes().to_vec();
            bytes.push(0);
            sec.extend_from_slice(&pid.to_le_bytes());
            sec.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
            sec.extend_from_slice(&bytes);
        }
        while sec.len() % 4 != 0 {
            sec.push(0);
        }
        dir_entries.push((0, dict_off));

        // User properties (VT_LPSTR = 30)
        for (i, (_, val)) in props.iter().enumerate() {
            let pid = u32::try_from(i.saturating_add(2)).unwrap();
            let val_off = u32::try_from(sec.len()).unwrap();
            let mut bytes = val.as_bytes().to_vec();
            bytes.push(0);
            sec.extend_from_slice(&30u16.to_le_bytes());
            sec.extend_from_slice(&0u16.to_le_bytes());
            sec.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
            sec.extend_from_slice(&bytes);
            while sec.len() % 4 != 0 {
                sec.push(0);
            }
            dir_entries.push((pid, val_off));
        }

        let sec_size = u32::try_from(sec.len()).unwrap();
        sec[0..4].copy_from_slice(&sec_size.to_le_bytes());
        for (i, (pid, off)) in dir_entries.iter().enumerate() {
            let pos = dir_start.saturating_add(i.saturating_mul(8));
            let mid = pos.saturating_add(4);
            let end = pos.saturating_add(8);
            sec[pos..mid].copy_from_slice(&pid.to_le_bytes());
            sec[mid..end].copy_from_slice(&off.to_le_bytes());
        }

        wrap_oleps_section(FMTID_USER_DEFINED, &sec)
    }

    #[test]
    fn parses_binary_oleps_user_defined_properties() {
        let payload = build_user_defined_oleps(&[
            ("Material", "Stainless Steel"),
            ("SW-MassProp-Config-0", "0,0,0,1,2,3,4,5,6,7,8,9"),
        ]);
        let props = parse_oleps_user_defined(&payload);
        assert_eq!(
            props.get("Material").map(String::as_str),
            Some("Stainless Steel")
        );
        assert_eq!(
            props.get("SW-MassProp-Config-0").map(String::as_str),
            Some("0,0,0,1,2,3,4,5,6,7,8,9")
        );
    }
}
