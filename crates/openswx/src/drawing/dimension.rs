//! Reader for SolidWorks 19000 legacy linear dimensions in `Contents/Definition`.

use std::collections::BTreeSet;

use crate::drawing::binary_scan::{UTF16_MARKER, read_utf16_strings};
use crate::drawing::{Dimension, DimensionOrientation, Vec2};
use crate::error::{Error, Result};
use crate::internal::byte_reader::read_f64_le_at;

const POSITION_SEARCH_BYTES: usize = 4096;
const MEASUREMENT_SEARCH_BYTES: usize = 512;
const ORIENTATION_SEARCH_BYTES: usize = 400;
const POSITION_PLANE_Z: f64 = -0.08295;

fn read_u64_le_at(data: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let arr: [u8; 8] = data.get(offset..end)?.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

fn is_rd_name(value: &str) -> bool {
    value
        .strip_prefix("RD")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn is_unsigned_integer(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn find_text_position(data: &[u8], before: usize) -> Option<Vec2> {
    let first = before.saturating_sub(POSITION_SEARCH_BYTES);
    let mut result = None;
    let mut offset = first;
    while offset.saturating_add(36) <= before {
        if data.get(offset..offset.saturating_add(3)) == Some(UTF16_MARKER.as_slice())
            && data.get(offset.saturating_add(3)) == Some(&0)
            && let (Some(x), Some(y), Some(z), Some(tag)) = (
                read_f64_le_at(data, offset.saturating_add(4)),
                read_f64_le_at(data, offset.saturating_add(12)),
                read_f64_le_at(data, offset.saturating_add(20)),
                read_u64_le_at(data, offset.saturating_add(28)),
            )
            && x.is_finite()
            && y.is_finite()
            && (0.0..=2.0).contains(&x)
            && (0.0..=2.0).contains(&y)
            && (z - POSITION_PLANE_Z).abs() <= 1e-9
            && tag == 18
        {
            result = Some(Vec2 { x, y });
        }
        offset = offset.saturating_add(1);
    }
    result
}

fn find_measurement(
    data: &[u8],
    rd_offset: usize,
    text_offset: usize,
    displayed_mm: i32,
) -> Option<(f64, usize)> {
    let first = rd_offset.max(text_offset.saturating_sub(MEASUREMENT_SEARCH_BYTES));
    let target_mm = f64::from(displayed_mm);
    let mut offset = first;
    while offset.saturating_add(40) <= text_offset {
        if let (Some(v), Some(z1), Some(v2), Some(z2), Some(z3)) = (
            read_f64_le_at(data, offset),
            read_f64_le_at(data, offset.saturating_add(8)),
            read_f64_le_at(data, offset.saturating_add(16)),
            read_f64_le_at(data, offset.saturating_add(24)),
            read_f64_le_at(data, offset.saturating_add(32)),
        ) && v.is_finite()
            && v > 0.0
            && v <= 100.0
            && ((v * 1000.0).round() - target_mm).abs() < 0.5
            && z1 == 0.0
            && v2 == v
            && z2 == 0.0
            && z3 == 0.0
        {
            return Some((v, offset));
        }
        offset = offset.saturating_add(1);
    }
    None
}

fn find_orientation(
    data: &[u8],
    measurement_offset: usize,
    measurement: f64,
) -> DimensionOrientation {
    let mut points: Vec<(f64, f64)> = Vec::new();
    let first = measurement_offset.saturating_sub(ORIENTATION_SEARCH_BYTES);
    let mut offset = first;
    while offset.saturating_add(24) <= measurement_offset {
        if let (Some(leading), Some(h), Some(v)) = (
            read_f64_le_at(data, offset),
            read_f64_le_at(data, offset.saturating_add(8)),
            read_f64_le_at(data, offset.saturating_add(16)),
        ) && leading == 0.0
            && h.is_finite()
            && v.is_finite()
            && h.abs() <= 100.0
            && v.abs() <= 100.0
        {
            points.push((h, v));
        }
        offset = offset.saturating_add(1);
    }

    let mut h_err = f64::INFINITY;
    let mut v_err = f64::INFINITY;
    for (left, &(lh, lv)) in points.iter().enumerate() {
        for &(rh, rv) in points.get(left.saturating_add(1)..).unwrap_or(&[]) {
            h_err = h_err.min(((rh - lh).abs() - measurement).abs());
            v_err = v_err.min(((rv - lv).abs() - measurement).abs());
        }
    }
    if v_err < h_err {
        DimensionOrientation::Vertical
    } else {
        DimensionOrientation::Horizontal
    }
}

/// Reads the confirmed SolidWorks 19000 linear-dimension cache layout from `Contents/Definition`.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_legacy_dimensions(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<Dimension>> {
    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }

    let strings = read_utf16_strings(definition, false);
    let mut dimensions = Vec::new();

    for (index, rd) in strings.iter().enumerate() {
        if !is_rd_name(&rd.value) {
            continue;
        }
        let owner_sheet = strings
            .get(..index)
            .unwrap_or(&[])
            .iter()
            .rev()
            .find(|s| known_sheets.contains(s.value.as_str()))
            .map(|s| s.value.as_str());
        if owner_sheet != Some(sheet_name) {
            continue;
        }

        let Some(position) = find_text_position(definition, rd.offset) else {
            continue;
        };
        let displayed = strings
            .get(index.saturating_add(1)..)
            .unwrap_or(&[])
            .iter()
            .take_while(|s| !is_rd_name(&s.value) && !known_sheets.contains(s.value.as_str()))
            .find(|s| is_unsigned_integer(&s.value));
        let Some(displayed) = displayed else {
            continue;
        };
        let Ok(displayed_mm) = displayed.value.parse::<i32>() else {
            continue;
        };
        let Some((measurement, meas_offset)) =
            find_measurement(definition, rd.offset, displayed.offset, displayed_mm)
        else {
            continue;
        };

        dimensions.push(Dimension {
            text: displayed.value.clone(),
            text_origin: position,
            measured_value_m: measurement,
            paper_length_m: 0.0,
            orientation: find_orientation(definition, meas_offset, measurement),
            source_offset: u64::try_from(rd.offset).unwrap_or(0),
            source_table: format!("Contents/Definition/moDimBackupDef_c/{}", rd.value),
        });
    }

    Ok(dimensions)
}
