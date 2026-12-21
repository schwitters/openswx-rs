//! Readers for cached SolidWorks visual properties and scene lights in `Contents/VBLists`.

use crate::drawing::{
    DrawingAppearance, DrawingAppearanceScope, DrawingLightKind, DrawingSceneLight, Vec3,
};
use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at, read_u32_le_at};

const VISUAL_PROPERTIES_CLASS: &[u8] = b"moVisualProperties_c";
const AMBIENT_LIGHT_CLASS: &[u8] = b"moAmbientLight_c";
const DIRECTION_LIGHT_CLASS: &[u8] = b"moDirectionLight_c";
const UTF16_MARKER: [u8; 3] = [0xFF, 0xFE, 0xFF];
const CLASS_MARKER: [u8; 4] = [0xFF, 0xFF, 0x01, 0x00];

fn color_ref_to_rgb(packed: u32) -> u32 {
    ((packed & 0x00_00FF) << 16) | (packed & 0x00_FF00) | ((packed & 0xFF_0000) >> 16)
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    let tail = haystack.get(start..)?;
    let rel = tail.windows(needle.len()).position(|w| w == needle)?;
    start.checked_add(rel)
}

fn read_utf16_name(data: &[u8], marker_offset: usize) -> Option<String> {
    if data.get(marker_offset..marker_offset.checked_add(3)?) != Some(UTF16_MARKER.as_slice()) {
        return None;
    }
    let count = usize::from(*data.get(marker_offset.checked_add(3)?)?);
    if count == 0 || count > 127 {
        return None;
    }
    let start = marker_offset.checked_add(4)?;
    let end = start.checked_add(count.checked_mul(2)?)?;
    if end > data.len() {
        return None;
    }

    let mut units = Vec::with_capacity(count);
    for i in 0..count {
        units.push(read_u16_le_at(data, start.checked_add(i.checked_mul(2)?)?)?);
    }
    let decoded = String::from_utf16(&units).ok()?;
    if decoded.chars().any(|ch| u32::from(ch) < 0x20) {
        return None;
    }
    Some(decoded)
}

fn parse_light_record(
    data: &[u8],
    payload_offset: usize,
    source_offset: usize,
    kind: DrawingLightKind,
) -> Option<DrawingSceneLight> {
    const NAME_OFFSET: usize = 44;
    const DIRECTION_OFFSET: usize = 128;

    let required = match kind {
        DrawingLightKind::Directional => DIRECTION_OFFSET.checked_add(24)?,
        DrawingLightKind::Ambient => NAME_OFFSET.checked_add(4)?,
    };
    if payload_offset.checked_add(required)? > data.len() {
        return None;
    }

    let ambient = read_f64_le_at(data, payload_offset)?;
    let diffuse = read_f64_le_at(data, payload_offset.checked_add(8)?)?;
    let specular = read_f64_le_at(data, payload_offset.checked_add(16)?)?;
    if !ambient.is_finite()
        || !diffuse.is_finite()
        || !specular.is_finite()
        || ambient.abs() > 10.0
        || diffuse.abs() > 10.0
        || specular.abs() > 10.0
    {
        return None;
    }

    let name = read_utf16_name(data, payload_offset.checked_add(NAME_OFFSET)?)?;
    let rgb = color_ref_to_rgb(read_u32_le_at(data, payload_offset.checked_add(24)?)?);
    let enabled = read_u32_le_at(data, payload_offset.checked_add(40)?)? != 0;

    let direction = match kind {
        DrawingLightKind::Ambient => Vec3::default(),
        DrawingLightKind::Directional => {
            let dir_off = payload_offset.checked_add(DIRECTION_OFFSET)?;
            let dir = Vec3 {
                x: read_f64_le_at(data, dir_off)?,
                y: read_f64_le_at(data, dir_off.checked_add(8)?)?,
                z: read_f64_le_at(data, dir_off.checked_add(16)?)?,
            };
            let len_sq = dir.x * dir.x + dir.y * dir.y + dir.z * dir.z;
            if !len_sq.is_finite() || !(1e-20..=1e12).contains(&len_sq) {
                return None;
            }
            dir
        }
    };

    Some(DrawingSceneLight {
        kind,
        name,
        ambient,
        diffuse,
        specular,
        rgb,
        enabled,
        direction,
        source_offset: u64::try_from(source_offset).unwrap_or(0),
    })
}

/// Reads confirmed `moVisualProperties_c` definitions from `Contents/VBLists`.
#[must_use]
pub fn read_appearances(data: &[u8]) -> Vec<DrawingAppearance> {
    let mut appearances = Vec::new();
    let mut cursor = 0usize;

    while let Some(class_offset) = find_subslice(data, VISUAL_PROPERTIES_CLASS, cursor) {
        let packed_offset = class_offset.saturating_add(VISUAL_PROPERTIES_CLASS.len());
        let name = read_utf16_name(data, packed_offset.saturating_add(12))
            .or_else(|| read_utf16_name(data, packed_offset.saturating_add(16)));
        if let (Some(name), Some(packed)) = (name, read_u32_le_at(data, packed_offset))
            && packed_offset.saturating_add(20) <= data.len()
        {
            appearances.push(DrawingAppearance {
                name,
                rgb: color_ref_to_rgb(packed),
                opacity: 1.0,
                source_offset: u64::try_from(class_offset).unwrap_or(0),
                scope: DrawingAppearanceScope::ClassDefinition,
                has_material_response: false,
            });
        }
        cursor = packed_offset;
    }

    if data.len() >= 18 {
        let limit = data.len().saturating_sub(18);
        for offset in 0..=limit {
            if data.get(offset) != Some(&0x33) || data.get(offset.saturating_add(1)) != Some(&0x80)
            {
                continue;
            }
            let name = read_utf16_name(data, offset.saturating_add(14))
                .or_else(|| read_utf16_name(data, offset.saturating_add(18)));
            if let (Some(name), Some(packed)) =
                (name, read_u32_le_at(data, offset.saturating_add(2)))
            {
                appearances.push(DrawingAppearance {
                    name,
                    rgb: color_ref_to_rgb(packed),
                    opacity: 1.0,
                    source_offset: u64::try_from(offset).unwrap_or(0),
                    scope: DrawingAppearanceScope::InlineUnresolved,
                    has_material_response: false,
                });
            }
        }
    }

    appearances.sort_by_key(|a| a.source_offset);
    appearances
}

/// Reads class-level and inline `moAmbientLight_c`/`moDirectionLight_c` records
/// from `Contents/VBLists`.
#[must_use]
pub fn read_scene_lights(data: &[u8]) -> Vec<DrawingSceneLight> {
    let mut lights = Vec::new();
    for (class_name, kind) in [
        (AMBIENT_LIGHT_CLASS, DrawingLightKind::Ambient),
        (DIRECTION_LIGHT_CLASS, DrawingLightKind::Directional),
    ] {
        let mut cursor = 0usize;
        while let Some(class_offset) = find_subslice(data, class_name, cursor) {
            let payload_offset = class_offset.saturating_add(class_name.len());
            let limit = find_subslice(data, &CLASS_MARKER, payload_offset).unwrap_or(data.len());
            if let Some(light) = parse_light_record(data, payload_offset, class_offset, kind) {
                lights.push(light);
            }
            if kind == DrawingLightKind::Directional && limit >= 2 {
                let scan_end = limit.saturating_sub(2);
                for offset in payload_offset..=scan_end {
                    if data.get(offset) == Some(&0x07)
                        && data.get(offset.saturating_add(1)) == Some(&0x80)
                        && let Some(light) =
                            parse_light_record(data, offset.saturating_add(2), offset, kind)
                    {
                        lights.push(light);
                    }
                }
            }
            cursor = payload_offset;
        }
    }
    lights.sort_by_key(|l| l.source_offset);
    lights
}
