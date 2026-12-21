//! View placements, print line weights, KeyWords sheet/view parsing, and 2D clipping.

use std::collections::{BTreeMap, BTreeSet};

use roxmltree::Document as XmlDocument;

use crate::drawing::binary_scan::{UTF16_MARKER, find_bytes};
use crate::drawing::sheet_format::read_sheet_format_lines;
use crate::drawing::{CachedDrawingView, DrawingViewPlacement, Line3D, Rect2, Vec2, Vec3};
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at};

const OBJECT_NAME_MARKER: [u8; 5] = [0x09, 0x89, 0xFF, 0xFE, 0xFF];
const CLASS_MARKER: [u8; 4] = [0xFF, 0xFF, 0x01, 0x00];
const MATRIX_BEFORE_PLACEMENT: usize = 317;

pub(crate) struct NamedOffset {
    pub(crate) offset: usize,
    pub(crate) name: String,
}

pub(crate) struct KeywordViews {
    pub(crate) sheet_name: String,
    pub(crate) sheet_names: Vec<String>,
    pub(crate) all: BTreeSet<String>,
    pub(crate) selected: Vec<String>,
    pub(crate) documents: BTreeMap<String, String>,
}

pub(crate) fn column_dot(matrix: &[f64; 9], col: usize, point: Vec3) -> f64 {
    let m0 = matrix.get(col).copied().unwrap_or(0.0);
    let m1 = matrix.get(col.saturating_add(3)).copied().unwrap_or(0.0);
    let m2 = matrix.get(col.saturating_add(6)).copied().unwrap_or(0.0);
    m0 * point.x + m1 * point.y + m2 * point.z
}

pub(crate) fn read_utf16_name(
    data: &[u8],
    marker_offset: usize,
    marker_size: usize,
) -> Option<String> {
    let len_off = marker_offset.checked_add(marker_size)?;
    let units = usize::from(*data.get(len_off)?);
    let start = len_off.checked_add(1)?;
    if units == 0 || units > 127 || units > data.len().saturating_sub(start) / 2 {
        return None;
    }
    let mut value = String::with_capacity(units);
    for i in 0..units {
        let cp = read_u16_le_at(data, start.checked_add(i.checked_mul(2)?)?)?;
        if cp == 0 || (0xD800..=0xDFFF).contains(&cp) {
            return None;
        }
        if let Some(ch) = char::from_u32(u32::from(cp)) {
            value.push(ch);
        }
    }
    Some(value)
}

pub(crate) fn find_configured_line_weight(definition: &[u8], category: &str) -> Option<i32> {
    const LINE_FONT_CLASS: &[u8] = b"uiLineFontMgr_c";
    let pos = find_bytes(definition, LINE_FONT_CLASS, 0)?;
    let first = pos.saturating_add(LINE_FONT_CLASS.len());
    let limit = definition.len().min(first.saturating_add(16_384));

    let mut offset = first;
    while offset.saturating_add(4) <= limit {
        if definition.get(offset..offset.saturating_add(3)) == Some(UTF16_MARKER.as_slice())
            && read_utf16_name(definition, offset, UTF16_MARKER.len()).as_deref() == Some(category)
        {
            let units = usize::from(
                definition
                    .get(offset.saturating_add(3))
                    .copied()
                    .unwrap_or(0),
            );
            let cat_end = offset
                .saturating_add(4)
                .saturating_add(units.saturating_mul(2));
            let style_limit = limit.min(cat_end.saturating_add(32));
            let mut so = cat_end;
            while so.saturating_add(4) <= style_limit {
                if definition.get(so..so.saturating_add(3)) == Some(UTF16_MARKER.as_slice())
                    && read_utf16_name(definition, so, UTF16_MARKER.len()).is_some()
                {
                    let su =
                        usize::from(definition.get(so.saturating_add(3)).copied().unwrap_or(0));
                    let style_end = so.saturating_add(4).saturating_add(su.saturating_mul(2));
                    let w = read_u16_le_at(definition, style_end)?;
                    return (w <= 10).then(|| i32::from(w));
                }
                so = so.saturating_add(1);
            }
        }
        offset = offset.saturating_add(1);
    }
    None
}

fn scan_named_offsets(data: &[u8], marker: &[u8], known: &BTreeSet<&str>) -> Vec<NamedOffset> {
    let mut result = Vec::new();
    let min_len = marker.len().saturating_add(1);
    let mut offset = 0usize;
    while offset.saturating_add(min_len) <= data.len() {
        if data.get(offset..offset.saturating_add(marker.len())) == Some(marker) {
            if let Some(name) = read_utf16_name(data, offset, marker.len())
                && known.contains(name.as_str())
            {
                result.push(NamedOffset { offset, name });
            }
            offset = offset.saturating_add(marker.len());
        } else {
            offset = offset.saturating_add(1);
        }
    }
    result
}

fn find_known_view_names(data: &[u8], known: &BTreeSet<&str>) -> Vec<NamedOffset> {
    let primary = scan_named_offsets(data, &OBJECT_NAME_MARKER, known);
    if primary.is_empty() {
        scan_named_offsets(data, &UTF16_MARKER, known)
    } else {
        primary
    }
}

fn find_drawing_sheet_objects(definition: &[u8], sheet_names: &[String]) -> Vec<NamedOffset> {
    const SHEET_CLASS: &[u8] = b"moDrSheet";
    let known: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    let mut token: Option<[u8; 2]> = None;

    let mut offset = 0usize;
    let needed = CLASS_MARKER
        .len()
        .saturating_add(2)
        .saturating_add(SHEET_CLASS.len())
        .saturating_add(2);
    while offset.saturating_add(needed) <= definition.len() {
        if definition.get(offset..offset.saturating_add(CLASS_MARKER.len()))
            == Some(CLASS_MARKER.as_slice())
        {
            let len = usize::from(
                read_u16_le_at(definition, offset.saturating_add(CLASS_MARKER.len())).unwrap_or(0),
            );
            let name_off = offset.saturating_add(CLASS_MARKER.len()).saturating_add(2);
            if len == SHEET_CLASS.len()
                && definition.get(name_off..name_off.saturating_add(len)) == Some(SHEET_CLASS)
                && let (Some(&t0), Some(&t1)) = (
                    definition.get(name_off.saturating_add(len)),
                    definition.get(name_off.saturating_add(len).saturating_add(1)),
                )
            {
                token = Some([t0, t1]);
                break;
            }
        }
        offset = offset.saturating_add(1);
    }

    let Some(tok) = token else {
        return Vec::new();
    };
    let mut sheets = Vec::new();
    let mut scan = 0usize;
    while scan.saturating_add(6) <= definition.len() {
        if definition.get(scan..scan.saturating_add(2)) == Some(tok.as_slice()) {
            let name_off = scan.saturating_add(2);
            if definition.get(name_off..name_off.saturating_add(3)) == Some(UTF16_MARKER.as_slice())
                && let Some(name) = read_utf16_name(definition, name_off, UTF16_MARKER.len())
                && known.contains(name.as_str())
            {
                sheets.push(NamedOffset {
                    offset: name_off,
                    name,
                });
            }
        }
        scan = scan.saturating_add(1);
    }
    sheets
}

pub(crate) fn find_drawing_sheet_range(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Option<(usize, usize)> {
    let sheets = find_drawing_sheet_objects(definition, sheet_names);
    let selected_idx = sheets.iter().rposition(|s| s.name == sheet_name)?;
    let start = sheets.get(selected_idx)?.offset;
    let end = sheets
        .get(selected_idx.saturating_add(1)..)
        .unwrap_or(&[])
        .iter()
        .find(|s| s.name != sheet_name)
        .map_or(definition.len(), |s| s.offset);
    Some((start, end))
}

fn is_section_assembly_name(name: &str) -> bool {
    const MARKER: &str = "-SectionAssembly-";
    let Some(pos) = name.rfind(MARKER) else {
        return false;
    };
    let rest = name.get(pos.saturating_add(MARKER.len())..).unwrap_or("");
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

pub(crate) fn find_section_assembly_names(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Vec<String> {
    let Some((start, end)) = find_drawing_sheet_range(definition, sheet_names, sheet_name) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    let mut offset = start;
    while offset.saturating_add(4) <= end {
        if definition.get(offset..offset.saturating_add(3)) == Some(UTF16_MARKER.as_slice()) {
            if let Some(name) = read_utf16_name(definition, offset, UTF16_MARKER.len())
                && is_section_assembly_name(&name)
                && !names.contains(&name)
            {
                names.push(name);
            }
            offset = offset.saturating_add(3);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    names
}

fn read_placement_values(data: &[u8], offset: usize) -> Option<[f64; 11]> {
    if offset.checked_add(88)? > data.len() {
        return None;
    }
    let mut values = [0.0f64; 11];
    for (i, slot) in values.iter_mut().enumerate() {
        *slot = read_f64_le_at(data, offset.checked_add(i.checked_mul(8)?)?)?;
    }
    if !values.iter().all(|v| v.is_finite()) || values[10].abs() > 1e-12 {
        return None;
    }
    if values[0] >= values[2]
        || values[1] >= values[3]
        || values[4] >= values[6]
        || values[5] >= values[7]
    {
        return None;
    }
    let insets = [
        values[4] - values[0],
        values[5] - values[1],
        values[2] - values[6],
        values[3] - values[7],
    ];
    insets
        .iter()
        .all(|&v| (0.0001..=0.02).contains(&v))
        .then_some(values)
}

fn valid_matrix(matrix: &[f64; 9]) -> bool {
    for row in 0usize..3 {
        let base = row.saturating_mul(3);
        let a = matrix.get(base).copied().unwrap_or(0.0);
        let b = matrix.get(base.saturating_add(1)).copied().unwrap_or(0.0);
        let c = matrix.get(base.saturating_add(2)).copied().unwrap_or(0.0);
        if !a.is_finite() || !b.is_finite() || !c.is_finite() {
            return false;
        }
        if ((a * a + b * b + c * c) - 1.0).abs() > 1e-8 {
            return false;
        }
    }
    for (r1, r2) in [(0usize, 1usize), (0, 2), (1, 2)] {
        let b1 = r1.saturating_mul(3);
        let b2 = r2.saturating_mul(3);
        let dot = matrix.get(b1).copied().unwrap_or(0.0) * matrix.get(b2).copied().unwrap_or(0.0)
            + matrix.get(b1.saturating_add(1)).copied().unwrap_or(0.0)
                * matrix.get(b2.saturating_add(1)).copied().unwrap_or(0.0)
            + matrix.get(b1.saturating_add(2)).copied().unwrap_or(0.0)
                * matrix.get(b2.saturating_add(2)).copied().unwrap_or(0.0);
        if dot.abs() > 1e-8 {
            return false;
        }
    }
    true
}

/// Clips a 2D line segment to `rect` using Liang-Barsky.
pub(crate) fn clip_line(rect: Rect2, start: &mut Vec2, end: &mut Vec2) -> bool {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let p = [-dx, dx, -dy, dy];
    let q = [
        start.x - rect.min.x,
        rect.max.x - start.x,
        start.y - rect.min.y,
        rect.max.y - start.y,
    ];
    let mut first = 0.0f64;
    let mut last = 1.0f64;
    for i in 0..4 {
        let pi = p.get(i).copied().unwrap_or(0.0);
        let qi = q.get(i).copied().unwrap_or(0.0);
        if pi.abs() < 1e-15 {
            if qi < 0.0 {
                return false;
            }
            continue;
        }
        let ratio = qi / pi;
        if pi < 0.0 {
            first = first.max(ratio);
        } else {
            last = last.min(ratio);
        }
        if first > last {
            return false;
        }
    }
    let orig = *start;
    *start = Vec2 {
        x: orig.x + first * dx,
        y: orig.y + first * dy,
    };
    *end = Vec2 {
        x: orig.x + last * dx,
        y: orig.y + last * dy,
    };
    true
}

/// Clips one projected triangle to `bounds` and triangulates the remaining convex polygon.
#[must_use]
pub fn clip_triangle_to_rect(triangle: [Vec2; 3], bounds: Rect2) -> Vec<[Vec2; 3]> {
    if bounds.min.x > bounds.max.x || bounds.min.y > bounds.max.y {
        return Vec::new();
    }
    let mut polygon = triangle.to_vec();
    let clip_edge = |poly: &mut Vec<Vec2>, x_axis: bool, boundary: f64, keep_less: bool| {
        let Some(&last_pt) = poly.last() else {
            return;
        };
        let coord = |p: Vec2| if x_axis { p.x } else { p.y };
        let inside = |p: Vec2| {
            if keep_less {
                coord(p) <= boundary
            } else {
                coord(p) >= boundary
            }
        };
        let mut out = Vec::with_capacity(poly.len().saturating_add(1));
        let mut prev = last_pt;
        let mut prev_in = inside(prev);
        for &curr in poly.iter() {
            let curr_in = inside(curr);
            if curr_in != prev_in {
                let pc = coord(prev);
                let diff = coord(curr) - pc;
                if diff.abs() > 1e-15 {
                    let frac = (boundary - pc) / diff;
                    out.push(Vec2 {
                        x: prev.x + (curr.x - prev.x) * frac,
                        y: prev.y + (curr.y - prev.y) * frac,
                    });
                }
            }
            if curr_in {
                out.push(curr);
            }
            prev = curr;
            prev_in = curr_in;
        }
        *poly = out;
    };

    clip_edge(&mut polygon, true, bounds.min.x, false);
    clip_edge(&mut polygon, true, bounds.max.x, true);
    clip_edge(&mut polygon, false, bounds.min.y, false);
    clip_edge(&mut polygon, false, bounds.max.y, true);

    let Some(&first_pt) = polygon.first() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for pair in polygon.get(1..).unwrap_or(&[]).windows(2) {
        if let (Some(&p1), Some(&p2)) = (pair.first(), pair.get(1)) {
            let area = (p1.x - first_pt.x) * (p2.y - first_pt.y)
                - (p1.y - first_pt.y) * (p2.x - first_pt.x);
            if area.abs() >= 1e-14 {
                result.push([first_pt, p1, p2]);
            }
        }
    }
    result
}

fn decode_placement_at(
    definition: &[u8],
    offset: usize,
    owner_name: String,
    values: [f64; 11],
) -> Option<DrawingViewPlacement> {
    let matrix_off = offset.saturating_sub(MATRIX_BEFORE_PLACEMENT);
    let mut matrix = [0.0f64; 9];
    for (i, slot) in matrix.iter_mut().enumerate() {
        *slot = read_f64_le_at(definition, matrix_off.saturating_add(i.saturating_mul(8)))?;
    }
    let tx = read_f64_le_at(definition, matrix_off.saturating_add(72))?;
    let ty = read_f64_le_at(definition, matrix_off.saturating_add(80))?;
    let tz = read_f64_le_at(definition, matrix_off.saturating_add(88))?;
    let scale = read_f64_le_at(definition, matrix_off.saturating_add(96))?;
    if !valid_matrix(&matrix) || !scale.is_finite() || scale <= 0.0 || scale > 1000.0 {
        return None;
    }
    Some(DrawingViewPlacement {
        source_offset: u64::try_from(offset).unwrap_or(0),
        name: owner_name,
        model_to_view: matrix,
        translation: Vec3 {
            x: tx,
            y: ty,
            z: tz,
        },
        scale,
        outer_bounds: Rect2 {
            min: Vec2 {
                x: values[0],
                y: values[1],
            },
            max: Vec2 {
                x: values[2],
                y: values[3],
            },
        },
        clip_bounds: Rect2 {
            min: Vec2 {
                x: values[4],
                y: values[5],
            },
            max: Vec2 {
                x: values[6],
                y: values[7],
            },
        },
        center: Vec2 {
            x: values[8],
            y: values[9],
        },
    })
}

/// Reads view placement matrices, scales, and clip bounds from `Contents/Definition`.
///
/// # Errors
/// Returns [`Error::NotFound`] if no requested view names or placement records are found.
pub fn read_view_placements(
    definition: &[u8],
    view_names: &[String],
) -> Result<Vec<DrawingViewPlacement>> {
    let known: BTreeSet<&str> = view_names.iter().map(String::as_str).collect();
    let names = find_known_view_names(definition, &known);
    if names.is_empty() {
        return Err(Error::NotFound {
            reason: "No requested drawing view object names found in Definition".to_owned(),
        });
    }

    let mut placements = Vec::new();
    let mut seen = BTreeSet::new();
    let mut offset = MATRIX_BEFORE_PLACEMENT;
    while offset.saturating_add(88) <= definition.len() {
        if let Some(values) = read_placement_values(definition, offset)
            && let Some(owner) = names
                .partition_point(|n| n.offset <= offset)
                .checked_sub(1)
                .and_then(|i| names.get(i))
            && offset.saturating_sub(owner.offset) <= 100_000
            && !seen.contains(&owner.name)
            && let Some(placement) =
                decode_placement_at(definition, offset, owner.name.clone(), values)
        {
            seen.insert(owner.name.clone());
            placements.push(placement);
            offset = offset.saturating_add(88);
            continue;
        }
        offset = offset.saturating_add(1);
    }

    if placements.is_empty() {
        return Err(Error::NotFound {
            reason: "No confirmed drawing view placement records found in Definition".to_owned(),
        });
    }
    Ok(placements)
}

/// Reads the 8 document print line weights (`swLineWeights_e`) from `Contents/Printing`.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if `uoPrintMainData_c` or its line-weight table is missing or invalid.
pub fn read_print_line_weights(printing: &[u8]) -> Result<[f64; 8]> {
    const PRINT_DATA_CLASS: &[u8] = b"uoPrintMainData_c";
    const WEIGHTS_AFTER_PRINTER_NAME: usize = 52;

    let Some(class_pos) = find_bytes(printing, PRINT_DATA_CLASS, 0) else {
        return Err(Error::InvalidFormat {
            reason: "Printing does not declare uoPrintMainData_c".to_owned(),
        });
    };
    let marker = class_pos.saturating_add(PRINT_DATA_CLASS.len());
    if printing.get(marker..marker.saturating_add(3)) != Some(UTF16_MARKER.as_slice()) {
        return Err(Error::InvalidFormat {
            reason: "Printing printer-name field is malformed".to_owned(),
        });
    }
    let units = usize::from(
        printing
            .get(marker.saturating_add(3))
            .copied()
            .unwrap_or(255),
    );
    let weights_off = marker
        .saturating_add(4)
        .saturating_add(units.saturating_mul(2))
        .saturating_add(WEIGHTS_AFTER_PRINTER_NAME);
    if units > 127 || weights_off.saturating_add(64) > printing.len() {
        return Err(Error::InvalidFormat {
            reason: "Printing line-weight table is truncated".to_owned(),
        });
    }

    let mut weights = [0.0f64; 8];
    let mut prev = 0.0f64;
    for (i, slot) in weights.iter_mut().enumerate() {
        let v = read_f64_le_at(printing, weights_off.saturating_add(i.saturating_mul(8)))
            .unwrap_or(0.0);
        if !v.is_finite() || !(1e-5..=0.01).contains(&v) || (i > 0 && v <= prev) {
            return Err(Error::InvalidFormat {
                reason: "Printing line-weight table is invalid".to_owned(),
            });
        }
        *slot = v;
        prev = v;
    }
    Ok(weights)
}

pub(crate) fn parse_keyword_views(xml: &[u8], sheet_name: &str) -> Option<KeywordViews> {
    let first_lt = xml.iter().position(|&b| b == b'<')?;
    let text = std::str::from_utf8(xml.get(first_lt..)?).ok()?;
    let doc = XmlDocument::parse(text).ok()?;

    let mut result = KeywordViews {
        sheet_name: String::new(),
        sheet_names: Vec::new(),
        all: BTreeSet::new(),
        selected: Vec::new(),
        documents: BTreeMap::new(),
    };
    let mut found_sheet = false;

    for sheet in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Sheet")
    {
        if !matches!(sheet.attribute("Type"), Some("List" | "Sheet" | "Blatt")) {
            continue;
        }
        let current_name = sheet.attribute("Name").unwrap_or_default().to_owned();
        result.sheet_names.push(current_name.clone());
        let selected = current_name == sheet_name || (sheet_name.is_empty() && !found_sheet);
        found_sheet = found_sheet || selected;
        if selected {
            result.sheet_name = current_name;
        }
        for view in sheet
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "View")
        {
            let name = view.attribute("Name").unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            result.all.insert(name.to_owned());
            if let Some(raw_doc) = view.text() {
                let trimmed = raw_doc.trim();
                if !trimmed.is_empty() {
                    let fname = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
                    let stem = fname.rsplit_once('.').map_or(fname, |(s, _)| s);
                    result
                        .documents
                        .entry(name.to_owned())
                        .or_insert_with(|| stem.to_owned());
                }
            }
            if selected {
                result.selected.push(name.to_owned());
            }
        }
    }
    found_sheet.then_some(result)
}

fn matches_view_direction(
    placement: &DrawingViewPlacement,
    bucket: &CachedDrawingView,
    rows: bool,
) -> bool {
    let m = &placement.model_to_view;
    let normal = if rows {
        Vec3 {
            x: m[6],
            y: m[7],
            z: m[8],
        }
    } else {
        Vec3 {
            x: m[2],
            y: m[5],
            z: m[8],
        }
    };
    let dx = normal.x - bucket.direction.x;
    let dy = normal.y - bucket.direction.y;
    let dz = normal.z - bucket.direction.z;
    (dx * dx + dy * dy + dz * dz).sqrt() < 1e-7
}

fn matches_view_signature(placement: &DrawingViewPlacement, bucket: &CachedDrawingView) -> bool {
    if bucket.source_lines.is_empty()
        || (placement.scale * bucket.scale_denominator - 1.0).abs() >= 1e-7
        || (!matches_view_direction(placement, bucket, false)
            && !matches_view_direction(placement, bucket, true))
    {
        return false;
    }
    let inside = |p: Vec3| -> bool {
        let x =
            placement.scale * column_dot(&placement.model_to_view, 0, p) + placement.translation.x;
        let y =
            placement.scale * column_dot(&placement.model_to_view, 1, p) + placement.translation.y;
        x >= placement.outer_bounds.min.x - 1e-6
            && x <= placement.outer_bounds.max.x + 1e-6
            && y >= placement.outer_bounds.min.y - 1e-6
            && y <= placement.outer_bounds.max.y + 1e-6
    };
    let contained = bucket
        .source_lines
        .iter()
        .filter(|l| inside(l.start) && inside(l.end))
        .count();
    let total = u32::try_from(bucket.source_lines.len()).unwrap_or(u32::MAX);
    let hit = u32::try_from(contained).unwrap_or(u32::MAX);
    f64::from(hit) >= 0.98 * f64::from(total)
}

pub(crate) fn resolve_view_buckets(
    buckets: &mut [CachedDrawingView],
    placements: &[DrawingViewPlacement],
    keywords: &KeywordViews,
) {
    let is_unresolved = |b: &CachedDrawingView| !placements.iter().any(|p| p.name == b.name);
    let claimed: BTreeSet<&str> = buckets
        .iter()
        .filter(|b| !is_unresolved(b))
        .map(|b| b.name.as_str())
        .collect();

    let mut matches = Vec::new();
    for (i, bucket) in buckets.iter().enumerate() {
        if !is_unresolved(bucket) {
            continue;
        }
        let mut candidate: Option<usize> = None;
        let mut ambiguous = false;
        for (j, placement) in placements.iter().enumerate() {
            if claimed.contains(placement.name.as_str())
                || !matches_view_signature(placement, bucket)
            {
                continue;
            }
            if candidate.is_some() {
                ambiguous = true;
                break;
            }
            candidate = Some(j);
        }
        let Some(j) = candidate.filter(|_| !ambiguous) else {
            continue;
        };
        let Some(placement) = placements.get(j) else {
            continue;
        };
        let competitors = buckets
            .iter()
            .filter(|other| is_unresolved(other) && matches_view_signature(placement, other))
            .count();
        if competitors == 1 {
            matches.push((i, j));
        }
    }

    for (i, j) in matches {
        if let (Some(bucket), Some(placement)) = (buckets.get_mut(i), placements.get(j)) {
            bucket.name.clone_from(&placement.name);
            bucket.geometry.name.clone_from(&placement.name);
            if let Some(doc) = keywords.documents.get(&placement.name) {
                bucket.referenced_document.clone_from(doc);
            }
        }
    }
}

pub(crate) fn find_standard_sheet_size(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> (f64, f64) {
    const LANDSCAPE_SIZES: [(f64, f64); 5] = [
        (1.189, 0.841),
        (0.841, 0.594),
        (0.594, 0.420),
        (0.420, 0.297),
        (0.297, 0.210),
    ];
    if definition.len() < 16 {
        return (0.0, 0.0);
    }
    let (range_begin, range_end) = find_drawing_sheet_range(definition, sheet_names, sheet_name)
        .unwrap_or((0, definition.len()));

    let mut candidates: Vec<(f64, f64)> = Vec::new();
    let mut offset = range_begin;
    while offset.saturating_add(16) <= range_end {
        if let (Some(first), Some(second)) = (
            read_f64_le_at(definition, offset),
            read_f64_le_at(definition, offset.saturating_add(8)),
        ) && first.is_finite()
            && second.is_finite()
        {
            for &(w, h) in &LANDSCAPE_SIZES {
                if ((first - w).abs() < 1e-9 && (second - h).abs() < 1e-9)
                    || ((first - h).abs() < 1e-9 && (second - w).abs() < 1e-9)
                {
                    for size in [(first, second), (second, first)] {
                        if !candidates.contains(&size) {
                            candidates.push(size);
                        }
                    }
                }
            }
        }
        offset = offset.saturating_add(1);
    }

    let Some(&first_cand) = candidates.first() else {
        return (0.0, 0.0);
    };
    let mut selected = first_cand;
    let mut most_lines = 0usize;
    for size in candidates {
        if let Ok(lines) =
            read_sheet_format_lines(definition, sheet_names, sheet_name, size.0, size.1, false)
            && lines.len() > most_lines
        {
            most_lines = lines.len();
            selected = size;
        }
    }
    selected
}

#[allow(dead_code)]
fn _keep_line3d_import(_: &Line3D) {}
