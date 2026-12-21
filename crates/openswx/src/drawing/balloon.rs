//! Reader for SolidWorks 19000 `moDisplayBalloonNote_c` BOM balloons in `Contents/Definition`.

use std::collections::BTreeSet;

use crate::drawing::binary_scan::{find_bytes, owner_sheet_at, read_utf16_strings};
use crate::drawing::{BomBalloon, Vec2};
use crate::error::{Error, Result};
use crate::internal::byte_reader::read_f64_le_at;

const MAGNET_LINE_CLASS: &[u8] = b"moDisplayMagnetLine_c";
const ANCHOR_SEARCH_BYTES: usize = 4096;
const REPEATED_ANCHOR_SEARCH_BYTES: usize = 2048;
const TEXT_HEIGHT_OFFSET_AFTER_STRING: usize = 82;
const TEXT_COMPANION_METRIC_OFFSET: usize = 90;

fn is_unsigned_integer(value: &str) -> bool {
    !value.is_empty() && value.len() <= 6 && value.bytes().all(|b| b.is_ascii_digit())
}

fn is_sheet_point(x: f64, y: f64, z: f64) -> bool {
    x.is_finite()
        && y.is_finite()
        && z.is_finite()
        && (1.0e-4..=2.0).contains(&x)
        && (1.0e-4..=2.0).contains(&y)
        && z.abs() <= 2.0
}

fn read_balloon_text_height(definition: &[u8], string_end: usize) -> f64 {
    let Some(h) = read_f64_le_at(
        definition,
        string_end.saturating_add(TEXT_HEIGHT_OFFSET_AFTER_STRING),
    ) else {
        return 0.0;
    };
    let Some(companion) = read_f64_le_at(
        definition,
        string_end.saturating_add(TEXT_COMPANION_METRIC_OFFSET),
    ) else {
        return 0.0;
    };
    if !h.is_finite()
        || !companion.is_finite()
        || !(0.001..=0.02).contains(&h)
        || !(0.001..=0.05).contains(&companion)
    {
        return 0.0;
    }
    h
}

fn find_repeated_anchor(
    definition: &[u8],
    candidate_offset: usize,
    candidate_end: usize,
    text_x: f64,
    text_y: f64,
    plane_z: f64,
) -> Option<Vec2> {
    let first = candidate_offset.saturating_sub(ANCHOR_SEARCH_BYTES);
    let repeated_first = candidate_end.saturating_add(24);
    let repeated_end = definition
        .len()
        .min(repeated_first.saturating_add(REPEATED_ANCHOR_SEARCH_BYTES));

    let mut found_anchor = None;
    let mut offset = first;
    while offset.saturating_add(24) <= candidate_offset {
        if let (Some(ax), Some(ay), Some(az)) = (
            read_f64_le_at(definition, offset),
            read_f64_le_at(definition, offset.saturating_add(8)),
            read_f64_le_at(definition, offset.saturating_add(16)),
        ) && is_sheet_point(ax, ay, az)
            && (az - plane_z).abs() <= 1e-12
        {
            let dist = (text_x - ax).hypot(text_y - ay);
            if (0.002..=0.25).contains(&dist)
                && let Some(needle) = definition.get(offset..offset.saturating_add(24))
                && definition
                    .get(repeated_first..repeated_end)
                    .is_some_and(|hay| find_bytes(hay, needle, 0).is_some())
            {
                found_anchor = Some(Vec2 { x: ax, y: ay });
            }
        }
        offset = offset.saturating_add(1);
    }
    found_anchor
}

/// Reads confirmed SolidWorks 19000 `moDisplayBalloonNote_c` BOM balloons from `Contents/Definition`.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_legacy_bom_balloons(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<BomBalloon>> {
    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }

    let strings = read_utf16_strings(definition, true);
    let mut scan = 0usize;
    while let Some(offset) = find_bytes(definition, MAGNET_LINE_CLASS, scan) {
        if owner_sheet_at(&strings, &known_sheets, offset) == Some(sheet_name) {
            return Ok(Vec::new());
        }
        scan = offset.saturating_add(1);
    }

    let mut balloons = Vec::new();
    for candidate in &strings {
        if !is_unsigned_integer(&candidate.value)
            || definition.len().saturating_sub(candidate.end) < 24
            || owner_sheet_at(&strings, &known_sheets, candidate.offset) != Some(sheet_name)
        {
            continue;
        }
        let text_height = read_balloon_text_height(definition, candidate.end);
        if text_height == 0.0 {
            continue;
        }
        let (Some(tx), Some(ty), Some(pz)) = (
            read_f64_le_at(definition, candidate.end),
            read_f64_le_at(definition, candidate.end.saturating_add(8)),
            read_f64_le_at(definition, candidate.end.saturating_add(16)),
        ) else {
            continue;
        };
        if !is_sheet_point(tx, ty, pz) {
            continue;
        }
        let Some(anchor) =
            find_repeated_anchor(definition, candidate.offset, candidate.end, tx, ty, pz)
        else {
            continue;
        };

        balloons.push(BomBalloon {
            text: candidate.value.clone(),
            text_origin: Vec2 { x: tx, y: ty },
            leader_anchor: anchor,
            source_offset: u64::try_from(candidate.offset).unwrap_or(0),
            source_table: "Contents/Definition/moDisplayBalloonNote_c".to_owned(),
            has_cached_leader: false,
            cached_leader_point: Vec2::default(),
            text_height_m: text_height,
        });
    }

    Ok(balloons)
}
