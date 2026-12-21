//! Parser for `swXmlContents/Tables` drawing table XML.

use std::collections::BTreeSet;

use roxmltree::{Document as XmlDocument, Node};

use crate::drawing::{
    DrawingEntity, DrawingGeometry, DrawingSheetGeometry, Line2D, LineStyle, TextAnchor,
    TextAnnotation, Vec2,
};
use crate::error::{Error, Result};

fn read_f64_attr(node: Node<'_, '_>, name: &str) -> Option<f64> {
    let val = node.attribute(name)?.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

fn read_i32_attr(node: Node<'_, '_>, name: &str, fallback: i32) -> i32 {
    node.attribute(name)
        .and_then(|s| s.parse::<i32>().ok())
        .unwrap_or(fallback)
}

fn color_ref_to_rgb(node: Node<'_, '_>, name: &str) -> u32 {
    let color_ref = read_i32_attr(node, name, -1);
    let Ok(value) = u32::try_from(color_ref) else {
        return 0;
    };
    let red = value & 0xFF;
    let green = (value >> 8) & 0xFF;
    let blue = (value >> 16) & 0xFF;
    (red << 16) | (green << 8) | blue
}

fn sum_widths(widths: &str) -> f64 {
    widths
        .split_whitespace()
        .filter_map(|t| t.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum()
}

fn child_by_name<'a, 'input>(node: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == local)
}

fn find_char_format<'a, 'input>(
    node: Node<'a, 'input>,
    table: Node<'a, 'input>,
) -> Option<Node<'a, 'input>> {
    let mut parent = node.parent();
    while let Some(p) = parent {
        if p == table {
            break;
        }
        if let Some(fmt) = child_by_name(p, "Charformat") {
            return Some(fmt);
        }
        parent = p.parent();
    }
    child_by_name(table, "Charformat")
}

fn find_or_create_sheet<'a>(
    drawing: &'a mut DrawingGeometry,
    name: &str,
) -> &'a mut DrawingSheetGeometry {
    if let Some(idx) = drawing.sheets.iter().position(|s| s.name == name) {
        return drawing
            .sheets
            .get_mut(idx)
            .expect("index returned by position() is in bounds");
    }
    drawing.sheets.push(DrawingSheetGeometry {
        name: name.to_owned(),
        ..DrawingSheetGeometry::default()
    });
    drawing
        .sheets
        .last_mut()
        .expect("just pushed a sheet to drawing.sheets")
}

type TextDedupKey = (String, u64, u64, u64, String, String);

fn process_line_node(
    node: Node<'_, '_>,
    table_name: &str,
    table_style: LineStyle,
    sheet: &mut DrawingSheetGeometry,
) {
    if let (Some(start), Some(end)) = (child_by_name(node, "StartPt"), child_by_name(node, "EndPt"))
        && let (Some(x1), Some(y1), Some(x2), Some(y2)) = (
            read_f64_attr(start, "X"),
            read_f64_attr(start, "Y"),
            read_f64_attr(end, "X"),
            read_f64_attr(end, "Y"),
        )
    {
        sheet.entities.push(DrawingEntity::Line(Line2D {
            start: Vec2 { x: x1, y: y1 },
            end: Vec2 { x: x2, y: y2 },
            style: table_style,
            source_table: table_name.to_owned(),
        }));
    }
}

fn process_table_node(
    node: Node<'_, '_>,
    table: Node<'_, '_>,
    table_name: &str,
    sheet_name: &str,
    table_style: LineStyle,
    sheet: &mut DrawingSheetGeometry,
    seen_text: &mut BTreeSet<TextDedupKey>,
) {
    let tag = node.tag_name().name();
    if tag == "Line" {
        process_line_node(node, table_name, table_style, sheet);
        return;
    }
    if tag != "Text_Element" {
        return;
    }
    let Some(point) = child_by_name(node, "Point") else {
        return;
    };
    let (Some(x), Some(y)) = (read_f64_attr(point, "X"), read_f64_attr(point, "Y")) else {
        return;
    };
    let angle = read_f64_attr(node, "Angle").unwrap_or(0.0);
    let value = node.attribute("Text").unwrap_or_default().to_owned();
    let format = find_char_format(node, table);
    let height = format.and_then(|f| read_f64_attr(f, "Size")).unwrap_or(0.0);
    let font = format
        .and_then(|f| f.attribute("TypeFace"))
        .unwrap_or_default()
        .to_owned();

    let key = (
        value.clone(),
        x.to_bits(),
        y.to_bits(),
        angle.to_bits(),
        sheet_name.to_owned(),
        table_name.to_owned(),
    );
    if !seen_text.insert(key) {
        return;
    }

    sheet.entities.push(DrawingEntity::Text(TextAnnotation {
        text: value,
        origin: Vec2 { x, y },
        rotation_radians: angle,
        height,
        width: sum_widths(node.attribute("CellWidthArray").unwrap_or_default()),
        font_family: font,
        source_table: table_name.to_owned(),
        anchor: TextAnchor::Start,
        rendered_width: 0.0,
        height_is_cap_height: false,
        bold: false,
    }));
}

/// Parses the XML stored in the modern `swXmlContents/Tables` stream.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if no XML is found, the XML is malformed,
/// or the root element is not `<Tables>`.
pub fn read_tables_xml(xml: &[u8]) -> Result<DrawingGeometry> {
    let Some(first_lt) = xml.iter().position(|&b| b == b'<') else {
        return Err(Error::InvalidFormat {
            reason: "Tables stream does not contain XML".to_owned(),
        });
    };
    let xml_slice = xml.get(first_lt..).unwrap_or(&[]);
    let text = std::str::from_utf8(xml_slice).map_err(|e| Error::InvalidFormat {
        reason: format!("Tables XML is not valid UTF-8: {e}"),
    })?;
    let doc = XmlDocument::parse(text).map_err(|e| Error::InvalidFormat {
        reason: format!("Cannot parse Tables XML: {e}"),
    })?;

    let root = doc.root_element();
    if root.tag_name().name() != "Tables" {
        return Err(Error::InvalidFormat {
            reason: "Tables XML has no Tables root".to_owned(),
        });
    }

    let mut drawing = DrawingGeometry::default();
    let mut seen_text = BTreeSet::new();

    for table in root
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Table")
    {
        let table_name = table.attribute("Display_Name").unwrap_or_default();
        let sheet_name = table.attribute("SheetName").unwrap_or("(unspecified)");
        let sheet = find_or_create_sheet(&mut drawing, sheet_name);

        let mut table_style = LineStyle::default();
        if let Some(pen) = child_by_name(table, "GridLines").and_then(|g| child_by_name(g, "Pen")) {
            table_style.rgb = color_ref_to_rgb(pen, "ColorRef");
            table_style.source_line_style = read_i32_attr(pen, "LineStyle", 0);
            table_style.source_line_weight = read_i32_attr(pen, "LineWeight", 0);
        }

        for node in table.descendants().filter(Node::is_element) {
            if node == table {
                continue;
            }
            process_table_node(
                node,
                table,
                table_name,
                sheet_name,
                table_style,
                sheet,
                &mut seen_text,
            );
        }
    }

    Ok(drawing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tables_xml_lines_and_deduplicates_text() {
        let xml = br#"<Tables>
  <Table Display_Name="BOM1" SheetName="Sheet1">
    <GridLines><Pen ColorRef="255" LineStyle="0" LineWeight="1"/></GridLines>
    <Charformat Size="0.0035" TypeFace="Arial"/>
    <Line><StartPt X="0.01" Y="0.02"/><EndPt X="0.05" Y="0.02"/></Line>
    <Text_Element Text="ITEM" Angle="0.0" CellWidthArray="0.01 0.02"><Point X="0.01" Y="0.02"/></Text_Element>
    <Text_Element Text="ITEM" Angle="0.0" CellWidthArray="0.01 0.02"><Point X="0.01" Y="0.02"/></Text_Element>
  </Table>
</Tables>"#;

        let drawing = read_tables_xml(xml).unwrap();
        assert_eq!(drawing.sheets.len(), 1);
        assert_eq!(drawing.sheets[0].name, "Sheet1");
        assert_eq!(drawing.sheets[0].entities.len(), 2);
        let DrawingEntity::Line(line) = &drawing.sheets[0].entities[0] else {
            panic!("expected line");
        };
        assert_eq!(line.style.rgb, 0xFF0000);
        assert_eq!(line.start.x, 0.01);

        let DrawingEntity::Text(text) = &drawing.sheets[0].entities[1] else {
            panic!("expected text");
        };
        assert_eq!(text.text, "ITEM");
        assert_eq!(text.font_family, "Arial");
        assert!((text.width - 0.03).abs() < 1e-9);
    }
}
