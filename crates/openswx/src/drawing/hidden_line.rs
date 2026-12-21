//! Hidden-line visibility classification against cached face tessellations.

use crate::drawing::{FaceTessellation, Line3D, LineVisibilitySpan, Vec3};

const LINEAR_TOLERANCE: f64 = 1e-18;
const BARYCENTRIC_TOLERANCE: f64 = 1e-9;
const DEPTH_TOLERANCE_M: f64 = 1e-7;
const PARAMETER_MERGE_TOLERANCE: f64 = 1e-8;

#[derive(Clone, Copy)]
struct ViewPoint {
    x: f64,
    y: f64,
    depth: f64,
}

#[derive(Clone, Copy)]
struct ParameterInterval {
    start: f64,
    end: f64,
}

fn column_dot(matrix: &[f64; 9], col: usize, point: Vec3) -> f64 {
    let m0 = matrix.get(col).copied().unwrap_or(0.0);
    let m1 = matrix.get(col.saturating_add(3)).copied().unwrap_or(0.0);
    let m2 = matrix.get(col.saturating_add(6)).copied().unwrap_or(0.0);
    m0 * point.x + m1 * point.y + m2 * point.z
}

fn project(matrix: &[f64; 9], point: Vec3) -> ViewPoint {
    ViewPoint {
        x: column_dot(matrix, 0, point),
        y: column_dot(matrix, 1, point),
        depth: column_dot(matrix, 2, point),
    }
}

fn clip_linear_lower_bound(
    value_at_start: f64,
    value_at_end: f64,
    lower_bound: f64,
    interval: &mut ParameterInterval,
) -> bool {
    let delta = value_at_end - value_at_start;
    if delta.abs() < LINEAR_TOLERANCE {
        return value_at_start >= lower_bound;
    }
    let crossing = (lower_bound - value_at_start) / delta;
    if delta > 0.0 {
        interval.start = interval.start.max(crossing);
    } else {
        interval.end = interval.end.min(crossing);
    }
    interval.start < interval.end
}

fn triangle_hidden_interval(
    line_start: ViewPoint,
    line_end: ViewPoint,
    a: ViewPoint,
    b: ViewPoint,
    c: ViewPoint,
) -> Option<ParameterInterval> {
    let denom = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
    if denom.abs() < LINEAR_TOLERANCE {
        return None;
    }
    let weights = |p: ViewPoint| -> [f64; 3] {
        let wa = ((b.y - c.y) * (p.x - c.x) + (c.x - b.x) * (p.y - c.y)) / denom;
        let wb = ((c.y - a.y) * (p.x - c.x) + (a.x - c.x) * (p.y - c.y)) / denom;
        [wa, wb, 1.0 - wa - wb]
    };

    let sw = weights(line_start);
    let ew = weights(line_end);
    let mut interval = ParameterInterval {
        start: 0.0,
        end: 1.0,
    };
    for i in 0..3 {
        let s = sw.get(i).copied().unwrap_or(0.0);
        let e = ew.get(i).copied().unwrap_or(0.0);
        if !clip_linear_lower_bound(s, e, -BARYCENTRIC_TOLERANCE, &mut interval) {
            return None;
        }
    }

    let face_depth_start = sw[0] * a.depth + sw[1] * b.depth + sw[2] * c.depth;
    let face_depth_end = ew[0] * a.depth + ew[1] * b.depth + ew[2] * c.depth;
    if !clip_linear_lower_bound(
        face_depth_start - line_start.depth,
        face_depth_end - line_end.depth,
        DEPTH_TOLERANCE_M,
        &mut interval,
    ) {
        return None;
    }
    interval.start = interval.start.clamp(0.0, 1.0);
    interval.end = interval.end.clamp(0.0, 1.0);
    (interval.end - interval.start > PARAMETER_MERGE_TOLERANCE).then_some(interval)
}

/// Splits an edge into exact visible/hidden parameter intervals by clipping it
/// against projected tessellation triangles and their depth planes.
#[must_use]
pub fn split_line_by_tessellation(
    line: &Line3D,
    faces: &[FaceTessellation],
    model_to_view: &[f64; 9],
) -> Vec<LineVisibilitySpan> {
    let line_start = project(model_to_view, line.start);
    let line_end = project(model_to_view, line.end);
    let mut hidden_intervals = Vec::new();

    for face in faces {
        for &[i0, i1, i2] in &face.triangles {
            let (Some(&v0), Some(&v1), Some(&v2)) = (
                usize::try_from(i0).ok().and_then(|i| face.vertices.get(i)),
                usize::try_from(i1).ok().and_then(|i| face.vertices.get(i)),
                usize::try_from(i2).ok().and_then(|i| face.vertices.get(i)),
            ) else {
                continue;
            };
            let a = project(model_to_view, v0);
            let b = project(model_to_view, v1);
            let c = project(model_to_view, v2);
            if let Some(interval) = triangle_hidden_interval(line_start, line_end, a, b, c) {
                hidden_intervals.push(interval);
            }
        }
    }

    if hidden_intervals.is_empty() {
        return vec![LineVisibilitySpan::default()];
    }

    hidden_intervals.sort_by(|l, r| l.start.total_cmp(&r.start));
    let mut merged: Vec<ParameterInterval> = Vec::new();
    for interval in hidden_intervals {
        if let Some(last) = merged.last_mut()
            && interval.start <= last.end + PARAMETER_MERGE_TOLERANCE
        {
            last.end = last.end.max(interval.end);
        } else {
            merged.push(interval);
        }
    }

    let mut spans = Vec::new();
    let mut cursor = 0.0f64;
    for interval in merged {
        if interval.start > cursor + PARAMETER_MERGE_TOLERANCE {
            spans.push(LineVisibilitySpan {
                start_fraction: cursor,
                end_fraction: interval.start,
                hidden: false,
            });
        }
        spans.push(LineVisibilitySpan {
            start_fraction: cursor.max(interval.start),
            end_fraction: interval.end,
            hidden: true,
        });
        cursor = interval.end;
    }
    if cursor < 1.0 - PARAMETER_MERGE_TOLERANCE {
        spans.push(LineVisibilitySpan {
            start_fraction: cursor,
            end_fraction: 1.0,
            hidden: false,
        });
    }
    spans
}

/// Returns `true` when at least half of `line` is hidden behind `faces`.
#[must_use]
pub fn is_line_hidden_by_tessellation(
    line: &Line3D,
    faces: &[FaceTessellation],
    model_to_view: &[f64; 9],
) -> bool {
    let hidden_fraction: f64 = split_line_by_tessellation(line, faces, model_to_view)
        .into_iter()
        .filter(|span| span.hidden)
        .map(|span| span.end_fraction - span.start_fraction)
        .sum();
    hidden_fraction >= 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_partially_occluded_line() {
        let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let face = FaceTessellation {
            vertices: vec![
                Vec3 {
                    x: 0.25,
                    y: -1.0,
                    z: 1.0,
                },
                Vec3 {
                    x: 0.75,
                    y: -1.0,
                    z: 1.0,
                },
                Vec3 {
                    x: 0.5,
                    y: 1.0,
                    z: 1.0,
                },
            ],
            triangles: vec![[0, 1, 2]],
            ..FaceTessellation::default()
        };
        let line = Line3D {
            start: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
            end: Vec3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            },
            ..Line3D::default()
        };
        let spans = split_line_by_tessellation(&line, &[face], &identity);
        assert_eq!(spans.len(), 3);
        assert!(!spans[0].hidden);
        assert!(spans[1].hidden);
        assert!(!spans[2].hidden);
    }
}
