//! Face ownership selection and z-buffered shading rasterization for shaded drawing views.

use std::collections::BTreeMap;

use crate::drawing::binary_scan::usize_to_f64;
use crate::drawing::placement::{clip_line, clip_triangle_to_rect, column_dot};
use crate::drawing::{
    CachedDrawingView, DrawingAppearance, DrawingLightKind, DrawingSceneLight,
    DrawingViewPlacement, FaceTessellation, RasterImage2D, Rect2, Vec2, Vec3,
};

#[derive(Clone, Copy, Default)]
struct Bounds3 {
    min: Vec3,
    max: Vec3,
    valid: bool,
}

impl Bounds3 {
    fn extend(&mut self, p: Vec3) {
        if !self.valid {
            self.min = p;
            self.max = p;
            self.valid = true;
            return;
        }
        self.min.x = self.min.x.min(p.x);
        self.min.y = self.min.y.min(p.y);
        self.min.z = self.min.z.min(p.z);
        self.max.x = self.max.x.max(p.x);
        self.max.y = self.max.y.max(p.y);
        self.max.z = self.max.z.max(p.z);
    }

    fn mismatch(&self, other: &Self) -> f64 {
        if !self.valid || !other.valid {
            return f64::INFINITY;
        }
        (self.min.x - other.min.x).abs()
            + (self.min.y - other.min.y).abs()
            + (self.min.z - other.min.z).abs()
            + (self.max.x - other.max.x).abs()
            + (self.max.y - other.max.y).abs()
            + (self.max.z - other.max.z).abs()
    }

    fn max_extent(&self) -> f64 {
        (self.max.x - self.min.x)
            .max(self.max.y - self.min.y)
            .max(self.max.z - self.min.z)
    }

    fn contains(&self, p: Vec3, tol: f64) -> bool {
        p.x >= self.min.x - tol
            && p.x <= self.max.x + tol
            && p.y >= self.min.y - tol
            && p.y <= self.max.y + tol
            && p.z >= self.min.z - tol
            && p.z <= self.max.z + tol
    }
}

fn bounds_for_view(view: &CachedDrawingView) -> Bounds3 {
    let mut b = Bounds3::default();
    for line in &view.source_lines {
        b.extend(line.start);
        b.extend(line.end);
    }
    b
}

fn references_document(reference: &str, document: &str) -> bool {
    if reference.len() < document.len() {
        return false;
    }
    let Some(prefix) = reference.get(..document.len()) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case(document) {
        return false;
    }
    let suffix = reference.get(document.len()..).unwrap_or("");
    suffix.is_empty()
        || suffix
            .strip_prefix('-')
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn filter_by_best_group(selected: &mut Vec<FaceTessellation>, view: &CachedDrawingView) {
    let mut group_bounds: BTreeMap<u64, Bounds3> = BTreeMap::new();
    for face in selected.iter() {
        let entry = group_bounds.entry(face.source_group_offset).or_default();
        for &v in &face.vertices {
            entry.extend(v);
        }
    }
    if group_bounds.len() <= 1 {
        return;
    }
    let view_bounds = bounds_for_view(view);
    let mut best_group = 0u64;
    let mut best_mismatch = f64::INFINITY;
    for (group, bounds) in group_bounds {
        let m = bounds.mismatch(&view_bounds);
        if m < best_mismatch {
            best_mismatch = m;
            best_group = group;
        }
    }
    selected.retain(|f| f.source_group_offset == best_group);
}

fn verify_configuration_envelope(
    selected: &[FaceTessellation],
    view: &CachedDrawingView,
    all_views: &[CachedDrawingView],
) -> bool {
    let Some(first) = selected.first() else {
        return false;
    };
    let doc = first.referenced_document.as_str();
    let sibling_count = all_views
        .iter()
        .filter(|item| references_document(&item.referenced_document, doc))
        .count();
    if sibling_count <= 1 || selected.len() < 16 {
        return true;
    }

    let mut face_bounds = Bounds3::default();
    for face in selected {
        for &v in &face.vertices {
            face_bounds.extend(v);
        }
    }
    let mut best_mismatch = f64::INFINITY;
    for item in all_views {
        if references_document(&item.referenced_document, doc) {
            best_mismatch = best_mismatch.min(bounds_for_view(item).mismatch(&face_bounds));
        }
    }
    let tol = (face_bounds.max_extent() * 0.005).max(1e-6);
    if bounds_for_view(view).mismatch(&face_bounds) <= best_mismatch + tol {
        return true;
    }

    let mut contained = 0usize;
    let mut contained_bounds = Bounds3::default();
    for line in &view.source_lines {
        if face_bounds.contains(line.start, tol) && face_bounds.contains(line.end, tol) {
            contained = contained.saturating_add(1);
            contained_bounds.extend(line.start);
            contained_bounds.extend(line.end);
        }
    }
    usize_to_f64(contained) >= usize_to_f64(view.source_lines.len()) * 0.98
        && contained_bounds.mismatch(&face_bounds) <= tol * 3.5
}

/// Selects the face tessellations owned by `view`.
pub(crate) fn faces_for_view(
    faces: &[FaceTessellation],
    view: &CachedDrawingView,
    all_views: &[CachedDrawingView],
) -> Vec<FaceTessellation> {
    if faces.iter().any(|f| !f.referenced_document.is_empty()) {
        let mut selected: Vec<FaceTessellation> = faces
            .iter()
            .filter(|f| references_document(&view.referenced_document, &f.referenced_document))
            .cloned()
            .collect();
        if selected.is_empty() {
            return selected;
        }
        filter_by_best_group(&mut selected, view);
        if !verify_configuration_envelope(&selected, view, all_views) {
            return Vec::new();
        }
        return selected;
    }

    let view_bounds = bounds_for_view(view);
    if !view_bounds.valid {
        return Vec::new();
    }
    let tol = (view_bounds.max_extent() * 1e-6).max(1e-9);
    let overlaps =
        |fmin: f64, fmax: f64, vmin: f64, vmax: f64| fmax + tol >= vmin && fmin - tol <= vmax;
    faces
        .iter()
        .filter(|face| {
            let mut fb = Bounds3::default();
            for &v in &face.vertices {
                fb.extend(v);
            }
            fb.valid
                && overlaps(fb.min.x, fb.max.x, view_bounds.min.x, view_bounds.max.x)
                && overlaps(fb.min.y, fb.max.y, view_bounds.min.y, view_bounds.max.y)
                && overlaps(fb.min.z, fb.max.z, view_bounds.min.z, view_bounds.max.z)
        })
        .cloned()
        .collect()
}

struct ShadedTriangle {
    points: [Vec2; 3],
    depths: [f64; 3],
    rgb: u32,
    opacity: f64,
}

#[expect(
    clippy::as_conversions,
    reason = "bounded f64 channel/pixel conversion after explicit clamp to valid integer range"
)]
fn clamped_f64_to_u32(val: f64, min: f64, max: f64) -> u32 {
    if !val.is_finite() {
        return 0;
    }
    val.clamp(min, max) as u32
}

#[expect(
    clippy::as_conversions,
    reason = "bounded f64 raster coordinate conversion after explicit clamp"
)]
fn clamped_f64_to_i32(val: f64, min: f64, max: f64) -> i32 {
    if !val.is_finite() {
        return 0;
    }
    val.clamp(min, max) as i32
}

fn compute_scene_illumination(vn: Vec3, scene_lights: &[DrawingSceneLight]) -> Option<[f64; 3]> {
    let mut illumination = [0.0f64; 3];
    let mut used = false;
    for light in scene_lights {
        if !light.enabled {
            continue;
        }
        used = true;
        let factor = match light.kind {
            DrawingLightKind::Ambient => light.ambient,
            DrawingLightKind::Directional => {
                let dlen = (light.direction.x * light.direction.x
                    + light.direction.y * light.direction.y
                    + light.direction.z * light.direction.z)
                    .sqrt();
                if dlen <= 0.0 {
                    continue;
                }
                let lambert = ((vn.x * light.direction.x
                    + vn.y * light.direction.y
                    + vn.z * light.direction.z)
                    / dlen)
                    .max(0.0);
                light.ambient + light.diffuse * lambert
            }
        };
        for (ch, slot) in illumination.iter_mut().enumerate() {
            let shift = u32::try_from(2usize.saturating_sub(ch))
                .unwrap_or(0)
                .saturating_mul(8);
            *slot += factor * (f64::from((light.rgb >> shift) & 0xFF) / 255.0);
        }
    }
    used.then_some(illumination)
}

fn shade_triangle_color(
    normal: Vec3,
    placement: &DrawingViewPlacement,
    appearances: &[DrawingAppearance],
    scene_lights: &[DrawingSceneLight],
) -> Option<u32> {
    let normal_len = (normal.x * normal.x + normal.y * normal.y + normal.z * normal.z).sqrt();
    let base_rgb = if appearances.len() == 1 {
        appearances.first().map_or(0xD9D9D9, |a| a.rgb)
    } else {
        0xD9D9D9
    };

    let mut scene_illum = None;
    if normal_len > 0.0 {
        let vn = Vec3 {
            x: column_dot(&placement.model_to_view, 0, normal) / normal_len,
            y: column_dot(&placement.model_to_view, 1, normal) / normal_len,
            z: column_dot(&placement.model_to_view, 2, normal) / normal_len,
        };
        if vn.z < 0.0 {
            return None;
        }
        if appearances.len() == 1 && appearances.first().is_some_and(|a| a.has_material_response) {
            scene_illum = compute_scene_illumination(vn, scene_lights);
        }
    }

    let illumination = scene_illum.unwrap_or_else(|| {
        let facing = if normal_len > 0.0 {
            column_dot(&placement.model_to_view, 2, normal).abs() / normal_len
        } else {
            0.0
        };
        [0.88 + 0.28 * facing; 3]
    });

    let r = clamped_f64_to_u32(
        (f64::from((base_rgb >> 16) & 0xFF) * illumination[0].clamp(0.0, 1.35)).round(),
        0.0,
        255.0,
    );
    let g = clamped_f64_to_u32(
        (f64::from((base_rgb >> 8) & 0xFF) * illumination[1].clamp(0.0, 1.35)).round(),
        0.0,
        255.0,
    );
    let b = clamped_f64_to_u32(
        (f64::from(base_rgb & 0xFF) * illumination[2].clamp(0.0, 1.35)).round(),
        0.0,
        255.0,
    );
    Some((r << 16) | (g << 8) | b)
}

struct RasterBuffer {
    pw: u32,
    ph: u32,
    depth: Vec<f64>,
    rgba: Vec<u8>,
    wrote_pixel: bool,
}

fn write_triangle_pixel(
    px: &[Vec2; 3],
    tri: &ShadedTriangle,
    denom: f64,
    x: i32,
    y: i32,
    color: [u8; 4],
    buf: &mut RasterBuffer,
) {
    let (Ok(xu), Ok(yu), Ok(pw_u)) = (
        usize::try_from(x),
        usize::try_from(y),
        usize::try_from(buf.pw),
    ) else {
        return;
    };
    let (sx, sy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
    let w0 = ((px[1].y - px[2].y) * (sx - px[2].x) + (px[2].x - px[1].x) * (sy - px[2].y)) / denom;
    let w1 = ((px[2].y - px[0].y) * (sx - px[2].x) + (px[0].x - px[2].x) * (sy - px[2].y)) / denom;
    let w2 = 1.0 - w0 - w1;
    if w0 < -1e-9 || w1 < -1e-9 || w2 < -1e-9 {
        return;
    }
    let depth = w0 * tri.depths[0] + w1 * tri.depths[1] + w2 * tri.depths[2];
    let pixel = yu.saturating_mul(pw_u).saturating_add(xu);
    if let Some(dslot) = buf.depth.get_mut(pixel)
        && depth > *dslot
    {
        *dslot = depth;
        let off = pixel.saturating_mul(4);
        if let Some(dst) = buf.rgba.get_mut(off..off.saturating_add(4)) {
            dst.copy_from_slice(&color);
            buf.wrote_pixel = true;
        }
    }
}

fn rasterize_one_triangle(
    tri: &ShadedTriangle,
    shaded_bounds: Rect2,
    raster_w_m: f64,
    raster_h_m: f64,
    buf: &mut RasterBuffer,
) {
    let (pw_f, ph_f) = (f64::from(buf.pw), f64::from(buf.ph));
    let (Ok(pw_i), Ok(ph_i)) = (i32::try_from(buf.pw), i32::try_from(buf.ph)) else {
        return;
    };
    let to_px = |p: Vec2| Vec2 {
        x: (p.x - shaded_bounds.min.x) / raster_w_m * pw_f,
        y: (shaded_bounds.max.y - p.y) / raster_h_m * ph_f,
    };
    let px = [
        to_px(tri.points[0]),
        to_px(tri.points[1]),
        to_px(tri.points[2]),
    ];
    let denom =
        (px[1].y - px[2].y) * (px[0].x - px[2].x) + (px[2].x - px[1].x) * (px[0].y - px[2].y);
    if denom.abs() < 1e-12 {
        return;
    }
    let min_x = clamped_f64_to_i32(px[0].x.min(px[1].x).min(px[2].x).floor(), 0.0, pw_f);
    let max_x = clamped_f64_to_i32(px[0].x.max(px[1].x).max(px[2].x).ceil(), 0.0, pw_f)
        .min(pw_i.saturating_sub(1));
    let min_y = clamped_f64_to_i32(px[0].y.min(px[1].y).min(px[2].y).floor(), 0.0, ph_f);
    let max_y = clamped_f64_to_i32(px[0].y.max(px[1].y).max(px[2].y).ceil(), 0.0, ph_f)
        .min(ph_i.saturating_sub(1));
    let color = [
        u8::try_from((tri.rgb >> 16) & 0xFF).unwrap_or(0),
        u8::try_from((tri.rgb >> 8) & 0xFF).unwrap_or(0),
        u8::try_from(tri.rgb & 0xFF).unwrap_or(0),
        u8::try_from(clamped_f64_to_u32(
            (tri.opacity * 255.0).round(),
            0.0,
            255.0,
        ))
        .unwrap_or(255),
    ];
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            write_triangle_pixel(&px, tri, denom, x, y, color, buf);
        }
    }
}

fn rasterize_triangles(
    triangles: &[ShadedTriangle],
    shaded_bounds: Rect2,
    view_name: &str,
) -> Option<RasterImage2D> {
    let raster_w_m = shaded_bounds.max.x - shaded_bounds.min.x;
    let raster_h_m = shaded_bounds.max.y - shaded_bounds.min.y;
    if triangles.is_empty() || raster_w_m <= 0.0 || raster_h_m <= 0.0 {
        return None;
    }
    let pw = clamped_f64_to_u32((raster_w_m * 4000.0).ceil(), 1.0, 2048.0);
    let ph = clamped_f64_to_u32((raster_h_m * 4000.0).ceil(), 1.0, 2048.0);
    let pixel_count = usize::try_from(pw)
        .ok()?
        .checked_mul(usize::try_from(ph).ok()?)?;
    let mut buf = RasterBuffer {
        pw,
        ph,
        depth: vec![f64::NEG_INFINITY; pixel_count],
        rgba: vec![0u8; pixel_count.checked_mul(4)?],
        wrote_pixel: false,
    };
    for tri in triangles {
        rasterize_one_triangle(tri, shaded_bounds, raster_w_m, raster_h_m, &mut buf);
    }
    buf.wrote_pixel.then(|| RasterImage2D {
        bottom_left: shaded_bounds.min,
        width: raster_w_m,
        height: raster_h_m,
        pixel_width: pw,
        pixel_height: ph,
        rgba: buf.rgba,
        source_table: format!("Contents/VBLists/uoTempFaceTessData_c/z-buffer/{view_name}"),
    })
}

fn refine_shaded_bounds(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    face_bounds: Rect2,
) -> Rect2 {
    let project = |p: Vec3| Vec2 {
        x: placement.scale * column_dot(&placement.model_to_view, 0, p) + placement.translation.x,
        y: placement.scale * column_dot(&placement.model_to_view, 1, p) + placement.translation.y,
    };
    let mut edge_bounds: Option<Rect2> = None;
    for src in &bucket.source_lines {
        let mut s = project(src.start);
        let mut e = project(src.end);
        if !clip_line(face_bounds, &mut s, &mut e) {
            continue;
        }
        edge_bounds = Some(match edge_bounds {
            None => Rect2 {
                min: Vec2 {
                    x: s.x.min(e.x),
                    y: s.y.min(e.y),
                },
                max: Vec2 {
                    x: s.x.max(e.x),
                    y: s.y.max(e.y),
                },
            },
            Some(mut eb) => {
                eb.min.x = eb.min.x.min(s.x).min(e.x);
                eb.min.y = eb.min.y.min(s.y).min(e.y);
                eb.max.x = eb.max.x.max(s.x).max(e.x);
                eb.max.y = eb.max.y.max(s.y).max(e.y);
                eb
            }
        });
    }
    let Some(eb) = edge_bounds else {
        return placement.clip_bounds;
    };
    const PAD: f64 = 5e-4;
    Rect2 {
        min: Vec2 {
            x: placement.clip_bounds.min.x.max(eb.min.x - PAD),
            y: placement.clip_bounds.min.y.max(eb.min.y - PAD),
        },
        max: Vec2 {
            x: placement.clip_bounds.max.x.min(eb.max.x + PAD),
            y: placement.clip_bounds.max.y.min(eb.max.y + PAD),
        },
    }
}

fn extend_rect(bounds: &mut Option<Rect2>, pt: Vec2) {
    *bounds = Some(match *bounds {
        None => Rect2 { min: pt, max: pt },
        Some(mut fb) => {
            fb.min.x = fb.min.x.min(pt.x);
            fb.min.y = fb.min.y.min(pt.y);
            fb.max.x = fb.max.x.max(pt.x);
            fb.max.y = fb.max.y.max(pt.y);
            fb
        }
    });
}

fn project_face_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    placement: &DrawingViewPlacement,
    appearances: &[DrawingAppearance],
    scene_lights: &[DrawingSceneLight],
    face_bounds: &mut Option<Rect2>,
) -> Option<ShadedTriangle> {
    let project = |p: Vec3| Vec2 {
        x: placement.scale * column_dot(&placement.model_to_view, 0, p) + placement.translation.x,
        y: placement.scale * column_dot(&placement.model_to_view, 1, p) + placement.translation.y,
    };
    let pts = [project(a), project(b), project(c)];
    let area = (pts[1].x - pts[0].x) * (pts[2].y - pts[0].y)
        - (pts[1].y - pts[0].y) * (pts[2].x - pts[0].x);
    if area.abs() < 1e-14 {
        return None;
    }
    let clipped = clip_triangle_to_rect(pts, placement.clip_bounds);
    if clipped.is_empty() {
        return None;
    }
    for tri in &clipped {
        for &pt in tri {
            extend_rect(face_bounds, pt);
        }
    }
    let ab = Vec3 {
        x: b.x - a.x,
        y: b.y - a.y,
        z: b.z - a.z,
    };
    let ac = Vec3 {
        x: c.x - a.x,
        y: c.y - a.y,
        z: c.z - a.z,
    };
    let normal = Vec3 {
        x: ab.y * ac.z - ab.z * ac.y,
        y: ab.z * ac.x - ab.x * ac.z,
        z: ab.x * ac.y - ab.y * ac.x,
    };
    let rgb = shade_triangle_color(normal, placement, appearances, scene_lights)?;
    let opacity = if appearances.len() == 1 {
        appearances.first().map_or(1.0, |ap| ap.opacity)
    } else {
        1.0
    };
    Some(ShadedTriangle {
        points: pts,
        depths: [
            column_dot(&placement.model_to_view, 2, a),
            column_dot(&placement.model_to_view, 2, b),
            column_dot(&placement.model_to_view, 2, c),
        ],
        rgb,
        opacity,
    })
}

/// Builds a z-buffered shaded fill [`RasterImage2D`] for a shaded drawing view.
pub(crate) fn rasterize_shaded_view(
    bucket: &CachedDrawingView,
    placement: &DrawingViewPlacement,
    view_faces: &[FaceTessellation],
    appearances: &[DrawingAppearance],
    scene_lights: &[DrawingSceneLight],
) -> Option<RasterImage2D> {
    let mut projected_faces = Vec::new();
    let mut face_bounds: Option<Rect2> = None;

    for face in view_faces {
        for &[i0, i1, i2] in &face.triangles {
            let (Some(&a), Some(&b), Some(&c)) = (
                usize::try_from(i0).ok().and_then(|i| face.vertices.get(i)),
                usize::try_from(i1).ok().and_then(|i| face.vertices.get(i)),
                usize::try_from(i2).ok().and_then(|i| face.vertices.get(i)),
            ) else {
                continue;
            };
            if let Some(tri) = project_face_triangle(
                a,
                b,
                c,
                placement,
                appearances,
                scene_lights,
                &mut face_bounds,
            ) {
                projected_faces.push(tri);
            }
        }
    }

    let shaded_bounds = face_bounds.map_or(placement.clip_bounds, |fb| {
        refine_shaded_bounds(bucket, placement, fb)
    });
    rasterize_triangles(&projected_faces, shaded_bounds, &placement.name)
}
