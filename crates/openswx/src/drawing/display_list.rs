//! Readers for `Contents/DisplayLists` cached 2D lines, arcs, and text annotations,
//! plus `Contents/Definition` display-object ID ownership mapping.

use std::collections::{BTreeMap, BTreeSet};

use crate::drawing::binary_scan::UTF16_MARKER;
use crate::drawing::{Arc2D, Line2D, LinePattern, LineStyle, TextAnchor, TextAnnotation, Vec2};
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at, read_u32_le_at};

const LINE_OPCODE: u32 = 80;
const TWO_POINT_PAYLOAD: u32 = 4;
const LINE_PAYLOAD_BYTES: usize = 56;
const ARC_OPCODE: u32 = 128;
const ARC_PAYLOAD: u32 = 2;
const ARC_PAYLOAD_BYTES: usize = 104;
const TEXT_PAYLOAD: u32 = 18;
const TEXT_PREFIX_BYTES: usize = 52;
const TEXT_STYLE_OPCODE: u32 = 108;
const TEXT_STYLE_PAYLOAD: u32 = 10;
const TEXT_STYLE_PREFIX_BYTES: usize = 54;
const MAX_OWNER_DISTANCE: usize = 100_000;
const MAX_TEXT_STYLE_DISTANCE: usize = 2000;
const DEFAULT_DIM_TEXT_HEIGHT_M: f64 = 0.0025;
const TWO_PI: f64 = std::f64::consts::TAU;

/// Selection parameters for querying `Contents/DisplayLists` commands belonging to one sheet.
#[derive(Debug, Clone, Copy)]
pub struct DisplayListQuery<'a> {
    /// All view names across all sheets in the drawing.
    pub all_view_names: &'a [String],
    /// View names belonging to the target sheet.
    pub selected_view_names: &'a [String],
    /// Physical sheet width in metres.
    pub sheet_width_m: f64,
    /// Physical sheet height in metres.
    pub sheet_height_m: f64,
    /// Display object IDs owned by the target sheet (from [`read_display_object_ids`]).
    pub selected_object_ids: &'a [u32],
    /// All sheet names in the drawing.
    pub all_sheet_names: &'a [String],
    /// Target sheet name.
    pub selected_sheet_name: &'a str,
}

fn is_text_opcode(opcode: u32) -> bool {
    (156..=1156).contains(&opcode) && opcode % 10 == 6
}

fn read_f32_le_at(data: &[u8], offset: usize) -> Option<f32> {
    Some(f32::from_bits(read_u32_le_at(data, offset)?))
}

fn read_utf16_field(data: &[u8], offset: usize) -> Option<String> {
    if data.get(offset..offset.checked_add(3)?) != Some(UTF16_MARKER.as_slice()) {
        return None;
    }
    let units = usize::from(*data.get(offset.checked_add(3)?)?);
    if units == 0 || units == 0xFF || units > 127 {
        return None;
    }
    let start = offset.checked_add(4)?;
    if units > data.len().saturating_sub(start) / 2 {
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

struct ViewRef {
    offset: usize,
    name: String,
}

struct ObjRef {
    offset: usize,
    id: u32,
}

struct TextStyleRef {
    offset: usize,
    height_m: f64,
    font_family: String,
    bold: bool,
}

struct SectionCallout {
    begin: usize,
    end: usize,
    target_object_ids: BTreeSet<u32>,
}

struct OwnershipIndex {
    view_refs: Vec<ViewRef>,
    obj_refs: Vec<ObjRef>,
    section_callouts: Vec<SectionCallout>,
    sheet_end_refs: Vec<ViewRef>,
    selected_views: BTreeSet<String>,
    selected_objects: BTreeSet<u32>,
    has_sheet_selection: bool,
    selected_sheet_name: String,
}

fn find_view_references(data: &[u8], known: &BTreeSet<&str>) -> Vec<ViewRef> {
    let mut refs = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if let Some(field) = read_utf16_field(data, offset) {
            for &name in known {
                if let Some(prefix) = field.strip_suffix(name)
                    && prefix.ends_with('@')
                {
                    refs.push(ViewRef {
                        offset,
                        name: name.to_owned(),
                    });
                    break;
                }
            }
            offset = offset.saturating_add(4);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    refs
}

fn find_exact_references(data: &[u8], known: &BTreeSet<&str>) -> Vec<ViewRef> {
    let mut refs = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if let Some(field) = read_utf16_field(data, offset) {
            if known.contains(field.as_str()) {
                refs.push(ViewRef {
                    offset,
                    name: field,
                });
            }
            offset = offset.saturating_add(4);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    refs
}

fn find_sheet_end_references(data: &[u8], sheet_names: &[String]) -> Vec<ViewRef> {
    let mut refs = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if let Some(field) = read_utf16_field(data, offset) {
            for sheet in sheet_names {
                if field == *sheet
                    || field
                        .strip_prefix(sheet.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
                {
                    refs.push(ViewRef {
                        offset,
                        name: sheet.clone(),
                    });
                    break;
                }
            }
            offset = offset.saturating_add(4);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    refs
}

fn find_object_references(data: &[u8]) -> Vec<ObjRef> {
    let mut refs = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if let Some(field) = read_utf16_field(data, offset) {
            if let Some(inner) = field
                .strip_prefix("<objID=")
                .and_then(|s| s.strip_suffix('>'))
                && let Ok(id) = inner.parse::<u32>()
                && id != 0
            {
                refs.push(ObjRef { offset, id });
            }
            offset = offset.saturating_add(4);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    refs
}

fn find_obj_owner(refs: &[ObjRef], offset: usize) -> Option<&ObjRef> {
    let pos = refs.partition_point(|r| r.offset <= offset);
    let r = pos.checked_sub(1).and_then(|i| refs.get(i))?;
    (offset.saturating_sub(r.offset) <= MAX_OWNER_DISTANCE).then_some(r)
}

fn find_view_owner(refs: &[ViewRef], offset: usize) -> Option<&ViewRef> {
    let pos = refs.partition_point(|r| r.offset <= offset);
    let r = pos.checked_sub(1).and_then(|i| refs.get(i))?;
    (offset.saturating_sub(r.offset) <= MAX_OWNER_DISTANCE).then_some(r)
}

fn scan_callout_targets(
    data: &[u8],
    begin: usize,
    end: usize,
    obj_refs: &[ObjRef],
) -> BTreeSet<u32> {
    let mut has_cutting = false;
    let mut off = begin;
    while off.saturating_add(4) <= end {
        if let Some(f) = read_utf16_field(data, off)
            && matches!(f.as_str(), "CHAIN_THICK" | "CHAIN_THICK2")
        {
            has_cutting = true;
            break;
        }
        off = off.saturating_add(1);
    }
    if !has_cutting {
        return BTreeSet::new();
    }

    let mut letters: BTreeMap<char, usize> = BTreeMap::new();
    let mut pos = begin;
    while pos.saturating_add(TEXT_PREFIX_BYTES) <= end {
        if read_u32_le_at(data, pos).is_some_and(is_text_opcode)
            && read_u32_le_at(data, pos.saturating_add(4)) == Some(TEXT_PAYLOAD)
            && let Some(val) = read_utf16_field(data, pos.saturating_add(48))
            && val.len() == 1
            && let Some(ch) = val.chars().next()
            && ch.is_ascii_uppercase()
        {
            let entry = letters.entry(ch).or_insert(0);
            *entry = entry.saturating_add(1);
        }
        pos = pos.saturating_add(1);
    }

    let mut targets = BTreeSet::new();
    let search_end = data.len().min(end.saturating_add(100_000));
    for (letter, count) in letters {
        if count < 2 {
            continue;
        }
        let label = format!("{letter}-{letter}");
        let mut scan = end;
        while scan.saturating_add(TEXT_PREFIX_BYTES) <= search_end {
            if read_u32_le_at(data, scan).is_some_and(is_text_opcode)
                && read_u32_le_at(data, scan.saturating_add(4)) == Some(TEXT_PAYLOAD)
                && read_utf16_field(data, scan.saturating_add(48)).as_deref() == Some(&label)
            {
                if let Some(obj) = find_obj_owner(obj_refs, scan) {
                    targets.insert(obj.id);
                }
                break;
            }
            scan = scan.saturating_add(1);
        }
    }
    targets
}

fn find_section_callouts(data: &[u8], obj_refs: &[ObjRef]) -> Vec<SectionCallout> {
    let mut boundaries = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(4) <= data.len() {
        if let Some(field) = read_utf16_field(data, offset) {
            if field.starts_with("Display State-") || field.starts_with("Stav zobrazení-") {
                boundaries.push(offset);
            }
            offset = offset.saturating_add(4);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    boundaries.push(data.len());

    let mut out = Vec::new();
    for pair in boundaries.windows(2) {
        if let (Some(&begin), Some(&end)) = (pair.first(), pair.get(1)) {
            let targets = scan_callout_targets(data, begin, end, obj_refs);
            if !targets.is_empty() {
                out.push(SectionCallout {
                    begin,
                    end,
                    target_object_ids: targets,
                });
            }
        }
    }
    out
}

impl OwnershipIndex {
    fn build(data: &[u8], query: &DisplayListQuery<'_>) -> Option<Self> {
        let known: BTreeSet<&str> = query.all_view_names.iter().map(String::as_str).collect();
        let selected_views: BTreeSet<String> = query.selected_view_names.iter().cloned().collect();
        let selected_objects: BTreeSet<u32> = query.selected_object_ids.iter().copied().collect();
        let has_view_selection = !known.is_empty() && !selected_views.is_empty();
        let has_sheet_selection =
            !query.all_sheet_names.is_empty() && !query.selected_sheet_name.is_empty();
        if !has_view_selection && selected_objects.is_empty() && !has_sheet_selection {
            return None;
        }
        let view_refs = find_view_references(data, &known);
        let obj_refs = find_object_references(data);
        let section_callouts = find_section_callouts(data, &obj_refs);
        let sheet_end_refs = find_sheet_end_references(data, query.all_sheet_names);
        if view_refs.is_empty() && obj_refs.is_empty() && sheet_end_refs.is_empty() {
            return None;
        }
        Some(Self {
            view_refs,
            obj_refs,
            section_callouts,
            sheet_end_refs,
            selected_views,
            selected_objects,
            has_sheet_selection,
            selected_sheet_name: query.selected_sheet_name.to_owned(),
        })
    }

    fn owner_label(&self, offset: usize) -> Option<String> {
        if let Some(sec) = self
            .section_callouts
            .iter()
            .find(|c| offset >= c.begin && offset < c.end)
        {
            let target = sec
                .target_object_ids
                .iter()
                .find(|id| self.selected_objects.contains(id))?;
            return Some(format!("section-callout={target}"));
        }
        if !self.selected_objects.is_empty()
            && let Some(obj) = find_obj_owner(&self.obj_refs, offset)
        {
            return self
                .selected_objects
                .contains(&obj.id)
                .then(|| format!("objID={}", obj.id));
        }
        if let Some(view) = find_view_owner(&self.view_refs, offset)
            && self.selected_views.contains(&view.name)
        {
            return Some(view.name.clone());
        }
        if self.has_sheet_selection {
            let pos = self.sheet_end_refs.partition_point(|r| r.offset < offset);
            if let Some(sheet_ref) = self.sheet_end_refs.get(pos)
                && sheet_ref.name == self.selected_sheet_name
            {
                return Some(format!("sheet={}", sheet_ref.name));
            }
        }
        None
    }
}

fn read_line_style(data: &[u8], command_offset: usize) -> LineStyle {
    let start = command_offset.saturating_sub(80);
    let mut pattern = LinePattern::Solid;
    let mut weight = 0i32;

    let mut offset = start;
    while offset.saturating_add(4) <= command_offset {
        if let Some(field) = read_utf16_field(data, offset)
            && let Some(&units) = data.get(offset.saturating_add(3))
            && units != 0xFF
            && offset
                .saturating_add(4)
                .saturating_add(field.len().saturating_mul(2))
                == command_offset
        {
            pattern = match field.as_str() {
                "HIDDEN" => LinePattern::Hidden,
                "CENTER" => LinePattern::Center,
                "CHAIN" => LinePattern::Chain,
                "CHAIN_THICK" | "CHAIN_THICK2" => LinePattern::ChainThick,
                "PHANTOM" => LinePattern::Phantom,
                "STITCH" => LinePattern::Stitch,
                _ => LinePattern::Solid,
            };
            if offset >= 22
                && read_u32_le_at(data, offset.saturating_sub(22)) == Some(12)
                && let Some(w) = read_u32_le_at(data, offset.saturating_sub(14))
                && w <= 10
            {
                weight = i32::try_from(w).unwrap_or(0);
            }
            break;
        }
        offset = offset.saturating_add(1);
    }

    LineStyle {
        rgb: 0,
        pattern,
        source_line_style: 0,
        source_line_weight: weight,
    }
}

fn is_sheet_coord(value: f64, max: f64) -> bool {
    value.is_finite() && value >= 0.0 && value <= max
}

fn validate_sheet_size(query: &DisplayListQuery<'_>, context: &str) -> Result<()> {
    if !query.sheet_width_m.is_finite()
        || !query.sheet_height_m.is_finite()
        || query.sheet_width_m <= 0.0
        || query.sheet_height_m <= 0.0
    {
        return Err(Error::InvalidArgument {
            reason: format!("{context} requires a physical sheet size"),
        });
    }
    Ok(())
}

fn parse_line_at(
    data: &[u8],
    offset: usize,
    owner_label: &str,
    query: &DisplayListQuery<'_>,
    max_diag: f64,
    seen: &mut BTreeSet<(u64, u64, u64, u64)>,
) -> Option<Line2D> {
    let sx = read_f64_le_at(data, offset.checked_add(8)?)?;
    let sy = read_f64_le_at(data, offset.checked_add(16)?)?;
    let sz = read_f64_le_at(data, offset.checked_add(24)?)?;
    let ex = read_f64_le_at(data, offset.checked_add(32)?)?;
    let ey = read_f64_le_at(data, offset.checked_add(40)?)?;
    let ez = read_f64_le_at(data, offset.checked_add(48)?)?;
    if !is_sheet_coord(sx, query.sheet_width_m)
        || !is_sheet_coord(ex, query.sheet_width_m)
        || !is_sheet_coord(sy, query.sheet_height_m)
        || !is_sheet_coord(ey, query.sheet_height_m)
        || !sz.is_finite()
        || !ez.is_finite()
        || sz.abs() > 1000.0
        || ez.abs() > 1000.0
    {
        return None;
    }
    let len = (ex - sx).hypot(ey - sy);
    let key = (sx.to_bits(), sy.to_bits(), ex.to_bits(), ey.to_bits());
    let rev = (ex.to_bits(), ey.to_bits(), sx.to_bits(), sy.to_bits());
    if !len.is_finite()
        || len <= 1e-10
        || len > max_diag
        || seen.contains(&key)
        || seen.contains(&rev)
    {
        return None;
    }
    seen.insert(key);
    Some(Line2D {
        start: Vec2 { x: sx, y: sy },
        end: Vec2 { x: ex, y: ey },
        style: read_line_style(data, offset),
        source_table: format!("Contents/DisplayLists/line/{owner_label}"),
    })
}

/// Reads confirmed two-point line commands from `Contents/DisplayLists`.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] if the sheet dimensions are not positive finite values.
pub fn read_display_list_lines(
    display_lists: &[u8],
    query: &DisplayListQuery<'_>,
) -> Result<Vec<Line2D>> {
    validate_sheet_size(query, "DisplayLists line reader")?;
    if display_lists.len() < LINE_PAYLOAD_BYTES {
        return Ok(Vec::new());
    }
    let Some(index) = OwnershipIndex::build(display_lists, query) else {
        return Ok(Vec::new());
    };

    let max_diag = query.sheet_width_m.hypot(query.sheet_height_m) + 1e-9;
    let mut lines = Vec::new();
    let mut seen: BTreeSet<(u64, u64, u64, u64)> = BTreeSet::new();
    let mut offset = 0usize;

    while offset.saturating_add(LINE_PAYLOAD_BYTES) <= display_lists.len() {
        if read_u32_le_at(display_lists, offset) == Some(LINE_OPCODE)
            && read_u32_le_at(display_lists, offset.saturating_add(4)) == Some(TWO_POINT_PAYLOAD)
            && let Some(owner_label) = index.owner_label(offset)
            && let Some(line) = parse_line_at(
                display_lists,
                offset,
                &owner_label,
                query,
                max_diag,
                &mut seen,
            )
        {
            lines.push(line);
            offset = offset.saturating_add(LINE_PAYLOAD_BYTES);
            continue;
        }
        offset = offset.saturating_add(1);
    }

    Ok(lines)
}

fn parse_arc_at(
    data: &[u8],
    offset: usize,
    sheet_w: f64,
    sheet_h: f64,
) -> Option<(Vec2, Vec2, Vec2, f64)> {
    let sx = read_f64_le_at(data, offset.checked_add(8)?)?;
    let sy = read_f64_le_at(data, offset.checked_add(16)?)?;
    let sz = read_f64_le_at(data, offset.checked_add(24)?)?;
    let ex = read_f64_le_at(data, offset.checked_add(32)?)?;
    let ey = read_f64_le_at(data, offset.checked_add(40)?)?;
    let ez = read_f64_le_at(data, offset.checked_add(48)?)?;
    let cx = read_f64_le_at(data, offset.checked_add(56)?)?;
    let cy = read_f64_le_at(data, offset.checked_add(64)?)?;
    let cz = read_f64_le_at(data, offset.checked_add(72)?)?;
    let nx = read_f64_le_at(data, offset.checked_add(80)?)?;
    let ny = read_f64_le_at(data, offset.checked_add(88)?)?;
    let nz = read_f64_le_at(data, offset.checked_add(96)?)?;

    if !is_sheet_coord(sx, sheet_w)
        || !is_sheet_coord(ex, sheet_w)
        || !is_sheet_coord(cx, sheet_w)
        || !is_sheet_coord(sy, sheet_h)
        || !is_sheet_coord(ey, sheet_h)
        || !is_sheet_coord(cy, sheet_h)
        || !sz.is_finite()
        || !ez.is_finite()
        || !cz.is_finite()
        || !nx.is_finite()
        || !ny.is_finite()
        || !nz.is_finite()
        || (sz - ez).abs() > 1e-8
        || (sz - cz).abs() > 1e-8
        || nx.abs() > 1e-8
        || ny.abs() > 1e-8
        || (nz.abs() - 1.0).abs() > 1e-8
    {
        return None;
    }
    let sr = (sx - cx).hypot(sy - cy);
    let er = (ex - cx).hypot(ey - cy);
    if !sr.is_finite()
        || sr <= 1e-6
        || sr > sheet_w.hypot(sheet_h)
        || (sr - er).abs() > (sr * 1e-5).max(1e-7)
    {
        return None;
    }
    Some((
        Vec2 { x: sx, y: sy },
        Vec2 { x: ex, y: ey },
        Vec2 { x: cx, y: cy },
        nz,
    ))
}

/// Reads opcode-128/payload-2 circular arcs from `Contents/DisplayLists`.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] if the sheet dimensions are not positive finite values.
pub fn read_display_list_arcs(
    display_lists: &[u8],
    query: &DisplayListQuery<'_>,
) -> Result<Vec<Arc2D>> {
    validate_sheet_size(query, "DisplayLists arc reader")?;
    if display_lists.len() < ARC_PAYLOAD_BYTES {
        return Ok(Vec::new());
    }
    let Some(index) = OwnershipIndex::build(display_lists, query) else {
        return Ok(Vec::new());
    };

    let mut arcs = Vec::new();
    let mut seen: BTreeSet<(u64, u64, u64, u64, u64, u64)> = BTreeSet::new();
    let mut offset = 0usize;

    while offset.saturating_add(ARC_PAYLOAD_BYTES) <= display_lists.len() {
        if read_u32_le_at(display_lists, offset) != Some(ARC_OPCODE)
            || read_u32_le_at(display_lists, offset.saturating_add(4)) != Some(ARC_PAYLOAD)
        {
            offset = offset.saturating_add(1);
            continue;
        }
        let Some(owner_label) = index.owner_label(offset) else {
            offset = offset.saturating_add(1);
            continue;
        };
        if let Some((start, end, center, normal_z)) = parse_arc_at(
            display_lists,
            offset,
            query.sheet_width_m,
            query.sheet_height_m,
        ) {
            let key = (
                start.x.to_bits(),
                start.y.to_bits(),
                end.x.to_bits(),
                end.y.to_bits(),
                center.x.to_bits(),
                center.y.to_bits(),
            );
            if seen.insert(key) {
                arcs.push(Arc2D {
                    start,
                    end,
                    center,
                    normal_z,
                    style: read_line_style(display_lists, offset),
                    source_table: format!("Contents/DisplayLists/arc/{owner_label}"),
                });
                offset = offset.saturating_add(ARC_PAYLOAD_BYTES);
                continue;
            }
        }
        offset = offset.saturating_add(1);
    }

    Ok(arcs)
}

fn find_text_styles(data: &[u8]) -> Vec<TextStyleRef> {
    let mut styles = Vec::new();
    let mut offset = 0usize;
    while offset.saturating_add(TEXT_STYLE_PREFIX_BYTES) <= data.len() {
        let opcode = read_u32_le_at(data, offset).unwrap_or(0);
        if (opcode != TEXT_STYLE_OPCODE && opcode != 126)
            || read_u32_le_at(data, offset.saturating_add(4)) != Some(TEXT_STYLE_PAYLOAD)
        {
            offset = offset.saturating_add(1);
            continue;
        }
        let mut height = read_f64_le_at(data, offset.saturating_add(8)).unwrap_or(0.0);
        if height == -1.0 {
            let points = read_u32_le_at(data, offset.saturating_add(16)).unwrap_or(0);
            if points == 0 || points > 72 {
                offset = offset.saturating_add(1);
                continue;
            }
            height = f64::from(points) * 0.0254 / 72.0 * 0.75;
        }
        if let Some(style_name) = read_utf16_field(data, offset.saturating_add(40))
            && !style_name.is_empty()
            && height.is_finite()
            && (0.0001..=0.02).contains(&height)
        {
            let bold = (read_u32_le_at(data, offset.saturating_add(36)).unwrap_or(0) & 8) != 0;
            styles.push(TextStyleRef {
                offset,
                height_m: height,
                font_family: style_name,
                bold,
            });
            offset = offset.saturating_add(TEXT_STYLE_PREFIX_BYTES);
        } else {
            offset = offset.saturating_add(1);
        }
    }
    styles
}

fn find_text_style(styles: &[TextStyleRef], offset: usize) -> Option<&TextStyleRef> {
    let pos = styles.partition_point(|s| s.offset <= offset);
    let s = pos.checked_sub(1).and_then(|i| styles.get(i))?;
    (offset.saturating_sub(s.offset) <= MAX_TEXT_STYLE_DISTANCE).then_some(s)
}

fn read_text_rendered_width(data: &[u8], field_offset: usize) -> Option<f64> {
    let units = usize::from(*data.get(field_offset.checked_add(3)?)?);
    if units == 0 || units == 0xFF {
        return None;
    }
    let suffix = field_offset
        .checked_add(4)?
        .checked_add(units.checked_mul(2)?)?;
    if read_u16_le_at(data, suffix) != Some(1)
        || read_u32_le_at(data, suffix.checked_add(2)?) != u32::try_from(units).ok()
    {
        return None;
    }
    let floats_start = suffix.checked_add(6)?;
    let mut width = 0.0f64;
    for i in 0..units {
        let adv = read_f32_le_at(data, floats_start.checked_add(i.checked_mul(4)?)?)?;
        if !adv.is_finite() || !(0.0..=1.0).contains(&adv) {
            return None;
        }
        width += f64::from(adv);
    }
    (width > 0.0 && width <= 2.0).then_some(width)
}

fn normalize_angle(angle: f64) -> f64 {
    let k = (angle / TWO_PI).round();
    let rem = angle - k * TWO_PI;
    if rem.abs() < 1e-10 { 0.0 } else { rem }
}

fn parse_text_annotation_at(
    data: &[u8],
    offset: usize,
    opcode: u32,
    owner_label: &str,
    query: &DisplayListQuery<'_>,
    text_styles: &[TextStyleRef],
    seen: &mut BTreeSet<(String, u64, u64, u64, String)>,
) -> Option<TextAnnotation> {
    let ox = read_f64_le_at(data, offset.checked_add(8)?)?;
    let oy = read_f64_le_at(data, offset.checked_add(16)?)?;
    let z = read_f64_le_at(data, offset.checked_add(24)?)?;
    let raw_rot = read_f64_le_at(data, offset.checked_add(36)?)?;
    let value = read_utf16_field(data, offset.checked_add(48)?)?;
    if !is_sheet_coord(ox, query.sheet_width_m)
        || !is_sheet_coord(oy, query.sheet_height_m)
        || !z.is_finite()
        || z.abs() > 1000.0
        || !raw_rot.is_finite()
        || raw_rot.abs() > TWO_PI + 1e-6
    {
        return None;
    }
    let rotation = normalize_angle(raw_rot);
    if !seen.insert((
        value.clone(),
        ox.to_bits(),
        oy.to_bits(),
        rotation.to_bits(),
        owner_label.to_owned(),
    )) {
        return None;
    }
    let style = find_text_style(text_styles, offset);
    Some(TextAnnotation {
        text: value,
        origin: Vec2 { x: ox, y: oy },
        rotation_radians: rotation,
        height: style.map_or(DEFAULT_DIM_TEXT_HEIGHT_M, |s| s.height_m),
        width: 0.0,
        font_family: style.map_or_else(|| "Century Gothic".to_owned(), |s| s.font_family.clone()),
        source_table: format!("Contents/DisplayLists/text/{opcode}/{owner_label}"),
        anchor: TextAnchor::Start,
        rendered_width: read_text_rendered_width(data, offset.saturating_add(48)).unwrap_or(0.0),
        height_is_cap_height: true,
        bold: style.is_some_and(|s| s.bold),
    })
}

/// Reads confirmed sheet-space text commands from `Contents/DisplayLists`.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] if the sheet dimensions are not positive finite values.
pub fn read_display_list_text(
    display_lists: &[u8],
    query: &DisplayListQuery<'_>,
) -> Result<Vec<TextAnnotation>> {
    validate_sheet_size(query, "DisplayLists text reader")?;
    if display_lists.len() < TEXT_PREFIX_BYTES {
        return Ok(Vec::new());
    }
    let Some(index) = OwnershipIndex::build(display_lists, query) else {
        return Ok(Vec::new());
    };
    let text_styles = find_text_styles(display_lists);

    let mut annotations = Vec::new();
    let mut seen: BTreeSet<(String, u64, u64, u64, String)> = BTreeSet::new();
    let mut offset = 0usize;

    while offset.saturating_add(TEXT_PREFIX_BYTES) <= display_lists.len() {
        let opcode = read_u32_le_at(display_lists, offset).unwrap_or(0);
        if is_text_opcode(opcode)
            && read_u32_le_at(display_lists, offset.saturating_add(4)) == Some(TEXT_PAYLOAD)
            && let Some(owner_label) = index.owner_label(offset)
            && let Some(ann) = parse_text_annotation_at(
                display_lists,
                offset,
                opcode,
                &owner_label,
                query,
                &text_styles,
                &mut seen,
            )
        {
            annotations.push(ann);
        }
        offset = offset.saturating_add(1);
    }

    Ok(annotations)
}

/// Maps serialized display-object IDs in `Contents/Definition` to one drawing sheet.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_display_object_ids(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<u32>> {
    const DEF_OBJ_SUFFIX: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0x4A];
    const LEGACY_NOTE_SUFFIX: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x46];

    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }
    let sheet_refs = find_exact_references(definition, &known_sheets);
    if sheet_refs.is_empty() {
        return Ok(Vec::new());
    }

    let mut ids = BTreeSet::new();
    let mut offset = 0usize;
    while offset.saturating_add(12) <= definition.len() {
        let suffix = definition.get(offset.saturating_add(4)..offset.saturating_add(12));
        if suffix == Some(DEF_OBJ_SUFFIX.as_slice())
            || suffix == Some(LEGACY_NOTE_SUFFIX.as_slice())
        {
            let id = read_u32_le_at(definition, offset).unwrap_or(0);
            if id > 0 && id <= 10_000_000 {
                let pos = sheet_refs.partition_point(|r| r.offset <= offset);
                if let Some(owner) = pos.checked_sub(1).and_then(|i| sheet_refs.get(i))
                    && owner.name == sheet_name
                {
                    ids.insert(id);
                }
            }
        }
        offset = offset.saturating_add(1);
    }

    Ok(ids.into_iter().collect())
}
