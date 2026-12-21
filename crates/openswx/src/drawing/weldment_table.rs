//! Reader for legacy weldment/cut-list table grids and text in `Contents/Definition`.

use std::collections::BTreeSet;

use crate::drawing::binary_scan::{
    EncodedString, find_bytes, owner_sheet_at, read_utf16_strings, usize_to_f64,
};
use crate::drawing::{Line2D, LineStyle, TextAnchor, TextAnnotation, Vec2};
use crate::error::{Error, Result};
use crate::internal::byte_reader::read_f64_le_at;

const COLUMN_CLASS: &[u8] = b"moWeldmentTableColumn_c";
const ROW_CLASS: &[u8] = b"moWeldmentTableRow_c";
const GRID_CLASS: &[u8] = b"moWeldmentTableGrid_c";
const DISPLAY_CLASS: &[u8] = b"moDisplayWeldmentTable_c";
const ANCHOR_SEARCH_BYTES: usize = 1024;
const MAX_CACHED_TABLE_BYTES: usize = 1024 * 1024;
const COORD_TOLERANCE: f64 = 5.0e-4;
const TEXT_POS_TOLERANCE: f64 = 1.0e-5;
const BASELINE_TOLERANCE: f64 = 1.0e-6;
const FONT_NAME: &str = "Century Gothic";

fn is_sheet_point(x: f64, y: f64) -> bool {
    x.is_finite() && y.is_finite() && (1.0e-4..=2.0).contains(&x) && (1.0e-4..=2.0).contains(&y)
}

fn find_unique_anchor(definition: &[u8], display_offset: usize) -> Option<Vec2> {
    let first = display_offset.saturating_add(DISPLAY_CLASS.len());
    let last = definition
        .len()
        .min(first.saturating_add(ANCHOR_SEARCH_BYTES));
    let mut anchor = None;
    let mut offset = first;
    while offset.saturating_add(16) <= last {
        if let (Some(x), Some(y)) = (
            read_f64_le_at(definition, offset),
            read_f64_le_at(definition, offset.saturating_add(8)),
        ) && is_sheet_point(x, y)
        {
            if anchor.is_some() {
                return None;
            }
            anchor = Some(Vec2 { x, y });
        }
        offset = offset.saturating_add(1);
    }
    anchor
}

fn read_column_widths(
    definition: &[u8],
    column_offset: usize,
    row_offset: usize,
) -> Option<Vec<f64>> {
    let first_off = column_offset.saturating_add(COLUMN_CLASS.len());
    let first_w = read_f64_le_at(definition, first_off)?;
    let mut widths = vec![first_w];
    let mut offset = first_off.saturating_add(8);
    while offset.saturating_add(10) <= row_offset {
        let pair = definition.get(offset..offset.saturating_add(2));
        if matches!(pair, Some([0x92, 0x8B] | [0x7E, 0x88]))
            && let Some(w) = read_f64_le_at(definition, offset.saturating_add(2))
            && w.is_finite()
            && w > 1.0e-4
            && w < 0.5
        {
            widths.push(w);
        }
        offset = offset.saturating_add(1);
    }
    Some(widths)
}

fn collect_row_count_and_top(
    definition: &[u8],
    strings: &[EncodedString],
    grid_offset: usize,
    cell_end: usize,
    item_number_x: f64,
    anchor_y: f64,
) -> Option<(i32, f64)> {
    let mut item_numbers = BTreeSet::new();
    let mut top_item_y = 0.0f64;
    for item in strings {
        if item.offset <= grid_offset || item.offset >= cell_end {
            continue;
        }
        let Ok(number) = item.value.parse::<i32>() else {
            continue;
        };
        if !(1..=10_000).contains(&number) {
            continue;
        }
        let (Some(x), Some(y)) = (
            read_f64_le_at(definition, item.end),
            read_f64_le_at(definition, item.end.saturating_add(8)),
        ) else {
            continue;
        };
        if (x - item_number_x).abs() > COORD_TOLERANCE || !y.is_finite() || y <= anchor_y || y > 2.0
        {
            continue;
        }
        item_numbers.insert(number);
        top_item_y = top_item_y.max(y);
    }
    let row_count = *item_numbers.iter().next_back()?;
    for n in 1..=row_count {
        if !item_numbers.contains(&n) {
            return None;
        }
    }
    Some((row_count, top_item_y))
}

fn emit_table_grid_lines(
    left: f64,
    anchor: Vec2,
    top: f64,
    row_height: f64,
    row_count: i32,
    widths: &[f64],
) -> Vec<Line2D> {
    let src = "Contents/Definition/moDisplayWeldmentTable_c/grid";
    let mut lines = Vec::new();
    let mut x = left;
    lines.push(Line2D {
        start: Vec2 { x, y: anchor.y },
        end: Vec2 { x, y: top },
        style: LineStyle::default(),
        source_table: src.to_owned(),
    });
    for &w in widths {
        x += w;
        lines.push(Line2D {
            start: Vec2 { x, y: anchor.y },
            end: Vec2 { x, y: top },
            style: LineStyle::default(),
            source_table: src.to_owned(),
        });
    }
    lines.push(Line2D {
        start: Vec2 {
            x: left,
            y: anchor.y,
        },
        end: Vec2 {
            x: anchor.x,
            y: anchor.y,
        },
        style: LineStyle::default(),
        source_table: src.to_owned(),
    });
    for boundary in 0..=row_count {
        let y = top - f64::from(boundary) * row_height;
        lines.push(Line2D {
            start: Vec2 { x: left, y },
            end: Vec2 { x: anchor.x, y },
            style: LineStyle::default(),
            source_table: src.to_owned(),
        });
    }
    lines
}

fn decode_weldment_table_lines_inner(
    definition: &[u8],
    known_sheets: &BTreeSet<&str>,
    sheet_name: &str,
) -> Option<Vec<Line2D>> {
    let col_off = find_bytes(definition, COLUMN_CLASS, 0)?;
    let row_off = find_bytes(definition, ROW_CLASS, 0)?;
    let grid_off = find_bytes(definition, GRID_CLASS, 0)?;
    let disp_off = find_bytes(definition, DISPLAY_CLASS, 0)?;
    if !(col_off < row_off && row_off < grid_off) {
        return None;
    }

    let strings = read_utf16_strings(definition, false);
    if owner_sheet_at(&strings, known_sheets, disp_off) != Some(sheet_name) {
        return None;
    }
    let widths = read_column_widths(definition, col_off, row_off)?;
    let row_height = read_f64_le_at(definition, row_off.saturating_add(ROW_CLASS.len()))?;
    let anchor = find_unique_anchor(definition, disp_off)?;
    if !(2..=32).contains(&widths.len())
        || !row_height.is_finite()
        || !(1.0e-4..0.1).contains(&row_height)
    {
        return None;
    }

    let left = anchor.x - widths.iter().sum::<f64>();
    let first_w = widths.first().copied().unwrap_or(0.0);
    let cell_end = if disp_off > grid_off {
        disp_off
    } else {
        definition
            .len()
            .min(grid_off.saturating_add(MAX_CACHED_TABLE_BYTES))
    };
    let (row_count, top_item_y) = collect_row_count_and_top(
        definition,
        &strings,
        grid_off,
        cell_end,
        left + first_w / 2.0,
        anchor.y,
    )?;

    let top = top_item_y + row_height / 2.0;
    let header_top = top - f64::from(row_count) * row_height;
    if !(left >= 0.0 && left < anchor.x && anchor.y < header_top && header_top < top && top <= 2.0)
    {
        return None;
    }
    Some(emit_table_grid_lines(
        left, anchor, top, row_height, row_count, &widths,
    ))
}

/// Reads the confirmed legacy weldment/cut-list table grid from `Contents/Definition`.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_legacy_weldment_table_lines(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<Line2D>> {
    let known_sheets: BTreeSet<&str> = sheet_names.iter().map(String::as_str).collect();
    if !known_sheets.contains(sheet_name) {
        return Err(Error::NotFound {
            reason: "Requested sheet is not present in the supplied sheet names".to_owned(),
        });
    }
    Ok(
        decode_weldment_table_lines_inner(definition, &known_sheets, sheet_name)
            .unwrap_or_default(),
    )
}

#[derive(Clone, Copy)]
struct ColumnPosition {
    x: f64,
    width: f64,
    anchor: TextAnchor,
}

fn build_column_positions(columns: &[f64]) -> Vec<ColumnPosition> {
    let (Some(&c0), Some(&c1), Some(&c2)) = (columns.first(), columns.get(1), columns.get(2))
    else {
        return Vec::new();
    };
    let mut positions = vec![
        ColumnPosition {
            x: (c0 + c1) / 2.0,
            width: c1 - c0 - 0.001,
            anchor: TextAnchor::Middle,
        },
        ColumnPosition {
            x: c1 + 0.0005,
            width: c2 - c1 - 0.001,
            anchor: TextAnchor::Start,
        },
    ];
    let last_idx = columns.len().saturating_sub(1);
    for col in 2..last_idx.saturating_sub(1) {
        if let (Some(&l), Some(&r)) = (columns.get(col), columns.get(col.saturating_add(1))) {
            positions.push(ColumnPosition {
                x: (l + r) / 2.0,
                width: r - l - 0.001,
                anchor: TextAnchor::Middle,
            });
        }
    }
    if let (Some(&prev), Some(&last)) = (
        columns.get(last_idx.saturating_sub(1)),
        columns.get(last_idx),
    ) {
        positions.push(ColumnPosition {
            x: last - 0.0005,
            width: last - prev - 0.001,
            anchor: TextAnchor::End,
        });
    }
    positions
}

fn resolve_cell_metrics(
    definition: &[u8],
    strings: &[EncodedString],
    index: usize,
    item: &EncodedString,
    col_width: f64,
    row_height: f64,
) -> Option<(f64, f64)> {
    const CELL_WIDTH_AFTER_FONT: usize = 120;
    const CELL_HEIGHT_AFTER_FONT: usize = 128;

    let font = strings
        .get(index.saturating_add(1)..)
        .unwrap_or(&[])
        .iter()
        .take_while(|s| s.offset <= item.end.saturating_add(256))
        .find(|s| s.value == FONT_NAME);

    let mut width = col_width;
    let mut char_fmt_h = 0.0f64;
    let mut meas_h = 0.0f64;
    if let Some(f) = font
        && f.end
            .saturating_add(CELL_HEIGHT_AFTER_FONT)
            .saturating_add(8)
            <= definition.len()
    {
        if let Some(sw) = read_f64_le_at(definition, f.end.saturating_add(CELL_WIDTH_AFTER_FONT))
            && sw.is_finite()
            && sw > 0.0
            && sw <= 0.5
        {
            width = sw;
        }
        char_fmt_h = read_f64_le_at(definition, f.end).unwrap_or(0.0);
        meas_h =
            read_f64_le_at(definition, f.end.saturating_add(CELL_HEIGHT_AFTER_FONT)).unwrap_or(0.0);
    }

    let valid_h = |v: f64| v.is_finite() && (5.0e-4..=0.01).contains(&v);
    let glyph_count = item.value.chars().count();
    let numeric = !item.value.is_empty()
        && item
            .value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',' | b'-'));
    let fitted_h = if numeric {
        0.0025
    } else if glyph_count == 0 {
        row_height * 0.6
    } else {
        (row_height * 0.6).min(width / (0.62 * usize_to_f64(glyph_count)))
    };

    let height = if valid_h(char_fmt_h) {
        char_fmt_h
    } else if valid_h(meas_h) {
        meas_h
    } else {
        fitted_h
    };
    (width.is_finite() && height.is_finite() && width > 0.0 && width <= 0.5 && valid_h(height))
        .then_some((width, height))
}

struct TableLayout {
    bottom: f64,
    header_top: f64,
    top: f64,
    row_height: f64,
    row_count: usize,
    positions: Vec<ColumnPosition>,
}

fn extract_table_layout(grid: &[Line2D]) -> Option<TableLayout> {
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    for line in grid {
        if (line.start.x - line.end.x).abs() < 1.0e-12 {
            columns.push(line.start.x);
        } else if (line.start.y - line.end.y).abs() < 1.0e-12 {
            rows.push(line.start.y);
        }
    }
    columns.sort_by(f64::total_cmp);
    rows.sort_by(f64::total_cmp);
    if columns.len() < 3 || rows.len() < 3 {
        return None;
    }
    let top = rows.last().copied()?;
    let prev_top = rows.get(rows.len().saturating_sub(2)).copied()?;
    Some(TableLayout {
        bottom: rows.first().copied()?,
        header_top: rows.get(1).copied()?,
        top,
        row_height: top - prev_top,
        row_count: rows.len().saturating_sub(2),
        positions: build_column_positions(&columns),
    })
}

fn find_raised_baseline(
    definition: &[u8],
    strings: &[EncodedString],
    grid_off: usize,
    cell_end: usize,
    layout: &TableLayout,
) -> f64 {
    let mut raised = 0.0f64;
    let top_center = layout.top - layout.row_height / 2.0;
    for item in strings {
        if item.offset <= grid_off || item.offset >= cell_end {
            continue;
        }
        if let (Some(x), Some(y)) = (
            read_f64_le_at(definition, item.end),
            read_f64_le_at(definition, item.end.saturating_add(8)),
        ) && layout
            .positions
            .iter()
            .any(|p| (x - p.x).abs() <= TEXT_POS_TOLERANCE)
        {
            let delta = y - top_center;
            if delta > 5.0e-5
                && delta < layout.row_height / 2.0
                && (raised == 0.0 || delta < raised)
            {
                raised = delta;
            }
        }
    }
    raised
}

fn parse_table_cell_annotation(
    definition: &[u8],
    strings: &[EncodedString],
    index: usize,
    item: &EncodedString,
    layout: &TableLayout,
    raised_baseline: f64,
) -> Option<TextAnnotation> {
    let x = read_f64_le_at(definition, item.end)?;
    let y = read_f64_le_at(definition, item.end.saturating_add(8))?;
    let rotation = read_f64_le_at(definition, item.end.saturating_add(16))?;
    let col = layout
        .positions
        .iter()
        .copied()
        .find(|p| (x - p.x).abs() <= TEXT_POS_TOLERANCE)?;
    if !y.is_finite() || !rotation.is_finite() {
        return None;
    }
    let visible = (y > layout.bottom && y < layout.header_top)
        || (0..layout.row_count).any(|row| {
            let centre = layout.top - (usize_to_f64(row) + 0.5) * layout.row_height;
            (y - centre).abs() <= BASELINE_TOLERANCE
                || (raised_baseline > 0.0
                    && (y - centre - raised_baseline).abs() <= BASELINE_TOLERANCE)
        });
    if !visible {
        return None;
    }
    let (width, height) = resolve_cell_metrics(
        definition,
        strings,
        index,
        item,
        col.width,
        layout.row_height,
    )?;
    Some(TextAnnotation {
        text: item.value.clone(),
        origin: Vec2 { x, y },
        rotation_radians: rotation,
        height,
        width,
        font_family: FONT_NAME.to_owned(),
        source_table: "Contents/Definition/moDisplayWeldmentTable_c/cell".to_owned(),
        anchor: col.anchor,
        rendered_width: 0.0,
        height_is_cap_height: true,
        bold: false,
    })
}

/// Reads visible text cells from the legacy weldment/cut-list table in `Contents/Definition`.
///
/// # Errors
/// Returns [`Error::NotFound`] if `sheet_name` is not in `sheet_names`.
pub fn read_legacy_weldment_table_text(
    definition: &[u8],
    sheet_names: &[String],
    sheet_name: &str,
) -> Result<Vec<TextAnnotation>> {
    let grid = read_legacy_weldment_table_lines(definition, sheet_names, sheet_name)?;
    let Some(layout) = extract_table_layout(&grid) else {
        return Ok(Vec::new());
    };
    let (Some(grid_off), Some(disp_off)) = (
        find_bytes(definition, GRID_CLASS, 0),
        find_bytes(definition, DISPLAY_CLASS, 0),
    ) else {
        return Ok(Vec::new());
    };
    let cell_end = if disp_off > grid_off {
        disp_off
    } else {
        definition
            .len()
            .min(grid_off.saturating_add(MAX_CACHED_TABLE_BYTES))
    };
    let strings = read_utf16_strings(definition, false);
    let raised_baseline = find_raised_baseline(definition, &strings, grid_off, cell_end, &layout);

    let mut annotations = Vec::new();
    for (index, item) in strings.iter().enumerate() {
        if item.offset > grid_off
            && item.offset < cell_end
            && let Some(ann) = parse_table_cell_annotation(
                definition,
                &strings,
                index,
                item,
                &layout,
                raised_baseline,
            )
        {
            annotations.push(ann);
        }
    }
    Ok(annotations)
}
