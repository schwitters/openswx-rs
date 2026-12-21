//! Extended SolidWorks metadata readers: length units, bounding envelope,
//! BMP thumbnails, and assembly virtual components.

use std::collections::BTreeSet;

use roxmltree::{Document as XmlDocument, Node};

use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at, read_u32_le_at};
use crate::internal::stream_store::StreamMap;
use crate::types::{BoundingEnvelope, Component, DocumentType, LengthUnit, VirtualComponent};

const BBOX_TOKEN: &[u8] = b"moBBoxCenterData_c";
const LENGTH_UNIT_TOKEN: &[u8] = b"moLengthUserUnits_c";
const MFC_UTF16_MARKER: [u8; 3] = [0xFF, 0xFE, 0xFF];

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    let tail = haystack.get(start..)?;
    let rel = tail.windows(needle.len()).position(|w| w == needle)?;
    start.checked_add(rel)
}

/// Converts a SolidWorks `swLengthUnit_e` integer code into [`LengthUnit`].
pub(crate) const fn length_unit_from_code(code: i32) -> LengthUnit {
    match code {
        0 => LengthUnit::Millimetres,
        1 => LengthUnit::Centimetres,
        2 => LengthUnit::Metres,
        3 => LengthUnit::Inches,
        4 => LengthUnit::Feet,
        5 => LengthUnit::FeetAndInches,
        6 => LengthUnit::Angstroms,
        7 => LengthUnit::Nanometres,
        8 => LengthUnit::Micrometres,
        9 => LengthUnit::Mils,
        10 => LengthUnit::Microinches,
        other => LengthUnit::Unknown(other),
    }
}

/// Maps a SolidWorks linear unit display name (e.g. `"mm"`, `"in"`) to [`LengthUnit`].
fn length_unit_from_name(name: &str) -> Option<LengthUnit> {
    match name.trim().to_ascii_lowercase().as_str() {
        "mm" | "millimeters" | "millimetres" => Some(LengthUnit::Millimetres),
        "cm" | "centimeters" | "centimetres" => Some(LengthUnit::Centimetres),
        "m" | "meters" | "metres" => Some(LengthUnit::Metres),
        "in" | "inch" | "inches" => Some(LengthUnit::Inches),
        "ft" | "foot" | "feet" => Some(LengthUnit::Feet),
        "ft-in" | "ft/in" => Some(LengthUnit::FeetAndInches),
        "angstrom" | "angstroms" => Some(LengthUnit::Angstroms),
        "nm" | "nanometers" | "nanometres" => Some(LengthUnit::Nanometres),
        "um" | "µm" | "micrometers" | "micrometres" => Some(LengthUnit::Micrometres),
        "mil" | "mils" => Some(LengthUnit::Mils),
        "uin" | "µin" | "microinches" => Some(LengthUnit::Microinches),
        _ => None,
    }
}

/// Scans XML and binary streams for the document's declared linear length unit.
pub(crate) fn extract_length_unit(streams: &StreamMap) -> Option<LengthUnit> {
    for (name, data) in streams {
        if (name.ends_with(".xml") || name.contains("ISolidWorksInformation"))
            && let Some(unit) = scan_units_xml(data)
        {
            return Some(unit);
        }
    }
    for data in streams.values() {
        if let Some(unit_name) = scan_length_user_units(data)
            && let Some(unit) = length_unit_from_name(&unit_name)
        {
            return Some(unit);
        }
    }
    None
}

fn scan_units_xml(payload: &[u8]) -> Option<LengthUnit> {
    let text = std::str::from_utf8(payload).ok()?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = XmlDocument::parse(trimmed).ok()?;
    for node in doc.descendants().filter(Node::is_element) {
        let raw = if node.tag_name().name() == "SW_UnitsLinear" {
            node.text()
        } else if node.attribute("Name") == Some("SW_UnitsLinear")
            || node.attribute("name") == Some("SW_UnitsLinear")
        {
            node.attribute("Value").or_else(|| node.text()).or_else(|| {
                node.children()
                    .find(Node::is_element)
                    .and_then(|c| c.text())
            })
        } else {
            node.attribute("SW_UnitsLinear")
        };
        if let Some(code) = raw.and_then(|v| v.trim().parse::<i32>().ok()) {
            return Some(length_unit_from_code(code));
        }
    }
    None
}

fn scan_length_user_units(payload: &[u8]) -> Option<String> {
    let mut cursor = 0usize;
    while let Some(offset) = find_subslice(payload, LENGTH_UNIT_TOKEN, cursor) {
        cursor = offset.saturating_add(1);
        let marker_start = offset.checked_add(LENGTH_UNIT_TOKEN.len())?;
        let marker_end = marker_start.checked_add(MFC_UTF16_MARKER.len())?;
        if payload.get(marker_start..marker_end) != Some(MFC_UTF16_MARKER.as_slice()) {
            continue;
        }
        let byte_len = usize::from(*payload.get(marker_end)?);
        if byte_len == 0 || byte_len % 2 != 0 {
            continue;
        }
        let text_start = marker_end.checked_add(1)?;
        let text_end = text_start.checked_add(byte_len)?;
        let raw = payload.get(text_start..text_end)?;
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .filter_map(|c| c.try_into().ok().map(u16::from_le_bytes))
            .collect();
        let decoded = String::from_utf16_lossy(&units);
        if !decoded.trim().is_empty() {
            return Some(decoded);
        }
    }
    None
}

/// Extracts the model bounding envelope (`moBBoxCenterData_c`) in metres, if present.
pub(crate) fn extract_bounding_envelope(streams: &StreamMap) -> Option<BoundingEnvelope> {
    for payload in streams.values() {
        let mut cursor = 0usize;
        while let Some(offset) = find_subslice(payload, BBOX_TOKEN, cursor) {
            cursor = offset.saturating_add(1);
            let Some(start) = offset
                .checked_add(BBOX_TOKEN.len())
                .and_then(|o| o.checked_add(4))
            else {
                continue;
            };
            let (Some(cx), Some(cy), Some(cz), Some(r)) = (
                read_f64_le_at(payload, start),
                read_f64_le_at(payload, start.saturating_add(8)),
                read_f64_le_at(payload, start.saturating_add(16)),
                read_f64_le_at(payload, start.saturating_add(24)),
            ) else {
                continue;
            };
            if cx.is_finite() && cy.is_finite() && cz.is_finite() && r.is_finite() && r >= 0.0 {
                return Some(BoundingEnvelope {
                    center: [cx, cy, cz],
                    radius: r,
                });
            }
        }
    }
    None
}

/// Extracts a BMP/DIB preview thumbnail from the container streams, if present.
pub(crate) fn extract_preview_bmp(streams: &StreamMap) -> Vec<u8> {
    for candidate in ["Preview", "PreviewBMP", "PreviewBitmap"] {
        if let Some(data) = streams.get(candidate)
            && is_bmp_or_dib(data)
        {
            return data.clone();
        }
    }
    for (name, data) in streams {
        if name.contains("Preview") && !name.contains("PNG") && is_bmp_or_dib(data) {
            return data.clone();
        }
    }
    Vec::new()
}

fn is_bmp_or_dib(payload: &[u8]) -> bool {
    if payload.get(..2) == Some(b"BM".as_slice()) && payload.len() >= 54 {
        return true;
    }
    let Some(header_size) = read_u32_le_at(payload, 4) else {
        return false;
    };
    let Some(bpp) = read_u16_le_at(payload, 18) else {
        return false;
    };
    header_size == 40 && matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32)
}

/// Discovers embedded virtual components from assembly component lists and container streams.
pub(crate) fn discover_virtual_components(
    streams: &StreamMap,
    components: &[Component],
) -> Vec<VirtualComponent> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for comp in components {
        if !comp.is_virtual {
            continue;
        }
        let key = comp.name.to_ascii_lowercase();
        if seen.insert(key) {
            let doc_type = infer_type_from_str(&comp.path);
            out.push(VirtualComponent {
                name: comp.name.clone(),
                stream_prefix: comp.path.clone(),
                doc_type,
            });
        }
    }

    for stream_name in streams.keys() {
        let Some(rest) = stream_name
            .strip_prefix("Contents/VirtualComp-")
            .or_else(|| stream_name.strip_prefix("VirtualComp-"))
        else {
            continue;
        };
        let prefix_seg = rest.split('/').next().unwrap_or(rest);
        if prefix_seg.is_empty() {
            continue;
        }
        let key = prefix_seg.to_ascii_lowercase();
        if seen.insert(key) {
            let doc_type = infer_type_from_str(prefix_seg);
            out.push(VirtualComponent {
                name: prefix_seg.to_owned(),
                stream_prefix: format!("Contents/VirtualComp-{prefix_seg}"),
                doc_type,
            });
        }
    }

    out
}

fn infer_type_from_str(s: &str) -> DocumentType {
    let lower = s.to_ascii_lowercase();
    if lower.contains(".sldasm") {
        DocumentType::Assembly
    } else if lower.contains(".slddrw") {
        DocumentType::Drawing
    } else {
        DocumentType::Part
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_units_bbox_bmp_and_virtual_components() {
        let mut streams = StreamMap::new();
        streams.insert(
            "docProps/ISolidWorksInformation.xml".to_owned(),
            b"<properties><SW_UnitsLinear>3</SW_UnitsLinear></properties>".to_vec(),
        );
        let mut bbox_bytes = Vec::new();
        bbox_bytes.extend_from_slice(BBOX_TOKEN);
        bbox_bytes.extend_from_slice(&[0, 0, 0, 0]);
        bbox_bytes.extend_from_slice(&1.0f64.to_le_bytes());
        bbox_bytes.extend_from_slice(&2.0f64.to_le_bytes());
        bbox_bytes.extend_from_slice(&3.0f64.to_le_bytes());
        bbox_bytes.extend_from_slice(&0.5f64.to_le_bytes());
        streams.insert("Contents/Config-0-Header".to_owned(), bbox_bytes);

        let mut dib = vec![0u8; 40];
        dib[4..8].copy_from_slice(&40u32.to_le_bytes());
        dib[18..20].copy_from_slice(&24u16.to_le_bytes());
        streams.insert("Preview".to_owned(), dib);
        streams.insert(
            "Contents/VirtualComp-Bracket.SLDPRT/Header".to_owned(),
            b"v".to_vec(),
        );

        assert_eq!(extract_length_unit(&streams), Some(LengthUnit::Inches));
        let bbox = extract_bounding_envelope(&streams).unwrap();
        assert_eq!(bbox.center, [1.0, 2.0, 3.0]);
        assert_eq!(bbox.radius, 0.5);
        assert_eq!(extract_preview_bmp(&streams).len(), 40);

        let vcomps = discover_virtual_components(&streams, &[]);
        assert_eq!(vcomps.len(), 1);
        assert_eq!(vcomps[0].name, "Bracket.SLDPRT");
        assert_eq!(vcomps[0].doc_type, DocumentType::Part);
    }
}
