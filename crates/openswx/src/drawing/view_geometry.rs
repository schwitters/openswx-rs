//! Reader for `uiViewBucket_c` cached edge polylines in `Contents/VBLists`.

use std::collections::BTreeSet;

use crate::drawing::{
    CachedDrawingView, DrawingEntity, DrawingSheetGeometry, Line2D, Line3D, LinePattern, LineStyle,
    Vec2, Vec3,
};
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at, read_u32_le_at};

const CLASS_MARKER: [u8; 4] = [0xFF, 0xFF, 0x01, 0x00];
const REPEATED_CLASS_TOKEN: [u8; 2] = [0x01, 0x80];
const CACHED_POLYLINE_SUFFIX: [u8; 3] = [0x03, 0x00, 0x00];
const VIEW_BUCKET_CLASS: &[u8] = b"uiViewBucket_c";
const MAX_CACHED_POLYLINE_POINTS: u32 = 256;
const DUPLICATE_COORD_TOLERANCE_M: f64 = 1e-8;

fn is_hidden_cached_segment(record_type: u8) -> bool {
    matches!(record_type, 0x31 | 0x33)
}

fn is_active_cached_polyline(record_type: u8) -> bool {
    matches!(record_type, 0x21 | 0x23 | 0x31 | 0x33)
}

fn is_suppressed_cached_polyline(record_type: u8) -> bool {
    matches!(record_type, 0x01 | 0x03 | 0x11 | 0x13)
}

fn read_cached_polyline_point_count(data: &[u8], offset: usize, limit: usize) -> Option<u32> {
    if limit > data.len() || offset > limit || limit.saturating_sub(offset) < 8 {
        return None;
    }
    if data.get(offset.checked_add(1)?..offset.checked_add(4)?)
        != Some(CACHED_POLYLINE_SUFFIX.as_slice())
    {
        return None;
    }
    let record_type = *data.get(offset)?;
    if !is_active_cached_polyline(record_type) && !is_suppressed_cached_polyline(record_type) {
        return None;
    }
    let count = read_u32_le_at(data, offset.checked_add(4)?)?;
    let max_points = limit.saturating_sub(offset).saturating_sub(8) / 24;
    if !(2..=MAX_CACHED_POLYLINE_POINTS).contains(&count)
        || usize::try_from(count).ok()? > max_points
    {
        return None;
    }
    let total_floats = usize::try_from(count).ok()?.checked_mul(3)?;
    for idx in 0..total_floats {
        let off = offset.checked_add(8)?.checked_add(idx.checked_mul(8)?)?;
        let v = read_f64_le_at(data, off)?;
        if !v.is_finite() || v.abs() > 1.0e6 {
            return None;
        }
    }
    Some(count)
}

fn valid_bucket_header(data: &[u8], offset: usize) -> bool {
    if offset > data.len() || data.len().saturating_sub(offset) < 42 {
        return false;
    }
    let (Some(x), Some(y), Some(z), Some(scale)) = (
        read_f64_le_at(data, offset),
        read_f64_le_at(data, offset.saturating_add(8)),
        read_f64_le_at(data, offset.saturating_add(16)),
        read_f64_le_at(data, offset.saturating_add(32)),
    ) else {
        return false;
    };
    let norm = x * x + y * y + z * z;
    norm.is_finite()
        && (norm - 1.0).abs() < 1e-8
        && scale.is_finite()
        && scale > 0.0
        && scale < 1.0e6
}

fn find_view_reference(data: &[u8]) -> Option<String> {
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if data.get(offset..offset.saturating_add(3)) == Some([0xFF, 0xFE, 0xFF].as_slice())
            && let Some(&units_u8) = data.get(offset.saturating_add(3))
        {
            let units = usize::from(units_u8);
            let start = offset.saturating_add(4);
            if units > 0 && units <= 127 && units <= data.len().saturating_sub(start) / 2 {
                let mut value = String::with_capacity(units);
                let mut valid = true;
                for i in 0..units {
                    let Some(cp) = read_u16_le_at(data, start.saturating_add(i.saturating_mul(2)))
                    else {
                        valid = false;
                        break;
                    };
                    if cp == 0 || (0xD800..=0xDFFF).contains(&cp) {
                        valid = false;
                        break;
                    }
                    if let Some(ch) = char::from_u32(u32::from(cp)) {
                        value.push(ch);
                    }
                }
                if valid
                    && let Some(sep) = value.find('@')
                    && sep > 0
                    && sep.saturating_add(1) < value.len()
                    && value
                        .get(sep.saturating_add(1)..)
                        .is_some_and(|rest| !rest.contains('@'))
                    && !value.contains('/')
                    && !value.contains('\\')
                {
                    return Some(value);
                }
            }
        }
        offset = offset.saturating_add(1);
    }
    None
}

fn cross(l: Vec3, r: Vec3) -> Vec3 {
    Vec3 {
        x: l.y * r.z - l.z * r.y,
        y: l.z * r.x - l.x * r.z,
        z: l.x * r.y - l.y * r.x,
    }
}

fn normalize(v: Vec3) -> Vec3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    Vec3 {
        x: v.x / len,
        y: v.y / len,
        z: v.z / len,
    }
}

fn dot(l: Vec3, r: Vec3) -> f64 {
    l.x * r.x + l.y * r.y + l.z * r.z
}

fn project(point: Vec3, horiz: Vec3, vert: Vec3, scale: f64) -> Vec2 {
    Vec2 {
        x: dot(point, horiz) / scale,
        y: dot(point, vert) / scale,
    }
}

#[expect(
    clippy::as_conversions,
    reason = "bounded finite f64 quantization to i64 after explicit range clamp"
)]
fn quantize_coord(value: f64) -> i64 {
    let scaled = (value / DUPLICATE_COORD_TOLERANCE_M).round();
    if !scaled.is_finite() {
        return 0;
    }
    scaled.clamp(-9.0e15, 9.0e15) as i64
}

fn find_bucket_section_end(data: &[u8], search_from: usize) -> usize {
    let mut offset = search_from;
    while offset.saturating_add(6) <= data.len() {
        if data.get(offset..offset.saturating_add(4)) == Some(CLASS_MARKER.as_slice())
            && let Some(len) = read_u16_le_at(data, offset.saturating_add(4))
        {
            let len_usize = usize::from(len);
            if len_usize > 0
                && len_usize <= 256
                && let Some(name) = data.get(
                    offset.saturating_add(6)..offset.saturating_add(6).saturating_add(len_usize),
                )
                && name.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return offset;
            }
        }
        offset = offset.saturating_add(1);
    }
    data.len()
}

fn view_axes(direction: Vec3) -> (Vec3, Vec3) {
    let preferred_up = if direction.z.abs() > 0.95 {
        Vec3 {
            x: 0.0,
            y: 1.0,
            z: 0.0,
        }
    } else {
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        }
    };
    let horizontal = normalize(cross(preferred_up, direction));
    let vertical = normalize(cross(direction, horizontal));
    (horizontal, vertical)
}

fn decode_bucket_view(data: &[u8], start: usize, end: usize) -> Option<CachedDrawingView> {
    if end <= start.saturating_add(42) {
        return None;
    }
    let direction = Vec3 {
        x: read_f64_le_at(data, start)?,
        y: read_f64_le_at(data, start.saturating_add(8))?,
        z: read_f64_le_at(data, start.saturating_add(16))?,
    };
    let scale_denominator = read_f64_le_at(data, start.saturating_add(32))?;
    let mut view = CachedDrawingView {
        source_offset: u64::try_from(start).unwrap_or(0),
        direction,
        scale_denominator,
        ..CachedDrawingView::default()
    };

    if let Some(reference) = data.get(start..end).and_then(find_view_reference)
        && let Some((doc_stem, view_name)) = reference.split_once('@')
    {
        view.referenced_document = doc_stem.to_owned();
        view.name = view_name.to_owned();
    } else {
        view.name = format!("view@{start}");
    }
    view.geometry = DrawingSheetGeometry {
        name: view.name.clone(),
        ..DrawingSheetGeometry::default()
    };

    let (horizontal, vertical) = view_axes(direction);
    let mut emitted_segments = BTreeSet::new();
    let mut offset = start.saturating_add(42);
    while offset.saturating_add(8) <= end {
        let Some(point_count) = read_cached_polyline_point_count(data, offset, end) else {
            offset = offset.saturating_add(1);
            continue;
        };
        let record_type = data.get(offset).copied().unwrap_or(0);
        let record_bytes =
            8usize.saturating_add(usize::try_from(point_count).unwrap_or(0).saturating_mul(24));
        if is_suppressed_cached_polyline(record_type) {
            view.has_suppressed_edge_cache = true;
            offset = offset.saturating_add(record_bytes);
            continue;
        }
        if is_active_cached_polyline(record_type) {
            emit_polyline_segments(
                data,
                offset,
                point_count,
                record_type,
                horizontal,
                vertical,
                &mut emitted_segments,
                &mut view,
            );
            offset = offset.saturating_add(record_bytes);
        } else {
            offset = offset.saturating_add(1);
        }
    }

    (!view.geometry.entities.is_empty()).then_some(view)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper splitting decode_bucket_view for clarity"
)]
fn emit_polyline_segments(
    data: &[u8],
    offset: usize,
    point_count: u32,
    record_type: u8,
    horizontal: Vec3,
    vertical: Vec3,
    emitted_segments: &mut BTreeSet<[i64; 6]>,
    view: &mut CachedDrawingView,
) {
    let style = LineStyle {
        pattern: if is_hidden_cached_segment(record_type) {
            LinePattern::Hidden
        } else {
            LinePattern::Solid
        },
        ..LineStyle::default()
    };
    let point_at = |idx: u32| -> Option<Vec3> {
        let base = offset
            .checked_add(8)?
            .checked_add(usize::try_from(idx).ok()?.checked_mul(24)?)?;
        Some(Vec3 {
            x: read_f64_le_at(data, base)?,
            y: read_f64_le_at(data, base.checked_add(8)?)?,
            z: read_f64_le_at(data, base.checked_add(16)?)?,
        })
    };
    let Some(mut first) = point_at(0) else {
        return;
    };
    for idx in 1..point_count {
        let Some(second) = point_at(idx) else {
            break;
        };
        let mut k1 = [
            quantize_coord(first.x),
            quantize_coord(first.y),
            quantize_coord(first.z),
        ];
        let mut k2 = [
            quantize_coord(second.x),
            quantize_coord(second.y),
            quantize_coord(second.z),
        ];
        if k2 < k1 {
            std::mem::swap(&mut k1, &mut k2);
        }
        let seg_key = [k1[0], k1[1], k1[2], k2[0], k2[1], k2[2]];
        if emitted_segments.insert(seg_key) {
            view.geometry.entities.push(DrawingEntity::Line(Line2D {
                start: project(first, horizontal, vertical, view.scale_denominator),
                end: project(second, horizontal, vertical, view.scale_denominator),
                style,
                source_table: "Contents/VBLists/uiViewBucket_c".to_owned(),
            }));
            view.source_lines.push(Line3D {
                start: first,
                end: second,
                source_offset: u64::try_from(offset).unwrap_or(0),
                source_record_type: record_type,
            });
        }
        first = second;
    }
}

/// Reads `uiViewBucket_c` cached edge polylines from `Contents/VBLists`.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if `vb_lists` does not start with a valid
/// `uiViewBucket_c` class array or contains no confirmed edge records.
pub fn read_view_buckets(data: &[u8]) -> Result<Vec<CachedDrawingView>> {
    if data.len() < 24 || data.get(4..8) != Some(CLASS_MARKER.as_slice()) {
        return Err(Error::InvalidFormat {
            reason: "VBLists does not start with a class array".to_owned(),
        });
    }
    let class_len = usize::from(read_u16_le_at(data, 8).unwrap_or(0));
    if class_len != VIEW_BUCKET_CLASS.len()
        || data.get(10..10usize.saturating_add(class_len)) != Some(VIEW_BUCKET_CLASS)
    {
        return Err(Error::InvalidFormat {
            reason: "VBLists does not declare uiViewBucket_c first".to_owned(),
        });
    }

    let first_start = 10usize.saturating_add(class_len);
    if !valid_bucket_header(data, first_start) {
        return Err(Error::InvalidFormat {
            reason: "First uiViewBucket_c header is invalid".to_owned(),
        });
    }

    let mut starts = vec![first_start];
    let mut offset = first_start;
    while offset.saturating_add(44) <= data.len() {
        if data.get(offset..offset.saturating_add(2)) == Some(REPEATED_CLASS_TOKEN.as_slice())
            && valid_bucket_header(data, offset.saturating_add(2))
        {
            starts.push(offset.saturating_add(2));
            offset = offset.saturating_add(2);
        } else {
            offset = offset.saturating_add(1);
        }
    }

    let last_start = starts.last().copied().unwrap_or(first_start);
    let section_end = find_bucket_section_end(data, last_start.saturating_add(42));

    let mut views = Vec::with_capacity(starts.len());
    for (idx, &start) in starts.iter().enumerate() {
        let end = starts
            .get(idx.saturating_add(1))
            .map_or(section_end, |&next| next.saturating_sub(2));
        if let Some(view) = decode_bucket_view(data, start, end) {
            views.push(view);
        }
    }

    if views.is_empty() {
        return Err(Error::InvalidFormat {
            reason: "No confirmed cached edge records found in uiViewBucket_c".to_owned(),
        });
    }
    Ok(views)
}
