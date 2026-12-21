//! Readers for sheet-format sketch lines, static notes, and sketch bitmaps in `Contents/Definition`.

use std::collections::BTreeSet;

use crate::drawing::binary_scan::{UTF16_MARKER, find_bytes};
use crate::drawing::{Line2D, LineStyle, RasterImage2D, TextAnnotation, Vec2};
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at, read_u32_le_at};

const CURRENT_SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x1F, 0x00, 0x03];
const LEGACY_SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x07, 0x00, 0x01];
const EXTENDED_SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x1F, 0x00, 0x01];
const GEOMETRY_LOCUS: [u8; 4] = [0x05, 0x00, 0x01, 0x00];
const GEOMETRY_STATE_PREFIX: [u8; 4] = [0x00, 0x00, 0x80, 0xBF];
const MINUS_ONE_F64: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0xBF];
const ZERO_F64: [u8; 8] = [0; 8];

fn matches_at(data: &[u8], offset: usize, marker: &[u8]) -> bool {
    offset
        .checked_add(marker.len())
        .and_then(|end| data.get(offset..end))
        == Some(marker)
}

fn is_sketch_marker(data: &[u8], offset: usize) -> bool {
    matches_at(data, offset, &CURRENT_SKETCH_MARKER)
        || matches_at(data, offset, &LEGACY_SKETCH_MARKER)
        || matches_at(data, offset, &EXTENDED_SKETCH_MARKER)
}

fn is_point_record(data: &[u8], offset: usize, record_size: usize) -> bool {
    if record_size != 142 && record_size != 146 {
        return false;
    }
    if !matches_at(data, offset, &CURRENT_SKETCH_MARKER)
        && !matches_at(data, offset, &LEGACY_SKETCH_MARKER)
    {
        return false;
    }
    let coord_tag = read_u16_le_at(data, offset.saturating_add(64)).unwrap_or(0);
    matches_at(data, offset.saturating_add(23), &GEOMETRY_LOCUS)
        && read_u16_le_at(data, offset.saturating_add(27)) == Some(1)
        && matches_at(data, offset.saturating_add(31), &GEOMETRY_STATE_PREFIX)
        && read_f64_le_at(data, offset.saturating_add(48)) == Some(1.0)
        && matches!(coord_tag, 0x0012 | 0x001E)
}

fn is_indexed_segment_record(data: &[u8], offset: usize, record_size: usize) -> bool {
    if record_size != 92 {
        return false;
    }
    if !matches_at(data, offset, &CURRENT_SKETCH_MARKER)
        && !matches_at(data, offset, &LEGACY_SKETCH_MARKER)
    {
        return false;
    }
    let role = read_u16_le_at(data, offset.saturating_add(27)).unwrap_or(0);
    let state = read_u16_le_at(data, offset.saturating_add(37)).unwrap_or(0);
    let confirmed_state = (role == 1 && matches!(state, 4 | 5)) || (role == 2 && state == 12);
    matches_at(data, offset.saturating_add(23), &GEOMETRY_LOCUS)
        && confirmed_state
        && matches_at(data, offset.saturating_add(31), &GEOMETRY_STATE_PREFIX)
        && read_f64_le_at(data, offset.saturating_add(48)) == Some(1.0)
        && matches_at(data, offset.saturating_add(56), &ZERO_F64)
        && matches_at(data, offset.saturating_add(72), &MINUS_ONE_F64)
}

fn is_plausible_sheet_point(p: Vec2) -> bool {
    p.x.is_finite() && p.y.is_finite() && (-0.1..=2.0).contains(&p.x) && (-0.1..=2.0).contains(&p.y)
}

struct Utf16Field {
    value: String,
    end: usize,
}

fn read_utf16_field(data: &[u8], marker_offset: usize) -> Option<Utf16Field> {
    if !matches_at(data, marker_offset, &UTF16_MARKER) {
        return None;
    }
    let mut len_off = marker_offset.checked_add(UTF16_MARKER.len())?;
    let first_byte = *data.get(len_off)?;
    len_off = len_off.checked_add(1)?;
    let units = if first_byte == 0xFF {
        let u = usize::from(read_u16_le_at(data, len_off)?);
        len_off = len_off.checked_add(2)?;
        u
    } else {
        usize::from(first_byte)
    };
    if units == 0 || units > 4096 || units > data.len().saturating_sub(len_off) / 2 {
        return None;
    }
    let mut value = String::with_capacity(units);
    for i in 0..units {
        let cp = read_u16_le_at(data, len_off.checked_add(i.checked_mul(2)?)?)?;
        if cp == 0 || (0xD800..=0xDFFF).contains(&cp) {
            return None;
        }
        if let Some(ch) = char::from_u32(u32::from(cp)) {
            value.push(ch);
        }
    }
    Some(Utf16Field {
        value,
        end: len_off.checked_add(units.checked_mul(2)?)?,
    })
}

fn strip_rich_text_tags(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            result.push(ch);
        }
    }
    result
}

fn find_font_field(definition: &[u8], start: usize) -> Option<Utf16Field> {
    let end = definition.len().min(start.saturating_add(80));
    let mut offset = start;
    while offset.saturating_add(UTF16_MARKER.len()) < end {
        if let Some(field) = read_utf16_field(definition, offset) {
            return Some(field);
        }
        offset = offset.saturating_add(1);
    }
    None
}

fn has_note_field_prefix(definition: &[u8], marker_offset: usize) -> bool {
    if marker_offset < 12 || definition.get(marker_offset.saturating_sub(12)) != Some(&0x05) {
        return false;
    }
    definition
        .get(marker_offset.saturating_sub(11)..marker_offset.saturating_sub(2))
        .is_some_and(|s| s.iter().all(|&b| b == 0))
}

struct NamedOffset {
    offset: usize,
    name: String,
}

fn find_sheet_names(definition: &[u8], known_sheets: &BTreeSet<&str>) -> Vec<NamedOffset> {
    let mut result = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(UTF16_MARKER.len()) < definition.len() {
        if matches_at(definition, offset, &UTF16_MARKER) {
            if let Some(field) = read_utf16_field(definition, offset)
                && known_sheets.contains(field.value.as_str())
            {
                result.push(NamedOffset {
                    offset,
                    name: field.value,
                });
            }
            offset = offset.saturating_add(UTF16_MARKER.len());
        } else {
            offset = offset.saturating_add(1);
        }
    }
    result
}

fn owner_sheet_at(sheets: &[NamedOffset], offset: usize) -> &str {
    let pos = sheets.partition_point(|s| s.offset <= offset);
    pos.checked_sub(1)
        .and_then(|idx| sheets.get(idx))
        .map_or("", |s| s.name.as_str())
}

fn decode_segment_line(
    definition: &[u8],
    pos: usize,
    points: &[Vec2],
    suppress_bitmap_helpers: bool,
    seen: &mut BTreeSet<(u64, u64, u64, u64)>,
    source: &str,
) -> Option<Line2D> {
    let si = usize::from(read_u16_le_at(definition, pos.saturating_add(64)).unwrap_or(0));
    let ei = usize::from(read_u16_le_at(definition, pos.saturating_add(66)).unwrap_or(0));
    if si == ei {
        return None;
    }
    let (&start, &finish) = (points.get(si)?, points.get(ei)?);
    if start.x < 0.0 || start.y < 0.0 || finish.x < 0.0 || finish.y < 0.0 {
        return None;
    }
    let len = (finish.x - start.x).hypot(finish.y - start.y);
    if !len.is_finite() || len <= 1e-10 || len > 2.0 {
        return None;
    }
    let state_five = read_u16_le_at(definition, pos.saturating_add(37)) == Some(5);
    if state_five && (suppress_bitmap_helpers || len > 0.02) {
        return None;
    }
    let key = (
        start.x.to_bits(),
        start.y.to_bits(),
        finish.x.to_bits(),
        finish.y.to_bits(),
    );
    let rev = (
        finish.x.to_bits(),
        finish.y.to_bits(),
        start.x.to_bits(),
        start.y.to_bits(),
    );
    if seen.contains(&key) || seen.contains(&rev) {
        return None;
    }
    seen.insert(key);
    Some(Line2D {
        start,
        end: finish,
        style: LineStyle::default(),
        source_table: source.to_owned(),
    })
}

fn find_sketch_markers(definition: &[u8]) -> Vec<usize> {
    let mut markers = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(CURRENT_SKETCH_MARKER.len()) <= definition.len() {
        if is_sketch_marker(definition, offset) {
            markers.push(offset);
            offset = offset.saturating_add(CURRENT_SKETCH_MARKER.len());
        } else {
            offset = offset.saturating_add(1);
        }
    }
    markers
}

#[derive(Default)]
struct SketchRunState {
    points: Vec<Vec2>,
    runs: Vec<Vec<Line2D>>,
    current_run: Vec<Line2D>,
    seen: BTreeSet<(u64, u64, u64, u64)>,
}

impl SketchRunState {
    fn flush(&mut self) {
        if !self.current_run.is_empty() {
            self.runs.push(std::mem::take(&mut self.current_run));
        }
        self.points.clear();
        self.seen.clear();
    }
}

fn collect_sketch_runs(
    definition: &[u8],
    sheets: &[NamedOffset],
    sheet_name: &str,
    suppress_bitmap_helpers: bool,
) -> Vec<Vec<Line2D>> {
    let markers = find_sketch_markers(definition);
    let mut state = SketchRunState::default();
    let mut current_owner = "";
    let source = format!("Contents/Definition/sgSketch/sheet-format/{sheet_name}");

    for (idx, &pos) in markers.iter().enumerate() {
        let owner = owner_sheet_at(sheets, pos);
        if owner != current_owner {
            state.flush();
            current_owner = owner;
        }
        if owner != sheet_name {
            continue;
        }
        let end = markers
            .get(idx.saturating_add(1))
            .copied()
            .unwrap_or(definition.len());
        let record_size = end.saturating_sub(pos);
        if record_size > 4096 {
            state.flush();
            continue;
        }
        if is_point_record(definition, pos, record_size) {
            if let (Some(x), Some(y)) = (
                read_f64_le_at(definition, pos.saturating_add(66)),
                read_f64_le_at(definition, pos.saturating_add(74)),
            ) {
                let p = Vec2 { x, y };
                if is_plausible_sheet_point(p) {
                    state.points.push(p);
                } else {
                    state.flush();
                }
            }
            continue;
        }
        if is_indexed_segment_record(definition, pos, record_size)
            && let Some(line) = decode_segment_line(
                definition,
                pos,
                &state.points,
                suppress_bitmap_helpers,
                &mut state.seen,
                &source,
            )
        {
            state.current_run.push(line);
        }
    }
    state.flush();
    state.runs
}

fn select_best_format_run(
    runs: Vec<Vec<Line2D>>,
    sheet_width_m: f64,
    sheet_height_m: f64,
) -> Vec<Line2D> {
    let has_sheet_size = sheet_width_m.is_finite()
        && sheet_height_m.is_finite()
        && sheet_width_m > 0.0
        && sheet_height_m > 0.0;
    let is_physical = |line: &Line2D| -> bool {
        !has_sheet_size
            || (line.start.x <= sheet_width_m + 1e-6
                && line.end.x <= sheet_width_m + 1e-6
                && line.start.y <= sheet_height_m + 1e-6
                && line.end.y <= sheet_height_m + 1e-6)
    };
    let border_score = |run: &[Line2D]| -> usize {
        if !has_sheet_size {
            return 0;
        }
        run.iter()
            .filter(|line| {
                if !is_physical(line) {
                    return false;
                }
                let dx = (line.end.x - line.start.x).abs();
                let dy = (line.end.y - line.start.y).abs();
                let cx = (line.start.x + line.end.x) * 0.5;
                let cy = (line.start.y + line.end.y) * 0.5;
                let h = dy < 1e-6
                    && dx > sheet_width_m * 0.8
                    && (cy < 0.02 || sheet_height_m - cy < 0.02);
                let v = dx < 1e-6
                    && dy > sheet_height_m * 0.8
                    && (cx < 0.02 || sheet_width_m - cx < 0.02);
                h || v
            })
            .count()
    };

    let mut best_idx: Option<usize> = None;
    let mut best_score = (0usize, 0usize);
    for (idx, run) in runs.iter().enumerate() {
        let score = (
            border_score(run),
            run.iter().filter(|l| is_physical(l)).count(),
        );
        if best_idx.is_none() || score > best_score {
            best_idx = Some(idx);
            best_score = score;
        }
    }
    let Some(idx) = best_idx else {
        return Vec::new();
    };
    if has_sheet_size && best_score.0 < 2 {
        return Vec::new();
    }
    runs.into_iter()
        .nth(idx)
        .unwrap_or_default()
        .into_iter()
        .filter(is_physical)
        .collect()
}

/// Reads the confirmed compact sheet-format sketch layout owned by one drawing sheet.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_sheet_format_lines(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
    sheet_width_m: f64,
    sheet_height_m: f64,
    suppress_bitmap_helpers: bool,
) -> Result<Vec<Line2D>> {
    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }
    let sheets = find_sheet_names(definition, &known_sheets);
    let runs = collect_sketch_runs(definition, &sheets, sheet_name, suppress_bitmap_helpers);
    Ok(select_best_format_run(runs, sheet_width_m, sheet_height_m))
}

fn parse_note_at(
    definition: &[u8],
    offset: usize,
    sheet_name: &str,
    seen: &mut BTreeSet<(String, u64, u64)>,
) -> Option<TextAnnotation> {
    let field = read_utf16_field(definition, offset)?;
    if field.end.saturating_add(24) > definition.len() {
        return None;
    }
    let text = strip_rich_text_tags(&field.value);
    if text.is_empty()
        || text.len() > 160
        || text.contains("$PRP")
        || text.contains('\r')
        || text.contains('\n')
    {
        return None;
    }
    let ox = read_f64_le_at(definition, field.end)?;
    let oy = read_f64_le_at(definition, field.end.saturating_add(8))?;
    let rotation = read_f64_le_at(definition, field.end.saturating_add(16))?;
    let origin = Vec2 { x: ox, y: oy };
    if !is_plausible_sheet_point(origin)
        || origin.x < 1e-4
        || origin.y < 1e-4
        || !rotation.is_finite()
        || rotation.abs() > 7.0
        || !seen.insert((text.clone(), ox.to_bits(), oy.to_bits()))
    {
        return None;
    }
    let mut font_family = String::new();
    let mut height = 0.0015f64;
    if let Some(font) = find_font_field(definition, field.end.saturating_add(24)) {
        font_family = font.value;
        if let Some(h) = read_f64_le_at(definition, font.end)
            && h.is_finite()
            && (0.0001..=0.02).contains(&h)
        {
            height = h;
        }
    }
    Some(TextAnnotation {
        text,
        origin,
        rotation_radians: if rotation.abs() < 1e-12 {
            0.0
        } else {
            rotation
        },
        height,
        width: 0.0,
        font_family,
        source_table: format!("Contents/Definition/moDisplayNote_c/{sheet_name}"),
        ..TextAnnotation::default()
    })
}

/// Reads static `moDisplayNote_c`/`moNoteData_c` text owned by one drawing sheet.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_sheet_format_text(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<TextAnnotation>> {
    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }
    let sheets = find_sheet_names(definition, &known_sheets);
    let mut annotations = Vec::new();
    let mut seen: BTreeSet<(String, u64, u64)> = BTreeSet::new();

    let mut offset = 0usize;
    while offset.saturating_add(UTF16_MARKER.len()) < definition.len() {
        if matches_at(definition, offset, &UTF16_MARKER)
            && has_note_field_prefix(definition, offset)
            && owner_sheet_at(&sheets, offset) == sheet_name
            && let Some(ann) = parse_note_at(definition, offset, sheet_name, &mut seen)
        {
            annotations.push(ann);
        }
        offset = offset.saturating_add(1);
    }

    Ok(annotations)
}

/// Reads one raw RGBA `Contents/SketchBitmapN` stream and its placement from `Contents/Definition`.
///
/// # Errors
/// Currently infallible; returns `Ok(vec![])` when unsupported or absent.
pub fn read_sketch_bitmap(definition: &[u8], sketch_bitmap: &[u8]) -> Result<Vec<RasterImage2D>> {
    const BITMAP_DATA_CLASS: &[u8] = b"moSketchBitmapData_c";
    let Some(found) = find_bytes(definition, BITMAP_DATA_CLASS, 0) else {
        return Ok(Vec::new());
    };
    if sketch_bitmap.len() < 6 || sketch_bitmap.get(..2) != Some([0xFF, 0xFF].as_slice()) {
        return Ok(Vec::new());
    }
    let data_off = found.saturating_add(BITMAP_DATA_CLASS.len());
    if data_off.saturating_add(56) > definition.len() {
        return Ok(Vec::new());
    }
    let (Some(x), Some(y), Some(rot), Some(pw_m), Some(ph_m), Some(pw), Some(ph), Some(decl)) = (
        read_f64_le_at(definition, data_off),
        read_f64_le_at(definition, data_off.saturating_add(8)),
        read_f64_le_at(definition, data_off.saturating_add(16)),
        read_f64_le_at(definition, data_off.saturating_add(24)),
        read_f64_le_at(definition, data_off.saturating_add(32)),
        read_u32_le_at(definition, data_off.saturating_add(48)),
        read_u32_le_at(definition, data_off.saturating_add(52)),
        read_u32_le_at(sketch_bitmap, 2),
    ) else {
        return Ok(Vec::new());
    };
    let bottom_left = Vec2 { x, y };
    let payload_len = sketch_bitmap.len().saturating_sub(6);
    if !is_plausible_sheet_point(bottom_left)
        || !rot.is_finite()
        || rot.abs() > 1e-10
        || !pw_m.is_finite()
        || !ph_m.is_finite()
        || pw_m <= 0.0
        || ph_m <= 0.0
        || pw_m > 0.001
        || ph_m > 0.001
        || pw == 0
        || ph == 0
        || pw > 8192
        || ph > 8192
        || usize::try_from(decl).ok() != Some(payload_len)
    {
        return Ok(Vec::new());
    }
    let expected = u64::from(pw)
        .saturating_mul(u64::from(ph))
        .saturating_mul(4);
    if expected != u64::from(decl) {
        return Ok(Vec::new());
    }

    Ok(vec![RasterImage2D {
        bottom_left,
        width: pw_m * f64::from(pw),
        height: ph_m * f64::from(ph),
        pixel_width: pw,
        pixel_height: ph,
        rgba: sketch_bitmap.get(6..).unwrap_or(&[]).to_vec(),
        source_table: "Contents/Definition/moSketchBitmapData_c+Contents/SketchBitmapN".to_owned(),
    }])
}
