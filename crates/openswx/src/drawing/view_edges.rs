//! Edge visibility, silhouette recovery, and tangent-edge deduplication for one drawing view.

use std::collections::{BTreeMap, BTreeSet};

use crate::drawing::hidden_line::split_line_by_tessellation;
use crate::drawing::placement::{clip_line, column_dot};
use crate::drawing::{
    CachedDrawingView, DrawingEntity, DrawingViewPlacement, FaceTessellation, Line2D, LinePattern,
    LineStyle, LineVisibilitySpan, Vec2, Vec3,
};

const MIN_VISIBILITY_SPAN_M: f64 = 1e-5;
const COINCIDENT_EDGE_TOL_M: f64 = 1e-8;
const MAX_TANGENT_CONNECTOR_LEN_M: f64 = 5e-4;
const TOPOLOGY_ENDPOINT_TOL_M: f64 = 1e-7;

pub(crate) struct ViewLineWeights {
    pub(crate) visible: i32,
    pub(crate) hidden: i32,
    pub(crate) tangent: i32,
}

#[expect(
    clippy::as_conversions,
    reason = "bounded finite f64 quantization to i64 after explicit clamp"
)]
fn quantize(value: f64, tol: f64) -> i64 {
    let scaled = (value / tol).round();
    if !scaled.is_finite() {
        return 0;
    }
    scaled.clamp(-9.0e15, 9.0e15) as i64
}

fn project_pt(placement: &DrawingViewPlacement, point: Vec3) -> Vec2 {
    Vec2 {
        x: placement.scale * column_dot(&placement.model_to_view, 0, point)
            + placement.translation.x,
        y: placement.scale * column_dot(&placement.model_to_view, 1, point)
            + placement.translation.y,
    }
}

fn projected_turn(origin: Vec2, first: Vec2, second: Vec2) -> f64 {
    (first.x - origin.x) * (second.y - origin.y) - (first.y - origin.y) * (second.x - origin.x)
}

fn point_on_segment_dist(point: Vec2, start: Vec2, end: Vec2) -> f64 {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-24 {
        return (point.x - start.x).hypot(point.y - start.y);
    }
    let frac = (((point.x - start.x) * dx + (point.y - start.y) * dy) / len_sq).clamp(0.0, 1.0);
    (point.x - (start.x + frac * dx)).hypot(point.y - (start.y + frac * dy))
}

fn convex_hull_2d(mut points: Vec<Vec2>) -> Vec<Vec2> {
    points.sort_by(|l, r| l.x.total_cmp(&r.x).then_with(|| l.y.total_cmp(&r.y)));
    points.dedup_by(|a, b| a.x == b.x && a.y == b.y);
    if points.len() < 3 {
        return Vec::new();
    }
    let mut hull: Vec<Vec2> = Vec::with_capacity(points.len().saturating_mul(2));
    for &pt in &points {
        while hull.len() >= 2 {
            let n = hull.len();
            if let (Some(&a), Some(&b)) =
                (hull.get(n.saturating_sub(2)), hull.get(n.saturating_sub(1)))
                && projected_turn(a, b, pt) <= 0.0
            {
                hull.pop();
                continue;
            }
            break;
        }
        hull.push(pt);
    }
    let lower_size = hull.len();
    for &pt in points.iter().rev().skip(1) {
        while hull.len() > lower_size {
            let n = hull.len();
            if let (Some(&a), Some(&b)) =
                (hull.get(n.saturating_sub(2)), hull.get(n.saturating_sub(1)))
                && projected_turn(a, b, pt) <= 0.0
            {
                hull.pop();
                continue;
            }
            break;
        }
        hull.push(pt);
    }
    hull.pop();
    hull
}

fn on_hull(hull: &[Vec2], start: Vec2, end: Vec2) -> bool {
    let n = hull.len();
    for i in 0..n {
        let next = i.saturating_add(1);
        let next_idx = if next < n { next } else { 0 };
        if let (Some(&hs), Some(&he)) = (hull.get(i), hull.get(next_idx))
            && point_on_segment_dist(start, hs, he) <= COINCIDENT_EDGE_TOL_M
            && point_on_segment_dist(end, hs, he) <= COINCIDENT_EDGE_TOL_M
        {
            return true;
        }
    }
    false
}

fn find_tangent_edges(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    largest_dir: f64,
) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let mut reps = BTreeSet::new();
    let mut dups = BTreeSet::new();
    if largest_dir >= 0.999 {
        return (reps, dups);
    }
    let mut groups: BTreeMap<[i64; 4], Vec<usize>> = BTreeMap::new();
    for (idx, src) in bucket.source_lines.iter().enumerate() {
        if src.source_record_type != 0x23 {
            continue;
        }
        let s = project_pt(placement, src.start);
        let e = project_pt(placement, src.end);
        let len = (e.x - s.x).hypot(e.y - s.y);
        if !(MIN_VISIBILITY_SPAN_M..=MAX_TANGENT_CONNECTOR_LEN_M).contains(&len) {
            continue;
        }
        let mut sk = [
            quantize(s.x, COINCIDENT_EDGE_TOL_M),
            quantize(s.y, COINCIDENT_EDGE_TOL_M),
        ];
        let mut ek = [
            quantize(e.x, COINCIDENT_EDGE_TOL_M),
            quantize(e.y, COINCIDENT_EDGE_TOL_M),
        ];
        if ek < sk {
            std::mem::swap(&mut sk, &mut ek);
        }
        groups
            .entry([sk[0], sk[1], ek[0], ek[1]])
            .or_default()
            .push(idx);
    }
    for indices in groups.into_values() {
        if indices.len() == 2
            && let (Some(&first), Some(&second)) = (indices.first(), indices.get(1))
        {
            reps.insert(first);
            dups.insert(second);
        }
    }
    (reps, dups)
}

struct EdgeTopology {
    component_sizes: Vec<usize>,
    local_silhouettes: BTreeSet<usize>,
}

fn collect_local_silhouettes(
    connected: &BTreeMap<usize, Vec<usize>>,
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    n: usize,
) -> EdgeTopology {
    let mut component_sizes = vec![0usize; n];
    let mut local_silhouettes = BTreeSet::new();
    for indices in connected.values() {
        for &idx in indices {
            if let Some(slot) = component_sizes.get_mut(idx) {
                *slot = indices.len();
            }
        }
        if indices.len() < 8 {
            continue;
        }
        let mut pts = Vec::with_capacity(indices.len().saturating_mul(2));
        for &idx in indices {
            if let Some(line) = bucket.source_lines.get(idx) {
                pts.push(project_pt(placement, line.start));
                pts.push(project_pt(placement, line.end));
            }
        }
        let hull = convex_hull_2d(pts);
        if hull.len() < 3 {
            continue;
        }
        for &idx in indices {
            if let Some(line) = bucket.source_lines.get(idx)
                && on_hull(
                    &hull,
                    project_pt(placement, line.start),
                    project_pt(placement, line.end),
                )
            {
                local_silhouettes.insert(idx);
            }
        }
    }
    EdgeTopology {
        component_sizes,
        local_silhouettes,
    }
}

fn build_edge_topology(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
) -> EdgeTopology {
    let n = bucket.source_lines.len();
    let mut parents: Vec<usize> = (0..n).collect();
    let find_root = |parents: &mut [usize], mut i: usize| -> usize {
        while let Some(&p) = parents.get(i) {
            if p == i {
                break;
            }
            let gp = parents.get(p).copied().unwrap_or(p);
            if let Some(slot) = parents.get_mut(i) {
                *slot = gp;
            }
            i = gp;
        }
        i
    };

    let mut endpoint_owner: BTreeMap<[i64; 3], usize> = BTreeMap::new();
    for (idx, line) in bucket.source_lines.iter().enumerate() {
        for pt in [line.start, line.end] {
            let key = [
                quantize(pt.x, TOPOLOGY_ENDPOINT_TOL_M),
                quantize(pt.y, TOPOLOGY_ENDPOINT_TOL_M),
                quantize(pt.z, TOPOLOGY_ENDPOINT_TOL_M),
            ];
            if let Some(&other) = endpoint_owner.get(&key) {
                let r1 = find_root(&mut parents, idx);
                let r2 = find_root(&mut parents, other);
                if r1 != r2
                    && let Some(slot) = parents.get_mut(r2)
                {
                    *slot = r1;
                }
            } else {
                endpoint_owner.insert(key, idx);
            }
        }
    }

    let mut connected: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..n {
        let root = find_root(&mut parents, idx);
        connected.entry(root).or_default().push(idx);
    }
    collect_local_silhouettes(&connected, bucket, placement, n)
}

fn is_parallel_hidden_match(
    source: &crate::drawing::Line3D,
    cand: &crate::drawing::Line3D,
    ss: Vec2,
    se: Vec2,
    slen: f64,
    placement: &DrawingViewPlacement,
) -> bool {
    if cand.source_record_type != source.source_record_type {
        return false;
    }
    let sdx = se.x - ss.x;
    let sdy = se.y - ss.y;
    let tx = sdx / slen;
    let ty = sdy / slen;
    let mut cs = project_pt(placement, cand.start);
    let mut ce = project_pt(placement, cand.end);
    let mut cdx = ce.x - cs.x;
    let mut cdy = ce.y - cs.y;
    if sdx * cdx + sdy * cdy < 0.0 {
        std::mem::swap(&mut cs, &mut ce);
        cdx = -cdx;
        cdy = -cdy;
    }
    if (cdx.hypot(cdy) - slen).abs() > 1e-7 {
        return false;
    }
    let s_along = (cs.x - ss.x) * tx + (cs.y - ss.y) * ty;
    let e_along = (ce.x - se.x) * tx + (ce.y - se.y) * ty;
    if s_along.abs() > 1e-7 || e_along.abs() > 1e-7 {
        return false;
    }
    let s_across = (cs.x - ss.x) * -ty + (cs.y - ss.y) * tx;
    let e_across = (ce.x - se.x) * -ty + (ce.y - se.y) * tx;
    let depth_s = (column_dot(&placement.model_to_view, 2, cand.start)
        - column_dot(&placement.model_to_view, 2, source.start))
    .abs();
    let depth_e = (column_dot(&placement.model_to_view, 2, cand.end)
        - column_dot(&placement.model_to_view, 2, source.end))
    .abs();
    (s_across - e_across).abs() <= 1e-7
        && s_across.abs() > 1e-7
        && s_across.abs() <= 0.0002
        && depth_s <= 0.01
        && depth_e <= 0.01
}

fn has_hidden_parallel_companion(
    source_index: usize,
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    largest_dir: f64,
    topology: &EdgeTopology,
    fully_hidden: &[bool],
    fully_hidden_indices: &[usize],
) -> bool {
    if largest_dir < 0.999
        || topology
            .component_sizes
            .get(source_index)
            .copied()
            .unwrap_or(0)
            >= 8
        || fully_hidden.get(source_index).copied().unwrap_or(false)
    {
        return false;
    }
    let Some(source) = bucket.source_lines.get(source_index) else {
        return false;
    };
    if !matches!(source.source_record_type, 0x21 | 0x23) {
        return false;
    }
    let ss = project_pt(placement, source.start);
    let se = project_pt(placement, source.end);
    let slen = (se.x - ss.x).hypot(se.y - ss.y);
    if slen < 0.005 {
        return false;
    }
    fully_hidden_indices.iter().any(|&cand_idx| {
        bucket
            .source_lines
            .get(cand_idx)
            .is_some_and(|cand| is_parallel_hidden_match(source, cand, ss, se, slen, placement))
    })
}

fn is_computed_hidden(line: &Line2D) -> bool {
    line.style.pattern == LinePattern::Hidden
        && (line.source_table.contains("/record=33/") || line.source_table.contains("/record=35/"))
}

fn is_projected_outline_duplicate(hidden: &Line2D, visible_outlines: &[Line2D]) -> bool {
    let hdx = hidden.end.x - hidden.start.x;
    let hdy = hidden.end.y - hidden.start.y;
    let hlen = hdx.hypot(hdy);
    if hlen <= MIN_VISIBILITY_SPAN_M {
        return false;
    }
    for vis in visible_outlines {
        let vdx = vis.end.x - vis.start.x;
        let vdy = vis.end.y - vis.start.y;
        let vlen = vdx.hypot(vdy);
        if vlen <= MIN_VISIBILITY_SPAN_M || (hdx * vdy - hdy * vdx).abs() > 0.005 * hlen * vlen {
            continue;
        }
        if point_on_segment_dist(hidden.start, vis.start, vis.end) <= 0.0002
            && point_on_segment_dist(hidden.end, vis.start, vis.end) <= 0.0002
        {
            return true;
        }
    }
    false
}

fn postprocess_view_entities(
    entities: &mut Vec<DrawingEntity>,
    view_begin: usize,
    visible_weight: i32,
) {
    let mut pts = Vec::new();
    for entity in entities.get(view_begin..).unwrap_or(&[]) {
        if let DrawingEntity::Line(line) = entity {
            pts.push(line.start);
            pts.push(line.end);
        }
    }
    let hull = convex_hull_2d(pts);
    if hull.len() >= 3 {
        for entity in entities.get_mut(view_begin..).unwrap_or(&mut []) {
            if let DrawingEntity::Line(line) = entity
                && is_computed_hidden(line)
                && on_hull(&hull, line.start, line.end)
            {
                line.style.pattern = LinePattern::Solid;
                line.style.source_line_weight = visible_weight;
            }
        }
    }

    let visible_outlines: Vec<Line2D> = entities
        .get(view_begin..)
        .unwrap_or(&[])
        .iter()
        .filter_map(|e| {
            if let DrawingEntity::Line(l) = e
                && l.style.pattern == LinePattern::Solid
            {
                Some(l.clone())
            } else {
                None
            }
        })
        .collect();

    let mut idx = view_begin;
    while idx < entities.len() {
        let drop_it = if let Some(DrawingEntity::Line(l)) = entities.get(idx) {
            is_computed_hidden(l) && is_projected_outline_duplicate(l, &visible_outlines)
        } else {
            false
        };
        if drop_it {
            entities.remove(idx);
        } else {
            idx = idx.saturating_add(1);
        }
    }
}

fn compute_view_visibility(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    view_faces: &[FaceTessellation],
) -> (Vec<Vec<LineVisibilitySpan>>, Vec<bool>, Vec<usize>) {
    let mut visibility_spans = Vec::with_capacity(bucket.source_lines.len());
    let mut fully_hidden = vec![false; bucket.source_lines.len()];
    let mut fully_hidden_indices = Vec::new();
    for (idx, src) in bucket.source_lines.iter().enumerate() {
        let cached_hidden = matches!(src.source_record_type, 0x31 | 0x33);
        let spans = if view_faces.is_empty() {
            vec![LineVisibilitySpan {
                start_fraction: 0.0,
                end_fraction: 1.0,
                hidden: cached_hidden,
            }]
        } else {
            split_line_by_tessellation(src, view_faces, &placement.model_to_view)
        };
        if matches!(src.source_record_type, 0x21 | 0x23)
            && spans.len() == 1
            && spans.first().is_some_and(|s| s.hidden)
        {
            if let Some(slot) = fully_hidden.get_mut(idx) {
                *slot = true;
            }
            fully_hidden_indices.push(idx);
        }
        visibility_spans.push(spans);
    }
    (visibility_spans, fully_hidden, fully_hidden_indices)
}

struct EdgeEmitFlags {
    shaded_hlr: bool,
    shadowed: bool,
    is_tangent_rep: bool,
    substantial_sil: bool,
}

fn emit_single_edge_spans(
    src: &crate::drawing::Line3D,
    spans: &[LineVisibilitySpan],
    placement: &DrawingViewPlacement,
    weights: &ViewLineWeights,
    flags: EdgeEmitFlags,
    entities: &mut Vec<DrawingEntity>,
) {
    let cached_hidden = matches!(src.source_record_type, 0x31 | 0x33);
    let complete_occlusion = spans.len() == 1 && spans.first().is_some_and(|s| s.hidden);
    for (span_idx, span) in spans.iter().enumerate() {
        let hidden = cached_hidden
            || flags.shadowed
            || (span.hidden && !(complete_occlusion && flags.substantial_sil));
        if flags.shaded_hlr && hidden {
            continue;
        }
        let interp = |f: f64| Vec3 {
            x: src.start.x + (src.end.x - src.start.x) * f,
            y: src.start.y + (src.end.y - src.start.y) * f,
            z: src.start.z + (src.end.z - src.start.z) * f,
        };
        let mut s = project_pt(placement, interp(span.start_fraction));
        let mut e = project_pt(placement, interp(span.end_fraction));
        if !clip_line(placement.clip_bounds, &mut s, &mut e)
            || (e.x - s.x).hypot(e.y - s.y) < MIN_VISIBILITY_SPAN_M
        {
            continue;
        }
        let style = if hidden {
            LineStyle {
                pattern: LinePattern::Hidden,
                source_line_weight: weights.hidden,
                ..LineStyle::default()
            }
        } else if flags.is_tangent_rep {
            LineStyle {
                pattern: LinePattern::Phantom,
                source_line_weight: weights.tangent,
                ..LineStyle::default()
            }
        } else {
            LineStyle {
                source_line_weight: weights.visible,
                ..LineStyle::default()
            }
        };
        entities.push(DrawingEntity::Line(Line2D {
            start: s,
            end: e,
            style,
            source_table: format!(
                "Contents/VBLists/uiViewBucket_c/{}/offset={}/record={}/span={span_idx}",
                placement.name, src.source_offset, src.source_record_type
            ),
        }));
    }
}

/// Emits all clipped visible/hidden/tangent edge entities for one drawing view.
pub(crate) fn emit_view_edges(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    view_faces: &[FaceTessellation],
    weights: &ViewLineWeights,
    entities: &mut Vec<DrawingEntity>,
) {
    let view_begin = entities.len();
    let shaded_hlr = bucket.has_suppressed_edge_cache && !view_faces.is_empty();
    let largest_dir = bucket
        .direction
        .x
        .abs()
        .max(bucket.direction.y.abs())
        .max(bucket.direction.z.abs());
    let (tangent_reps, dup_tangents) = find_tangent_edges(bucket, placement, largest_dir);
    let topology = build_edge_topology(bucket, placement);
    let (visibility_spans, fully_hidden, fully_hidden_indices) =
        compute_view_visibility(bucket, placement, view_faces);

    for (idx, src) in bucket.source_lines.iter().enumerate() {
        if dup_tangents.contains(&idx) {
            continue;
        }
        let Some(spans) = visibility_spans.get(idx) else {
            continue;
        };
        let shadowed = has_hidden_parallel_companion(
            idx,
            bucket,
            placement,
            largest_dir,
            &topology,
            &fully_hidden,
            &fully_hidden_indices,
        );
        let ps = project_pt(placement, src.start);
        let pe = project_pt(placement, src.end);
        let substantial_sil =
            topology.local_silhouettes.contains(&idx) && (pe.x - ps.x).hypot(pe.y - ps.y) >= 0.005;
        emit_single_edge_spans(
            src,
            spans,
            placement,
            weights,
            EdgeEmitFlags {
                shaded_hlr,
                shadowed,
                is_tangent_rep: tangent_reps.contains(&idx),
                substantial_sil,
            },
            entities,
        );
    }
    postprocess_view_entities(entities, view_begin, weights.visible);
}
