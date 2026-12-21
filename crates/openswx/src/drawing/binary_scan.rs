//! Shared binary scanning helpers for drawing `Contents/Definition` and `Contents/VBLists`.

use std::collections::BTreeSet;

use crate::internal::byte_reader::read_u16_le_at;

pub(crate) const UTF16_MARKER: [u8; 3] = [0xFF, 0xFE, 0xFF];

/// A UTF-16LE string framed by `FF FE FF <len>` found in a binary stream.
#[derive(Debug, Clone)]
pub(crate) struct EncodedString {
    pub(crate) offset: usize,
    pub(crate) end: usize,
    pub(crate) value: String,
}

/// Scans `data` for `FF FE FF <len>` framed UTF-16LE strings (BMP, no surrogates or NUL).
pub(crate) fn read_utf16_strings(data: &[u8], ascii_only: bool) -> Vec<EncodedString> {
    let mut strings = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if data.get(offset..offset.saturating_add(3)) != Some(UTF16_MARKER.as_slice()) {
            offset = offset.saturating_add(1);
            continue;
        }
        let units = usize::from(data.get(offset.saturating_add(3)).copied().unwrap_or(0));
        let start = offset.saturating_add(4);
        if units == 0 || units > 127 || units > data.len().saturating_sub(start) / 2 {
            offset = offset.saturating_add(1);
            continue;
        }
        let mut value = String::with_capacity(units);
        let mut valid = true;
        for i in 0..units {
            let Some(cp) = read_u16_le_at(data, start.saturating_add(i.saturating_mul(2))) else {
                valid = false;
                break;
            };
            if cp == 0 || (0xD800..=0xDFFF).contains(&cp) || (ascii_only && cp > 0x7F) {
                valid = false;
                break;
            }
            if let Some(ch) = char::from_u32(u32::from(cp)) {
                value.push(ch);
            }
        }
        if valid {
            strings.push(EncodedString {
                offset,
                end: start.saturating_add(units.saturating_mul(2)),
                value,
            });
        }
        offset = offset.saturating_add(1);
    }
    strings
}

/// Finds the nearest preceding sheet name before `offset`.
pub(crate) fn owner_sheet_at<'a>(
    strings: &'a [EncodedString],
    known_sheets: &BTreeSet<&str>,
    offset: usize,
) -> Option<&'a str> {
    for item in strings.iter().rev() {
        if item.offset >= offset {
            continue;
        }
        if known_sheets.contains(item.value.as_str()) {
            return Some(item.value.as_str());
        }
    }
    None
}

/// Finds the first occurrence of `needle` in `haystack` starting at `start`.
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() {
        return (start <= haystack.len()).then_some(start);
    }
    let tail = haystack.get(start..)?;
    let rel = tail.windows(needle.len()).position(|w| w == needle)?;
    start.checked_add(rel)
}

/// Lossless `usize -> f64` conversion for small integer indices/counts (`<= 2^52`).
pub(crate) fn usize_to_f64(value: usize) -> f64 {
    let clamped = u32::try_from(value).unwrap_or(u32::MAX);
    f64::from(clamped)
}
