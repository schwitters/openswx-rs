//! Full cached drawing-sheet composition combining views, shaded faces, display lists,
//! sheet format, tables, dimensions, and BOM balloons.

use std::collections::{BTreeMap, BTreeSet};

use crate::drawing::appearance::{read_appearances, read_scene_lights};
use crate::drawing::balloon::read_legacy_bom_balloons;
use crate::drawing::binary_scan::usize_to_f64;
use crate::drawing::dimension::read_legacy_dimensions;
use crate::drawing::display_list::{
    DisplayListQuery, read_display_list_arcs, read_display_list_lines, read_display_list_text,
    read_display_object_ids,
};
use crate::drawing::face_tessellation::read_face_tessellations;
use crate::drawing::placement::{
    find_configured_line_weight, find_drawing_sheet_range, find_section_assembly_names,
    find_standard_sheet_size, parse_keyword_views, read_print_line_weights, read_view_placements,
    resolve_view_buckets,
};
use crate::drawing::shading::{faces_for_view, rasterize_shaded_view};
use crate::drawing::sheet_format::{
    read_sheet_format_lines, read_sheet_format_text, read_sketch_bitmap,
};
use crate::drawing::tables::read_tables_xml;
use crate::drawing::view_edges::{ViewLineWeights, emit_view_edges};
use crate::drawing::view_geometry::read_view_buckets;
use crate::drawing::weldment_table::{
    read_legacy_weldment_table_lines, read_legacy_weldment_table_text,
};
use crate::drawing::{
    BomBalloon, DrawingEntity, DrawingSheetGeometry, FilledTriangle2D, Line2D, TextAnchor,
    TextAnnotation, Vec2,
};
use crate::error::{Error, Result};

const BALLOON_LABEL_TOL_M: f64 = 0.008;
const TWO_PI: f64 = std::f64::consts::TAU;

/// Raw container stream slices passed to [`read_cached_sheet`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CachedSheetStreams<'a> {
    /// `swXmlContents/KeyWords` stream bytes.
    pub keywords: &'a [u8],
    /// `Contents/Definition` stream bytes.
    pub definition: &'a [u8],
    /// `Contents/VBLists` stream bytes.
    pub vb_lists: &'a [u8],
    /// Optional `swXmlContents/Tables` stream bytes.
    pub tables: &'a [u8],
    /// Optional `Contents/DisplayLists` stream bytes.
    pub display_lists: &'a [u8],
    /// Optional `Contents/SketchBitmapN` stream bytes.
    pub sketch_bitmap: &'a [u8],
    /// Optional `Contents/Printing` stream bytes.
    pub printing: &'a [u8],
}

fn display_object_id(source_table: &str) -> &str {
    let Some(begin) = source_table.find("objID=") else {
        return "";
    };
    let tail = source_table.get(begin..).unwrap_or("");
    tail.split('/').next().unwrap_or("")
}

fn angle_diff(a: f64, b: f64) -> f64 {
    let d = a - b;
    (d - (d / TWO_PI).round() * TWO_PI).abs()
}

fn find_unique_leader_landing(
    text: &TextAnnotation,
    tangent: Vec2,
    normal: Vec2,
    entities: &[DrawingEntity],
) -> Option<Vec2> {
    let owner = display_object_id(&text.source_table);
    let mut landing: Option<Vec2> = None;
    for entity in entities {
        let DrawingEntity::Line(line) = entity else {
            continue;
        };
        if !line.source_table.starts_with("Contents/DisplayLists/line/")
            || display_object_id(&line.source_table) != owner
        {
            continue;
        }
        let delta = Vec2 {
            x: line.end.x - line.start.x,
            y: line.end.y - line.start.y,
        };
        let len = delta.x.hypot(delta.y);
        if len < text.height
            || len > 3.0 * text.height
            || (delta.x * normal.x + delta.y * normal.y).abs() > 1e-8
        {
            continue;
        }
        let mid = Vec2 {
            x: (line.start.x + line.end.x) * 0.5,
            y: (line.start.y + line.end.y) * 0.5,
        };
        let off = Vec2 {
            x: text.origin.x - mid.x,
            y: text.origin.y - mid.y,
        };
        if (off.x * tangent.x + off.y * tangent.y).abs() > len * 0.5 + text.height
            || (off.x * normal.x + off.y * normal.y).abs() > text.height
        {
            continue;
        }
        if landing.is_some() {
            return None;
        }
        landing = Some(mid);
    }
    landing
}

fn align_leader_label(text: &mut TextAnnotation, entities: &[DrawingEntity]) {
    if text.text.is_empty()
        || text.text.len() > 6
        || text.height <= 0.0
        || !text.text.bytes().all(|b| b.is_ascii_digit())
    {
        return;
    }
    let tangent = Vec2 {
        x: text.rotation_radians.cos(),
        y: text.rotation_radians.sin(),
    };
    let normal = Vec2 {
        x: -tangent.y,
        y: tangent.x,
    };
    let Some(land) = find_unique_leader_landing(text, tangent, normal, entities) else {
        return;
    };
    let clearance = (text.origin.x - land.x) * normal.x + (text.origin.y - land.y) * normal.y;
    let gap = text.height * 0.2;
    if clearance < gap {
        text.origin = Vec2 {
            x: land.x + normal.x * gap,
            y: land.y + normal.y * gap,
        };
        text.anchor = TextAnchor::Middle;
    }
}

fn find_unique_angular_circle(owner: &str, entities: &[DrawingEntity]) -> Option<(Vec2, f64)> {
    let mut circle_center: Option<Vec2> = None;
    let mut radius = 0.0f64;
    for entity in entities {
        let DrawingEntity::Arc(arc) = entity else {
            continue;
        };
        if !arc.source_table.starts_with("Contents/DisplayLists/arc/")
            || display_object_id(&arc.source_table) != owner
        {
            continue;
        }
        let r = (arc.start.x - arc.center.x).hypot(arc.start.y - arc.center.y);
        if let Some(cc) = circle_center
            && ((cc.x - arc.center.x).hypot(cc.y - arc.center.y) > 1e-8
                || (radius - r).abs() > 1e-8)
        {
            return None;
        }
        circle_center = Some(arc.center);
        radius = r;
    }
    circle_center.map(|c| (c, radius))
}

fn align_angular_dimension_label(text: &mut TextAnnotation, entities: &[DrawingEntity]) {
    let Some(number) = text.text.strip_suffix('°') else {
        return;
    };
    if number.is_empty()
        || text.height <= 0.0
        || !number
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return;
    }
    let owner = display_object_id(&text.source_table);
    let Some((center, radius)) = find_unique_angular_circle(owner, entities) else {
        return;
    };
    if radius <= text.height {
        return;
    }
    let normal = Vec2 {
        x: -text.rotation_radians.sin(),
        y: text.rotation_radians.cos(),
    };
    let off = Vec2 {
        x: text.origin.x - center.x,
        y: text.origin.y - center.y,
    };
    if (off.x.hypot(off.y) - radius).abs() > 3.0 * text.height {
        return;
    }
    let side = if off.x * normal.x + off.y * normal.y >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let half_w = text.height * 0.35 * usize_to_f64(number.len().saturating_add(1));
    if half_w >= radius {
        return;
    }
    let curvature = if side < 0.0 {
        radius - (radius * radius - half_w * half_w).sqrt()
    } else {
        0.0
    };
    let dist = side * radius + text.height * 0.2 + curvature;
    text.origin = Vec2 {
        x: center.x + normal.x * dist,
        y: center.y + normal.y * dist,
    };
    text.anchor = TextAnchor::Middle;
}

fn point_on_line_seg(point: Vec2, line: &Line2D) -> bool {
    let dx = line.end.x - line.start.x;
    let dy = line.end.y - line.start.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-16 {
        return false;
    }
    let ox = point.x - line.start.x;
    let oy = point.y - line.start.y;
    let cross = (ox * dy - oy * dx).abs();
    let param = (ox * dx + oy * dy) / len_sq;
    cross <= 1e-8 * len_sq.sqrt() && (-1e-8..=1.0 + 1e-8).contains(&param)
}

fn find_display_list_arrowheads(lines: &[Line2D]) -> Vec<FilledTriangle2D> {
    let same_pt = |l: Vec2, r: Vec2| (l.x - r.x).hypot(l.y - r.y) < 1e-8;
    let mut triangles = Vec::new();
    let mut seen: BTreeSet<(String, u64, u64)> = BTreeSet::new();

    for (first, left) in lines.iter().enumerate() {
        if !left
            .source_table
            .starts_with("Contents/DisplayLists/line/objID=")
        {
            continue;
        }
        for right in lines.get(first.saturating_add(1)..).unwrap_or(&[]) {
            if left.source_table != right.source_table {
                continue;
            }
            let (tip, lb, rb) = if same_pt(left.start, right.start) {
                (left.start, left.end, right.end)
            } else if same_pt(left.start, right.end) {
                (left.start, left.end, right.start)
            } else if same_pt(left.end, right.start) {
                (left.end, left.start, right.end)
            } else if same_pt(left.end, right.end) {
                (left.end, left.start, right.start)
            } else {
                continue;
            };
            let ll = (lb.x - tip.x).hypot(lb.y - tip.y);
            let rl = (rb.x - tip.x).hypot(rb.y - tip.y);
            let bw = (lb.x - rb.x).hypot(lb.y - rb.y);
            if !(5e-4..=5e-3).contains(&ll)
                || !(5e-4..=5e-3).contains(&rl)
                || !(2e-4..=3e-3).contains(&bw)
            {
                continue;
            }
            let closed = lines.iter().any(|l| {
                l.source_table == left.source_table
                    && point_on_line_seg(lb, l)
                    && point_on_line_seg(rb, l)
            });
            if closed {
                continue;
            }
            let dot =
                ((lb.x - tip.x) * (rb.x - tip.x) + (lb.y - tip.y) * (rb.y - tip.y)) / (ll * rl);
            if dot.is_finite()
                && dot >= 0.9
                && seen.insert((left.source_table.clone(), tip.x.to_bits(), tip.y.to_bits()))
            {
                triangles.push(FilledTriangle2D {
                    points: [tip, lb, rb],
                    rgb: 0,
                    opacity: 1.0,
                    source_table: format!("{}/arrowhead", left.source_table),
                });
            }
        }
    }
    triangles
}

fn append_weldment_tables(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
    display_text: &mut [TextAnnotation],
    sheet: &mut DrawingSheetGeometry,
) {
    if let Ok(wlines) = read_legacy_weldment_table_lines(definition, sheet_names, sheet_name) {
        for line in wlines {
            sheet.entities.push(DrawingEntity::Line(line));
        }
    }
    let Ok(wtexts) = read_legacy_weldment_table_text(definition, sheet_names, sheet_name) else {
        return;
    };
    let matches = wtexts
        .iter()
        .filter(|a| {
            display_text.iter().any(|c| {
                c.text == a.text && (c.origin.x - a.origin.x).hypot(c.origin.y - a.origin.y) < 0.006
            })
        })
        .count();
    if matches < 3 {
        for ann in wtexts {
            sheet.entities.push(DrawingEntity::Text(ann));
        }
        return;
    }
    for cached in display_text.iter_mut() {
        let mut best: Option<&TextAnnotation> = None;
        let mut best_dist = 0.006;
        for rec in &wtexts {
            if cached.text == rec.text {
                let d = (cached.origin.x - rec.origin.x).hypot(cached.origin.y - rec.origin.y);
                if d < best_dist {
                    best = Some(rec);
                    best_dist = d;
                }
            }
        }
        if let Some(b) = best {
            cached.height = b.height;
        }
    }
    sheet.entities.retain(|e| {
        !matches!(
            e,
            DrawingEntity::Line(l) if l.source_table == "Contents/Definition/moDisplayWeldmentTable_c/grid"
        )
    });
}

fn append_sheet_format_and_tables(
    streams: &CachedSheetStreams<'_>,
    sheet_names: &[String],
    sheet_name: &str,
    display_text: &mut [TextAnnotation],
    sheet: &mut DrawingSheetGeometry,
) {
    let has_raster = sheet
        .entities
        .iter()
        .any(|e| matches!(e, DrawingEntity::RasterImage(_)));
    if let Ok(lines) = read_sheet_format_lines(
        streams.definition,
        sheet_names,
        sheet_name,
        sheet.width_m,
        sheet.height_m,
        has_raster,
    ) {
        let same_pt = |l: Vec2, r: Vec2| (l.x - r.x).abs() < 1e-10 && (l.y - r.y).abs() < 1e-10;
        for line in lines {
            let dup = sheet.entities.iter().any(|e| {
                if let DrawingEntity::Line(ex) = e {
                    (same_pt(ex.start, line.start) && same_pt(ex.end, line.end))
                        || (same_pt(ex.start, line.end) && same_pt(ex.end, line.start))
                } else {
                    false
                }
            });
            if !dup {
                sheet.entities.push(DrawingEntity::Line(line));
            }
        }
    }

    if let Ok(texts) = read_sheet_format_text(streams.definition, sheet_names, sheet_name) {
        for ann in texts {
            let cached = display_text.iter().any(|c| {
                c.text == ann.text
                    && (c.origin.x - ann.origin.x).hypot(c.origin.y - ann.origin.y) < 1e-7
                    && angle_diff(c.rotation_radians, ann.rotation_radians) < 1e-8
            });
            if !cached {
                sheet.entities.push(DrawingEntity::Text(ann));
            }
        }
    }

    append_weldment_tables(
        streams.definition,
        sheet_names,
        sheet_name,
        display_text,
        sheet,
    );

    if !streams.tables.is_empty()
        && let Ok(table_geom) = read_tables_xml(streams.tables)
        && let Some(src) = table_geom.sheets.into_iter().find(|s| s.name == sheet.name)
    {
        sheet.entities.extend(src.entities);
    }
}

fn mark_cached_balloon_leaders(parsed_balloons: &mut [BomBalloon], entities: &[DrawingEntity]) {
    for balloon in parsed_balloons {
        for entity in entities {
            let DrawingEntity::Line(line) = entity else {
                continue;
            };
            if !line.source_table.starts_with("Contents/DisplayLists/line/") {
                continue;
            }
            if (line.start.x - balloon.leader_anchor.x)
                .hypot(line.start.y - balloon.leader_anchor.y)
                < 1e-7
            {
                balloon.has_cached_leader = true;
                balloon.cached_leader_point = line.end;
                break;
            }
            if (line.end.x - balloon.leader_anchor.x).hypot(line.end.y - balloon.leader_anchor.y)
                < 1e-7
            {
                balloon.has_cached_leader = true;
                balloon.cached_leader_point = line.start;
                break;
            }
        }
    }
}

fn filter_native_balloons(
    parsed_balloons: &mut Vec<BomBalloon>,
    display_text: &[TextAnnotation],
    entities: &[DrawingEntity],
) -> BTreeSet<String> {
    let mut native_balloon_ids = BTreeSet::new();
    parsed_balloons.retain(|balloon| {
        for text in display_text {
            if text.text != balloon.text
                || (text.origin.x - balloon.text_origin.x)
                    .hypot(text.origin.y - balloon.text_origin.y)
                    >= BALLOON_LABEL_TOL_M
            {
                continue;
            }
            let id = display_object_id(&text.source_table);
            if id.is_empty() {
                continue;
            }
            let has_frame = entities.iter().any(
                |e| matches!(e, DrawingEntity::Arc(a) if display_object_id(&a.source_table) == id),
            );
            let has_leader = entities.iter().any(|e| {
                if let DrawingEntity::Line(l) = e
                    && display_object_id(&l.source_table) == id
                {
                    (l.start.x - balloon.leader_anchor.x).hypot(l.start.y - balloon.leader_anchor.y)
                        < 1e-7
                        || (l.end.x - balloon.leader_anchor.x)
                            .hypot(l.end.y - balloon.leader_anchor.y)
                            < 1e-7
                } else {
                    false
                }
            });
            if has_frame && has_leader {
                native_balloon_ids.insert(id.to_owned());
                return false;
            }
        }
        true
    });
    native_balloon_ids
}

fn reconcile_balloons_and_display_text(
    mut parsed_balloons: Vec<BomBalloon>,
    mut display_text: Vec<TextAnnotation>,
    arrowhead_counts: &BTreeMap<String, usize>,
    sheet: &mut DrawingSheetGeometry,
) {
    mark_cached_balloon_leaders(&mut parsed_balloons, &sheet.entities);
    let native_balloon_ids =
        filter_native_balloons(&mut parsed_balloons, &display_text, &sheet.entities);

    display_text.retain(|ann| {
        !parsed_balloons.iter().any(|b| {
            ann.text == b.text
                && (ann.origin.x - b.text_origin.x).hypot(ann.origin.y - b.text_origin.y)
                    < BALLOON_LABEL_TOL_M
        })
    });

    let mut text_obj_counts: BTreeMap<String, usize> = BTreeMap::new();
    for ann in &display_text {
        let id = display_object_id(&ann.source_table).to_owned();
        let entry = text_obj_counts.entry(id).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    for mut ann in display_text {
        let id = display_object_id(&ann.source_table).to_owned();
        let ah_count = arrowhead_counts.get(&id).copied().unwrap_or(0);
        let txt_count = text_obj_counts.get(&id).copied().unwrap_or(0);
        if !native_balloon_ids.contains(&id) && !id.is_empty() {
            if ah_count >= 2 {
                ann.font_family = "osifont".to_owned();
                if txt_count == 1 {
                    align_angular_dimension_label(&mut ann, &sheet.entities);
                }
            } else if ah_count == 1 && txt_count == 1 {
                align_leader_label(&mut ann, &sheet.entities);
            }
        }
        let dup = sheet.entities.iter().any(|e| {
            if let DrawingEntity::Text(ex) = e {
                ex.text == ann.text
                    && (ex.origin.x - ann.origin.x).hypot(ex.origin.y - ann.origin.y) < 1e-7
                    && angle_diff(ex.rotation_radians, ann.rotation_radians) < 1e-8
            } else {
                false
            }
        });
        if !dup {
            sheet.entities.push(DrawingEntity::Text(ann));
        }
    }

    for balloon in parsed_balloons {
        sheet.entities.push(DrawingEntity::BomBalloon(balloon));
    }
}

fn append_display_lists(
    streams: &CachedSheetStreams<'_>,
    all_names: &[String],
    kw: &crate::drawing::placement::KeywordViews,
    sheet: &mut DrawingSheetGeometry,
) -> (Vec<TextAnnotation>, BTreeMap<String, usize>) {
    let mut arrowhead_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut display_text = Vec::new();
    if streams.display_lists.is_empty() {
        return (display_text, arrowhead_counts);
    }
    let display_object_ids =
        read_display_object_ids(streams.definition, &kw.sheet_names, &kw.sheet_name)
            .unwrap_or_default();
    let query = DisplayListQuery {
        all_view_names: all_names,
        selected_view_names: &kw.selected,
        sheet_width_m: sheet.width_m,
        sheet_height_m: sheet.height_m,
        selected_object_ids: &display_object_ids,
        all_sheet_names: &kw.sheet_names,
        selected_sheet_name: &kw.sheet_name,
    };
    if let Ok(lines) = read_display_list_lines(streams.display_lists, &query) {
        for tri in find_display_list_arrowheads(&lines) {
            let id = display_object_id(&tri.source_table);
            if !id.is_empty() {
                let entry = arrowhead_counts.entry(id.to_owned()).or_insert(0);
                *entry = entry.saturating_add(1);
            }
            sheet.entities.push(DrawingEntity::FilledTriangle(tri));
        }
        for line in lines {
            sheet.entities.push(DrawingEntity::Line(line));
        }
    }
    if let Ok(arcs) = read_display_list_arcs(streams.display_lists, &query) {
        for arc in arcs {
            sheet.entities.push(DrawingEntity::Arc(arc));
        }
    }
    if let Ok(texts) = read_display_list_text(streams.display_lists, &query) {
        display_text = texts;
    }
    (display_text, arrowhead_counts)
}

fn append_views_and_shading(
    streams: &CachedSheetStreams<'_>,
    all_names: &[String],
    kw: &crate::drawing::placement::KeywordViews,
    sheet: &mut DrawingSheetGeometry,
) -> Result<Vec<crate::drawing::DrawingViewPlacement>> {
    if all_names.is_empty() {
        return Ok(Vec::new());
    }
    let mut section_names =
        find_section_assembly_names(streams.definition, &kw.sheet_names, &kw.sheet_name);
    let sheet_range = find_drawing_sheet_range(streams.definition, &kw.sheet_names, &kw.sheet_name);
    let mut buckets = read_view_buckets(streams.vb_lists)?;
    section_names.retain(|name| buckets.iter().any(|b| b.name == *name));
    let mut placement_names = all_names.to_vec();
    placement_names.extend(section_names.iter().cloned());
    let placements = read_view_placements(streams.definition, &placement_names)?;
    resolve_view_buckets(&mut buckets, &placements, kw);
    let face_tessellations = read_face_tessellations(streams.vb_lists).unwrap_or_default();
    let appearances = read_appearances(streams.vb_lists);
    let scene_lights = read_scene_lights(streams.vb_lists);

    let weights = ViewLineWeights {
        visible: find_configured_line_weight(streams.definition, "Visible").unwrap_or(2),
        hidden: find_configured_line_weight(streams.definition, "Hidden").unwrap_or(0),
        tangent: find_configured_line_weight(streams.definition, "TanVisible").unwrap_or(0),
    };
    let mut selected_placements: BTreeSet<&str> = kw.selected.iter().map(String::as_str).collect();
    for s in &section_names {
        selected_placements.insert(s.as_str());
    }

    for placement in &placements {
        let off = usize::try_from(placement.source_offset).unwrap_or(0);
        if let Some((r_start, r_end)) = sheet_range
            && (off < r_start || off >= r_end)
        {
            continue;
        }
        if !selected_placements.contains(placement.name.as_str()) {
            continue;
        }
        let Some(bucket) = buckets.iter().find(|b| b.name == placement.name) else {
            continue;
        };
        if bucket.source_lines.is_empty() {
            continue;
        }
        let view_faces = faces_for_view(&face_tessellations, bucket, &buckets);
        if bucket.has_suppressed_edge_cache
            && !view_faces.is_empty()
            && let Some(img) =
                rasterize_shaded_view(bucket, placement, &view_faces, &appearances, &scene_lights)
        {
            sheet.entities.push(DrawingEntity::RasterImage(img));
        }
        emit_view_edges(
            bucket,
            placement,
            &view_faces,
            &weights,
            &mut sheet.entities,
        );
    }
    Ok(placements)
}

fn append_legacy_dimensions(
    definition: &[u8],
    kw: &crate::drawing::placement::KeywordViews,
    placements: &[crate::drawing::DrawingViewPlacement],
    sheet: &mut DrawingSheetGeometry,
) {
    let Ok(dims) = read_legacy_dimensions(definition, &kw.sheet_names, &kw.sheet_name) else {
        return;
    };
    let selected: BTreeSet<&str> = kw.selected.iter().map(String::as_str).collect();
    let sel_count = placements
        .iter()
        .filter(|p| selected.contains(p.name.as_str()))
        .count();
    let paper_scale = if sel_count == 1 {
        placements
            .iter()
            .find(|p| selected.contains(p.name.as_str()))
            .map_or(0.0, |p| p.scale)
    } else {
        0.0
    };
    for mut dim in dims {
        dim.paper_length_m = dim.measured_value_m * paper_scale;
        sheet.entities.push(DrawingEntity::Dimension(dim));
    }
}

/// Composes one drawing sheet from `KeyWords`, `Definition`, `VBLists`, and optional
/// `Tables`, `DisplayLists`, `SketchBitmapN`, and `Printing` streams.
///
/// An empty `sheet_name` selects the first real sheet in `KeyWords`.
///
/// # Errors
/// Returns [`Error::NotFound`] if the requested sheet is absent or contains no
/// cached view/table geometry, or propagates parse errors from `VBLists`/`Definition`.
pub fn read_cached_sheet(
    streams: &CachedSheetStreams<'_>,
    sheet_name: &str,
) -> Result<DrawingSheetGeometry> {
    let Some(kw) = parse_keyword_views(streams.keywords, sheet_name) else {
        return Err(Error::NotFound {
            reason: "Requested sheet was not found in KeyWords XML".to_owned(),
        });
    };
    let all_names: Vec<String> = kw.all.iter().cloned().collect();
    let (width_m, height_m) =
        find_standard_sheet_size(streams.definition, &kw.sheet_names, &kw.sheet_name);
    let mut sheet = DrawingSheetGeometry {
        name: kw.sheet_name.clone(),
        entities: Vec::new(),
        width_m,
        height_m,
        line_weights_m: if streams.printing.is_empty() {
            [0.0; 8]
        } else {
            read_print_line_weights(streams.printing).unwrap_or([0.0; 8])
        },
    };

    if !streams.sketch_bitmap.is_empty()
        && let Ok(images) = read_sketch_bitmap(streams.definition, streams.sketch_bitmap)
    {
        for img in images {
            sheet.entities.push(DrawingEntity::RasterImage(img));
        }
    }

    let placements = append_views_and_shading(streams, &all_names, &kw, &mut sheet)?;
    let (mut display_text, arrowhead_counts) =
        append_display_lists(streams, &all_names, &kw, &mut sheet);
    append_sheet_format_and_tables(
        streams,
        &kw.sheet_names,
        &kw.sheet_name,
        &mut display_text,
        &mut sheet,
    );
    append_legacy_dimensions(streams.definition, &kw, &placements, &mut sheet);

    let balloons = read_legacy_bom_balloons(streams.definition, &kw.sheet_names, &kw.sheet_name)
        .unwrap_or_default();
    reconcile_balloons_and_display_text(balloons, display_text, &arrowhead_counts, &mut sheet);

    if sheet.entities.is_empty() {
        return Err(Error::NotFound {
            reason: "No cached view or table geometry found for requested sheet".to_owned(),
        });
    }
    Ok(sheet)
}
