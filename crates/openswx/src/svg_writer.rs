//! SVG renderer for [`DrawingSheetGeometry`].

use std::fmt::{self, Write as _};
use std::io::Write as _;

use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};

use crate::drawing::binary_scan::usize_to_f64;
use crate::drawing::{
    Arc2D, BomBalloon, Dimension, DimensionOrientation, DrawingEntity, DrawingSheetGeometry,
    FilledTriangle2D, Line2D, LinePattern, LineStyle, RasterImage2D, TextAnchor, TextAnnotation,
    Vec2,
};
use crate::error::{Error, Result};

const METRES_TO_MM: f64 = 1000.0;
const RADIANS_TO_DEGREES: f64 = 57.295_779_513_082_32;

/// Configuration options for [`write_sheet_svg`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvgOptions {
    /// Margin in millimetres added around content when the sheet has no fixed size.
    pub margin_mm: f64,
    /// Fallback stroke width in millimetres when a line weight is not configured.
    pub default_stroke_width_mm: f64,
}

impl Default for SvgOptions {
    fn default() -> Self {
        Self {
            margin_mm: 2.0,
            default_stroke_width_mm: 0.18,
        }
    }
}

fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn color_hex(rgb: u32) -> String {
    format!("#{:06x}", rgb & 0xFF_FFFF)
}

const fn dash_array(pattern: LinePattern) -> &'static str {
    match pattern {
        LinePattern::Hidden => "1.27 0.635",
        LinePattern::Center => "15.24 1.27 1.27 1.27",
        LinePattern::Chain | LinePattern::ChainThick => "6.35 1.27 1.27 1.27",
        LinePattern::Phantom => "6.35 1.27 1.27 1.27 1.27 1.27",
        LinePattern::Stitch => "0.7 1.2",
        LinePattern::Solid => "",
    }
}

const fn dash_line_cap(pattern: LinePattern) -> &'static str {
    match pattern {
        LinePattern::Hidden
        | LinePattern::Center
        | LinePattern::Chain
        | LinePattern::ChainThick => "butt",
        LinePattern::Phantom => "round",
        LinePattern::Stitch | LinePattern::Solid => "",
    }
}

fn centered_dash_offset(pattern: LinePattern, length_mm: f64) -> Option<f64> {
    if !matches!(pattern, LinePattern::Chain | LinePattern::ChainThick) {
        return None;
    }
    const DASH_MM: f64 = 6.35;
    const PERIOD_MM: f64 = 10.16;
    const SYM_PERIOD_MM: f64 = PERIOD_MM / 2.0;
    let remainder = length_mm % PERIOD_MM;
    let mut offset = ((DASH_MM - remainder) / 2.0) % SYM_PERIOD_MM;
    if offset < 0.0 {
        offset += SYM_PERIOD_MM;
    }
    Some(offset)
}

fn stroke_width_mm(style: LineStyle, sheet: &DrawingSheetGeometry, options: SvgOptions) -> f64 {
    if let Ok(idx) = usize::try_from(style.source_line_weight)
        && let Some(&width_m) = sheet.line_weights_m.get(idx)
        && width_m.is_finite()
        && width_m > 0.0
    {
        return (width_m * METRES_TO_MM * 1000.0).round() / 1000.0;
    }
    options.default_stroke_width_mm
}

fn append_png_chunk(png: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
    let len = u32::try_from(payload.len()).unwrap_or(0);
    png.extend_from_slice(&len.to_be_bytes());
    let crc_start = png.len();
    png.extend_from_slice(chunk_type);
    png.extend_from_slice(payload);
    let mut crc = Crc::new();
    crc.update(png.get(crc_start..).unwrap_or(&[]));
    png.extend_from_slice(&crc.sum().to_be_bytes());
}

fn encode_png(image: &RasterImage2D) -> Option<Vec<u8>> {
    if image.pixel_width == 0 || image.pixel_height == 0 {
        return None;
    }
    let pw = usize::try_from(image.pixel_width).ok()?;
    let ph = usize::try_from(image.pixel_height).ok()?;
    let row_bytes = pw.checked_mul(4)?;
    if image.rgba.len() != row_bytes.checked_mul(ph)? {
        return None;
    }
    let mut filtered = Vec::with_capacity(row_bytes.checked_add(1)?.checked_mul(ph)?);
    for row in 0..ph {
        filtered.push(0);
        let start = row.checked_mul(row_bytes)?;
        let end = start.checked_add(row_bytes)?;
        filtered.extend_from_slice(image.rgba.get(start..end)?);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&filtered).ok()?;
    let compressed = enc.finish().ok()?;

    let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&image.pixel_width.to_be_bytes());
    header.extend_from_slice(&image.pixel_height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    append_png_chunk(&mut png, b"IHDR", &header);
    append_png_chunk(&mut png, b"IDAT", &compressed);
    append_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let cap = data.len().saturating_add(2).div_ceil(3).saturating_mul(4);
    let mut out = String::with_capacity(cap);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let val = (b0 << 16) | (b1 << 8) | b2;
        let idx = |shift: u32| usize::try_from((val >> shift) & 0x3F).unwrap_or(0);
        out.push(char::from(ALPHABET.get(idx(18)).copied().unwrap_or(b'A')));
        out.push(char::from(ALPHABET.get(idx(12)).copied().unwrap_or(b'A')));
        if chunk.len() > 1 {
            out.push(char::from(ALPHABET.get(idx(6)).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(ALPHABET.get(idx(0)).copied().unwrap_or(b'A')));
        } else {
            out.push('=');
        }
    }
    out
}

struct Bounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Bounds {
    const fn empty() -> Self {
        Self {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
        }
    }

    fn add(&mut self, p: Vec2) {
        self.min_x = self.min_x.min(p.x);
        self.min_y = self.min_y.min(p.y);
        self.max_x = self.max_x.max(p.x);
        self.max_y = self.max_y.max(p.y);
    }

    fn is_valid(&self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
    }
}

fn add_text_bounds(bounds: &mut Bounds, t: &TextAnnotation) {
    let h = if t.height > 0.0 { t.height } else { 0.003 };
    let w = if t.width > 0.0 {
        t.width
    } else {
        h * 0.6 * usize_to_f64(t.text.len())
    };
    let ao = match t.anchor {
        TextAnchor::Middle => -w / 2.0,
        TextAnchor::End => -w,
        TextAnchor::Start => 0.0,
    };
    let cos = t.rotation_radians.cos();
    let sin = t.rotation_radians.sin();
    for local in [
        Vec2 {
            x: ao,
            y: -h * 0.25,
        },
        Vec2 {
            x: ao + w,
            y: -h * 0.25,
        },
        Vec2 { x: ao, y: h },
        Vec2 { x: ao + w, y: h },
    ] {
        bounds.add(Vec2 {
            x: t.origin.x + local.x * cos - local.y * sin,
            y: t.origin.y + local.x * sin + local.y * cos,
        });
    }
}

fn add_dimension_bounds(bounds: &mut Bounds, d: &Dimension) {
    bounds.add(d.text_origin);
    let half = d.paper_length_m * 0.5;
    match d.orientation {
        DimensionOrientation::Horizontal => {
            bounds.add(Vec2 {
                x: d.text_origin.x - half,
                y: d.text_origin.y,
            });
            bounds.add(Vec2 {
                x: d.text_origin.x + half,
                y: d.text_origin.y,
            });
        }
        DimensionOrientation::Vertical => {
            bounds.add(Vec2 {
                x: d.text_origin.x,
                y: d.text_origin.y - half,
            });
            bounds.add(Vec2 {
                x: d.text_origin.x,
                y: d.text_origin.y + half,
            });
        }
    }
}

fn compute_sheet_bounds(sheet: &DrawingSheetGeometry) -> Bounds {
    let mut bounds = Bounds::empty();
    for entity in &sheet.entities {
        match entity {
            DrawingEntity::Line(l) => {
                bounds.add(l.start);
                bounds.add(l.end);
            }
            DrawingEntity::Arc(a) => {
                let r = (a.start.x - a.center.x).hypot(a.start.y - a.center.y);
                bounds.add(Vec2 {
                    x: a.center.x - r,
                    y: a.center.y - r,
                });
                bounds.add(Vec2 {
                    x: a.center.x + r,
                    y: a.center.y + r,
                });
            }
            DrawingEntity::FilledTriangle(t) => {
                for &pt in &t.points {
                    bounds.add(pt);
                }
            }
            DrawingEntity::RasterImage(img) => {
                bounds.add(img.bottom_left);
                bounds.add(Vec2 {
                    x: img.bottom_left.x + img.width,
                    y: img.bottom_left.y + img.height,
                });
            }
            DrawingEntity::Text(t) => add_text_bounds(&mut bounds, t),
            DrawingEntity::BomBalloon(b) => {
                bounds.add(b.leader_anchor);
                bounds.add(b.text_origin);
            }
            DrawingEntity::Dimension(d) => add_dimension_bounds(&mut bounds, d),
        }
    }
    bounds
}

struct PatternTracker<'a> {
    previous: Option<&'a Line2D>,
    distance_mm: f64,
}

fn write_cutting_plane_ends(
    svg: &mut String,
    item: &Line2D,
    dir: Vec2,
    length: f64,
    stroke_w: f64,
) -> fmt::Result {
    let end_len = 0.010f64.min(length / 2.0);
    let (ux, uy) = (dir.x / length, dir.y / length);
    let start_inner = Vec2 {
        x: item.start.x + ux * end_len,
        y: item.start.y + uy * end_len,
    };
    let end_inner = Vec2 {
        x: item.end.x - ux * end_len,
        y: item.end.y - uy * end_len,
    };
    let thick_w = 3.0 * stroke_w;
    let color = color_hex(item.style.rgb);
    let src = escape_xml(&item.source_table);
    writeln!(
        svg,
        "    <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"{thick_w}\" stroke-linecap=\"butt\" data-source-table=\"{src}\" data-role=\"cutting-plane-end\"/>",
        item.start.x * METRES_TO_MM,
        -item.start.y * METRES_TO_MM,
        start_inner.x * METRES_TO_MM,
        -start_inner.y * METRES_TO_MM,
    )?;
    writeln!(
        svg,
        "    <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"{thick_w}\" stroke-linecap=\"butt\" data-source-table=\"{src}\" data-role=\"cutting-plane-end\"/>",
        item.end.x * METRES_TO_MM,
        -item.end.y * METRES_TO_MM,
        end_inner.x * METRES_TO_MM,
        -end_inner.y * METRES_TO_MM,
    )
}

fn continues_pattern(prev: &Line2D, item: &Line2D, dir: Vec2, len: f64) -> bool {
    let (pdx, pdy) = (prev.end.x - prev.start.x, prev.end.y - prev.start.y);
    len > 0.0
        && prev.style.pattern == item.style.pattern
        && prev.style.rgb == item.style.rgb
        && prev.source_table == item.source_table
        && (prev.end.x - item.start.x).hypot(prev.end.y - item.start.y) < 1e-8
        && (pdx * dir.y - pdy * dir.x).abs() / len < 1e-8
        && pdx * dir.x + pdy * dir.y > 0.0
}

fn write_line<'a>(
    svg: &mut String,
    item: &'a Line2D,
    sheet: &DrawingSheetGeometry,
    options: SvgOptions,
    tracker: &mut PatternTracker<'a>,
) -> fmt::Result {
    let stroke_w = stroke_width_mm(item.style, sheet, options);
    write!(
        svg,
        "    <line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{stroke_w}\"",
        item.start.x * METRES_TO_MM,
        -item.start.y * METRES_TO_MM,
        item.end.x * METRES_TO_MM,
        -item.end.y * METRES_TO_MM,
        color_hex(item.style.rgb),
    )?;
    let dash = dash_array(item.style.pattern);
    if !dash.is_empty() {
        write!(svg, " stroke-dasharray=\"{dash}\"")?;
        let cap = dash_line_cap(item.style.pattern);
        if !cap.is_empty() {
            write!(svg, " stroke-linecap=\"{cap}\"")?;
        }
    }
    if item.style.pattern != LinePattern::Solid {
        let dir = Vec2 {
            x: item.end.x - item.start.x,
            y: item.end.y - item.start.y,
        };
        let len = dir.x.hypot(dir.y);
        if let Some(offset) = centered_dash_offset(item.style.pattern, len * METRES_TO_MM) {
            writeln!(
                svg,
                " stroke-dashoffset=\"{offset}\" data-source-table=\"{}\"/>",
                escape_xml(&item.source_table)
            )?;
            tracker.previous = None;
            tracker.distance_mm = 0.0;
            if item.style.pattern == LinePattern::ChainThick && len > 0.0 {
                write_cutting_plane_ends(svg, item, dir, len, stroke_w)?;
            }
            return Ok(());
        }
        if !tracker
            .previous
            .is_some_and(|p| continues_pattern(p, item, dir, len))
        {
            tracker.distance_mm = 0.0;
        }
        if tracker.distance_mm > 0.0 {
            write!(svg, " stroke-dashoffset=\"{}\"", tracker.distance_mm)?;
        }
        tracker.distance_mm += len * METRES_TO_MM;
        tracker.previous = Some(item);
    } else {
        tracker.previous = None;
    }
    writeln!(
        svg,
        " data-source-table=\"{}\"/>",
        escape_xml(&item.source_table)
    )
}

fn write_arc(
    svg: &mut String,
    item: &Arc2D,
    sheet: &DrawingSheetGeometry,
    options: SvgOptions,
) -> fmt::Result {
    let radius = (item.start.x - item.center.x).hypot(item.start.y - item.center.y);
    let full_circle =
        radius > 0.0 && (item.end.x - item.start.x).hypot(item.end.y - item.start.y) <= 1e-9;
    if full_circle {
        write!(
            svg,
            "    <circle cx=\"{}\" cy=\"{}\" r=\"{}\"",
            item.center.x * METRES_TO_MM,
            -item.center.y * METRES_TO_MM,
            radius * METRES_TO_MM,
        )?;
    } else {
        let mut delta = (item.end.y - item.center.y).atan2(item.end.x - item.center.x)
            - (item.start.y - item.center.y).atan2(item.start.x - item.center.x);
        if item.normal_z > 0.0 {
            while delta < 0.0 {
                delta += std::f64::consts::TAU;
            }
        } else {
            while delta > 0.0 {
                delta -= std::f64::consts::TAU;
            }
        }
        let large_arc = i32::from(delta.abs() > std::f64::consts::PI);
        let sweep = i32::from(item.normal_z <= 0.0);
        let r_mm = radius * METRES_TO_MM;
        write!(
            svg,
            "    <path d=\"M {} {} A {r_mm} {r_mm} 0 {large_arc} {sweep} {} {}\"",
            item.start.x * METRES_TO_MM,
            -item.start.y * METRES_TO_MM,
            item.end.x * METRES_TO_MM,
            -item.end.y * METRES_TO_MM,
        )?;
    }
    write!(
        svg,
        " fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"",
        color_hex(item.style.rgb),
        stroke_width_mm(item.style, sheet, options),
    )?;
    let dash = dash_array(item.style.pattern);
    if !dash.is_empty() {
        write!(svg, " stroke-dasharray=\"{dash}\"")?;
        let cap = dash_line_cap(item.style.pattern);
        if !cap.is_empty() {
            write!(svg, " stroke-linecap=\"{cap}\"")?;
        }
    }
    writeln!(
        svg,
        " data-source-table=\"{}\"/>",
        escape_xml(&item.source_table)
    )
}

fn write_filled_triangle(svg: &mut String, item: &FilledTriangle2D) -> fmt::Result {
    svg.push_str("    <polygon points=\"");
    for pt in &item.points {
        write!(svg, "{},{} ", pt.x * METRES_TO_MM, -pt.y * METRES_TO_MM)?;
    }
    write!(svg, "\" fill=\"{}\" stroke=\"none\"", color_hex(item.rgb))?;
    if item.opacity < 1.0 {
        write!(svg, " fill-opacity=\"{}\"", item.opacity)?;
    }
    writeln!(
        svg,
        " data-source-table=\"{}\"/>",
        escape_xml(&item.source_table)
    )
}

fn write_raster_image(svg: &mut String, item: &RasterImage2D) -> fmt::Result {
    if let Some(png) = encode_png(item) {
        writeln!(
            svg,
            "    <image x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" preserveAspectRatio=\"none\" href=\"data:image/png;base64,{}\" data-source-table=\"{}\"/>",
            item.bottom_left.x * METRES_TO_MM,
            -(item.bottom_left.y + item.height) * METRES_TO_MM,
            item.width * METRES_TO_MM,
            item.height * METRES_TO_MM,
            base64_encode(&png),
            escape_xml(&item.source_table),
        )?;
    }
    Ok(())
}

fn write_text(svg: &mut String, item: &TextAnnotation) -> fmt::Result {
    let cap_scale = if item.height_is_cap_height {
        4.0 / 3.0
    } else {
        1.0
    };
    let font_size = (if item.height > 0.0 {
        item.height
    } else {
        0.003
    }) * METRES_TO_MM
        * cap_scale;
    let (x, y) = (item.origin.x * METRES_TO_MM, -item.origin.y * METRES_TO_MM);
    write!(
        svg,
        "    <text x=\"{x}\" y=\"{y}\" fill=\"#000000\" stroke=\"none\" font-size=\"{font_size}\""
    )?;
    if !item.font_family.is_empty() {
        write!(svg, " font-family=\"{}", escape_xml(&item.font_family))?;
        if !item.font_family.contains("sans-serif") {
            svg.push_str(", sans-serif");
        }
        svg.push('"');
    }
    if item.rendered_width > 0.0 {
        write!(
            svg,
            " textLength=\"{}\" lengthAdjust=\"spacing\"",
            item.rendered_width * METRES_TO_MM
        )?;
    }
    if item.bold {
        svg.push_str(" font-weight=\"bold\"");
    }
    match item.anchor {
        TextAnchor::Middle => svg.push_str(" text-anchor=\"middle\""),
        TextAnchor::End => svg.push_str(" text-anchor=\"end\""),
        TextAnchor::Start => {}
    }
    if item.rotation_radians != 0.0 {
        write!(
            svg,
            " transform=\"rotate({} {x} {y})\"",
            -item.rotation_radians * RADIANS_TO_DEGREES
        )?;
    }
    writeln!(
        svg,
        " data-source-table=\"{}\">{}</text>",
        escape_xml(&item.source_table),
        escape_xml(&item.text)
    )
}

fn write_bom_balloon(svg: &mut String, item: &BomBalloon, options: SvgOptions) -> fmt::Result {
    const TECH_FONT: &str = "SWTxt, 'Century Gothic', 'DejaVu Sans', Arial, sans-serif";
    let font_size = (if item.text_height_m > 0.0 {
        item.text_height_m
    } else {
        0.0035
    }) * METRES_TO_MM;
    let (ax, ay) = (
        item.leader_anchor.x * METRES_TO_MM,
        -item.leader_anchor.y * METRES_TO_MM,
    );
    let (tx, ty) = (
        item.text_origin.x * METRES_TO_MM,
        -item.text_origin.y * METRES_TO_MM,
    );
    let (dx_pt, dy_pt) = if item.has_cached_leader {
        (
            item.cached_leader_point.x * METRES_TO_MM,
            -item.cached_leader_point.y * METRES_TO_MM,
        )
    } else {
        (tx, ty)
    };
    let len = (dx_pt - ax).hypot(dy_pt - ay);
    let (ux, uy) = if len > 0.0 {
        ((dx_pt - ax) / len, (dy_pt - ay) / len)
    } else {
        (1.0, 0.0)
    };
    let (bx, by) = (ax + ux * 2.4, ay + uy * 2.4);
    writeln!(
        svg,
        "    <g stroke=\"#000000\" stroke-width=\"{}\" data-source-table=\"{}\">",
        options.default_stroke_width_mm,
        escape_xml(&item.source_table)
    )?;
    if !item.has_cached_leader {
        writeln!(
            svg,
            "      <line x1=\"{ax}\" y1=\"{ay}\" x2=\"{}\" y2=\"{}\"/>",
            tx - ux * 2.2,
            ty - uy * 2.2
        )?;
    }
    writeln!(
        svg,
        "      <path d=\"M {ax} {ay} L {} {} L {} {} Z\" fill=\"#000000\"/>",
        bx - uy * 0.8,
        by + ux * 0.8,
        bx + uy * 0.8,
        by - ux * 0.8
    )?;
    writeln!(
        svg,
        "      <text x=\"{tx}\" y=\"{ty}\" fill=\"#000000\" stroke=\"none\" font-size=\"{font_size}\" font-family=\"{TECH_FONT}\" text-anchor=\"middle\" dominant-baseline=\"central\">{}</text>\n    </g>",
        escape_xml(&item.text)
    )
}

fn write_dimension_arrows(
    svg: &mut String,
    x: f64,
    y: f64,
    half: f64,
    gap: f64,
    arrow: f64,
    orientation: DimensionOrientation,
) -> fmt::Result {
    match orientation {
        DimensionOrientation::Horizontal => {
            let (left, right) = (x - half, x + half);
            writeln!(
                svg,
                "      <line x1=\"{left}\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\"/>",
                x - gap
            )?;
            writeln!(
                svg,
                "      <line x1=\"{}\" y1=\"{y}\" x2=\"{right}\" y2=\"{y}\"/>",
                x + gap
            )?;
            writeln!(
                svg,
                "      <path d=\"M {left} {y} L {} {} L {} {} Z\" fill=\"#000000\"/>",
                left + arrow,
                y - arrow * 0.4,
                left + arrow,
                y + arrow * 0.4
            )?;
            writeln!(
                svg,
                "      <path d=\"M {right} {y} L {} {} L {} {} Z\" fill=\"#000000\"/>",
                right - arrow,
                y - arrow * 0.4,
                right - arrow,
                y + arrow * 0.4
            )
        }
        DimensionOrientation::Vertical => {
            let (top, bottom) = (y - half, y + half);
            writeln!(
                svg,
                "      <line x1=\"{x}\" y1=\"{top}\" x2=\"{x}\" y2=\"{}\"/>",
                y - gap
            )?;
            writeln!(
                svg,
                "      <line x1=\"{x}\" y1=\"{}\" x2=\"{x}\" y2=\"{bottom}\"/>",
                y + gap
            )?;
            writeln!(
                svg,
                "      <path d=\"M {x} {top} L {} {} L {} {} Z\" fill=\"#000000\"/>",
                x - arrow * 0.4,
                top + arrow,
                x + arrow * 0.4,
                top + arrow
            )?;
            writeln!(
                svg,
                "      <path d=\"M {x} {bottom} L {} {} L {} {} Z\" fill=\"#000000\"/>",
                x - arrow * 0.4,
                bottom - arrow,
                x + arrow * 0.4,
                bottom - arrow
            )
        }
    }
}

fn write_dimension(svg: &mut String, item: &Dimension, options: SvgOptions) -> fmt::Result {
    const FONT_SIZE: f64 = 4.0;
    const TECH_FONT: &str = "osifont, 'DejaVu Sans', Arial, sans-serif";
    let (x, y) = (
        item.text_origin.x * METRES_TO_MM,
        -item.text_origin.y * METRES_TO_MM,
    );
    let half = item.paper_length_m * METRES_TO_MM * 0.5;
    let text_w = FONT_SIZE * 0.62 * usize_to_f64(item.text.len());
    let gap = (text_w * 0.5 + 1.0).min(half * 0.4);
    let arrow = 3.0f64.min(half * 0.2);

    writeln!(
        svg,
        "    <g stroke=\"#000000\" stroke-width=\"{}\" data-source-table=\"{}\">",
        options.default_stroke_width_mm,
        escape_xml(&item.source_table)
    )?;
    if item.paper_length_m > 0.0 {
        write_dimension_arrows(svg, x, y, half, gap, arrow, item.orientation)?;
    }
    write!(
        svg,
        "      <text x=\"{x}\" y=\"{y}\" fill=\"#000000\" stroke=\"none\" font-size=\"{FONT_SIZE}\" font-family=\"{TECH_FONT}\" text-anchor=\"middle\" dominant-baseline=\"central\""
    )?;
    if item.orientation == DimensionOrientation::Vertical {
        write!(svg, " transform=\"rotate(-90 {x} {y})\"")?;
    }
    writeln!(svg, ">{}</text>\n    </g>", escape_xml(&item.text))
}

fn compute_view_box(
    sheet: &DrawingSheetGeometry,
    bounds: &Bounds,
    options: SvgOptions,
) -> (f64, f64, f64, f64) {
    let fixed = sheet.width_m.is_finite()
        && sheet.height_m.is_finite()
        && sheet.width_m > 0.0
        && sheet.height_m > 0.0;
    if fixed {
        (
            0.0,
            -sheet.height_m * METRES_TO_MM,
            sheet.width_m * METRES_TO_MM,
            sheet.height_m * METRES_TO_MM,
        )
    } else {
        (
            bounds.min_x * METRES_TO_MM - options.margin_mm,
            -bounds.max_y * METRES_TO_MM - options.margin_mm,
            (bounds.max_x - bounds.min_x) * METRES_TO_MM + 2.0 * options.margin_mm,
            (bounds.max_y - bounds.min_y) * METRES_TO_MM + 2.0 * options.margin_mm,
        )
    }
}

fn render_svg_body(
    svg: &mut String,
    sheet: &DrawingSheetGeometry,
    view_box: (f64, f64, f64, f64),
    options: SvgOptions,
) -> fmt::Result {
    let (vx, vy, w, h) = view_box;
    writeln!(svg, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
    writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}mm\" height=\"{h}mm\" viewBox=\"{vx} {vy} {w} {h}\">"
    )?;
    writeln!(svg, "  <title>{}</title>", escape_xml(&sheet.name))?;
    writeln!(
        svg,
        "  <rect x=\"{vx}\" y=\"{vy}\" width=\"{w}\" height=\"{h}\" fill=\"#ffffff\"/>"
    )?;
    svg.push_str("  <g fill=\"none\" stroke-linecap=\"square\">\n");

    let mut tracker = PatternTracker {
        previous: None,
        distance_mm: 0.0,
    };
    for entity in &sheet.entities {
        if !matches!(entity, DrawingEntity::Line(_)) {
            tracker.previous = None;
        }
        match entity {
            DrawingEntity::Line(l) => write_line(svg, l, sheet, options, &mut tracker)?,
            DrawingEntity::Arc(a) => write_arc(svg, a, sheet, options)?,
            DrawingEntity::FilledTriangle(t) => write_filled_triangle(svg, t)?,
            DrawingEntity::RasterImage(img) => write_raster_image(svg, img)?,
            DrawingEntity::Text(t) => write_text(svg, t)?,
            DrawingEntity::BomBalloon(b) => write_bom_balloon(svg, b, options)?,
            DrawingEntity::Dimension(d) => write_dimension(svg, d, options)?,
        }
    }
    svg.push_str("  </g>\n</svg>\n");
    Ok(())
}

/// Renders a [`DrawingSheetGeometry`] to a standalone UTF-8 SVG document.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] if `options` contain invalid numeric values
/// or if `sheet` has no renderable entities.
pub fn write_sheet_svg(sheet: &DrawingSheetGeometry, options: SvgOptions) -> Result<String> {
    if !options.margin_mm.is_finite()
        || options.margin_mm < 0.0
        || !options.default_stroke_width_mm.is_finite()
        || options.default_stroke_width_mm <= 0.0
    {
        return Err(Error::InvalidArgument {
            reason: "Invalid SVG options".to_owned(),
        });
    }

    let bounds = compute_sheet_bounds(sheet);
    if !bounds.is_valid() {
        return Err(Error::InvalidArgument {
            reason: "Cannot render an empty drawing sheet".to_owned(),
        });
    }

    let view_box = compute_view_box(sheet, &bounds, options);
    let mut svg = String::with_capacity(4096);
    render_svg_body(&mut svg, sheet, view_box, options).map_err(|e| Error::InvalidFormat {
        reason: format!("SVG formatting failed: {e}"),
    })?;
    Ok(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_lines_arcs_text_raster_and_rejects_empty() {
        let empty = DrawingSheetGeometry::default();
        assert!(write_sheet_svg(&empty, SvgOptions::default()).is_err());

        let sheet = DrawingSheetGeometry {
            name: "Sheet <1>".to_owned(),
            width_m: 0.297,
            height_m: 0.210,
            entities: vec![
                DrawingEntity::Line(Line2D {
                    start: Vec2 { x: 0.01, y: 0.02 },
                    end: Vec2 { x: 0.10, y: 0.02 },
                    style: LineStyle {
                        rgb: 0x112233,
                        pattern: LinePattern::Hidden,
                        source_line_style: 0,
                        source_line_weight: 0,
                    },
                    source_table: "test".to_owned(),
                }),
                DrawingEntity::Arc(Arc2D {
                    start: Vec2 { x: 0.05, y: 0.05 },
                    end: Vec2 { x: 0.05, y: 0.05 },
                    center: Vec2 { x: 0.04, y: 0.05 },
                    normal_z: 1.0,
                    style: LineStyle::default(),
                    source_table: "arc".to_owned(),
                }),
                DrawingEntity::RasterImage(RasterImage2D {
                    bottom_left: Vec2 { x: 0.01, y: 0.01 },
                    width: 0.01,
                    height: 0.01,
                    pixel_width: 1,
                    pixel_height: 1,
                    rgba: vec![255, 0, 0, 255],
                    source_table: "img".to_owned(),
                }),
                DrawingEntity::Text(TextAnnotation {
                    text: "A & B".to_owned(),
                    origin: Vec2 { x: 0.02, y: 0.03 },
                    height: 0.003,
                    font_family: "Arial".to_owned(),
                    ..TextAnnotation::default()
                }),
            ],
            ..DrawingSheetGeometry::default()
        };

        let svg = write_sheet_svg(&sheet, SvgOptions::default()).unwrap();
        assert!(svg.contains("<title>Sheet &lt;1&gt;</title>"));
        assert!(svg.contains("stroke=\"#112233\""));
        assert!(svg.contains("stroke-dasharray=\"1.27 0.635\""));
        assert!(svg.contains("<circle "));
        assert!(svg.contains("data:image/png;base64,"));
        assert!(svg.contains("A &amp; B"));
    }
}
