//! Structure-only binary probe for decoded SolidWorks drawing streams.

use crate::internal::byte_reader::{read_f64_le_at, read_u16_le_at};

const CLASS_MARKER: [u8; 4] = [0xFF, 0xFF, 0x01, 0x00];
const SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x1F, 0x00, 0x03];
const LEGACY_SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x07, 0x00, 0x01];
const LEGACY_EXTENDED_SKETCH_MARKER: [u8; 5] = [0xFF, 0xFF, 0x1F, 0x00, 0x01];
const MAX_CLASS_NAME_LENGTH: u16 = 128;
const MAX_PLAUSIBLE_COORD_METRES: f64 = 1_000_000.0;
const COORDINATE_TAG_OFFSETS: [usize; 4] = [56, 64, 42, 48];

/// One MFC class declaration located in a binary drawing stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BinaryClassDeclaration {
    /// Byte offset of the `FF FF 01 00` class marker.
    pub offset: u64,
    /// ASCII class name.
    pub name: String,
}

/// Structural probe summary of a decoded SolidWorks binary drawing stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DrawingBinaryProbe {
    /// Total byte length of the scanned stream.
    pub byte_size: u64,
    /// Count of current sketch markers (`FF FF 1F 00 03`).
    pub current_sketch_markers: u64,
    /// Count of legacy sketch markers (`FF FF 07 00 01`).
    pub legacy_sketch_markers: u64,
    /// Count of legacy extended sketch markers (`FF FF 1F 00 01`).
    pub legacy_extended_sketch_markers: u64,
    /// Count of plausible `(x, y)` `f64` coordinate pairs found at known tag offsets.
    pub coordinate_pair_candidates: u64,
    /// Whether any coordinate pair candidate was found.
    pub has_coordinate_bounds: bool,
    /// Minimum candidate X coordinate in metres.
    pub coordinate_min_x: f64,
    /// Minimum candidate Y coordinate in metres.
    pub coordinate_min_y: f64,
    /// Maximum candidate X coordinate in metres.
    pub coordinate_max_x: f64,
    /// Maximum candidate Y coordinate in metres.
    pub coordinate_max_y: f64,
    /// MFC class declarations discovered in the stream.
    pub classes: Vec<BinaryClassDeclaration>,
}

fn count_markers(data: &[u8], marker: &[u8]) -> u64 {
    if data.len() < marker.len() {
        return 0;
    }
    let mut count = 0u64;
    for window in data.windows(marker.len()) {
        if window == marker {
            count = count.saturating_add(1);
        }
    }
    count
}

fn is_class_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn add_coordinate_candidate(probe: &mut DrawingBinaryProbe, x: f64, y: f64) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    if x.abs() > MAX_PLAUSIBLE_COORD_METRES || y.abs() > MAX_PLAUSIBLE_COORD_METRES {
        return;
    }
    probe.coordinate_pair_candidates = probe.coordinate_pair_candidates.saturating_add(1);
    if !probe.has_coordinate_bounds {
        probe.coordinate_min_x = x;
        probe.coordinate_max_x = x;
        probe.coordinate_min_y = y;
        probe.coordinate_max_y = y;
        probe.has_coordinate_bounds = true;
        return;
    }
    probe.coordinate_min_x = probe.coordinate_min_x.min(x);
    probe.coordinate_min_y = probe.coordinate_min_y.min(y);
    probe.coordinate_max_x = probe.coordinate_max_x.max(x);
    probe.coordinate_max_y = probe.coordinate_max_y.max(y);
}

fn probe_coordinates(data: &[u8], marker: &[u8], probe: &mut DrawingBinaryProbe) {
    if data.len() < marker.len() {
        return;
    }
    for (offset, window) in data.windows(marker.len()).enumerate() {
        if window != marker {
            continue;
        }
        for tag in COORDINATE_TAG_OFFSETS {
            let Some(tag_pos) = offset.checked_add(tag) else {
                continue;
            };
            if data.get(tag_pos) == Some(&0x1E)
                && data.get(tag_pos.saturating_add(1)) == Some(&0x00)
                && let (Some(x), Some(y)) = (
                    read_f64_le_at(data, tag_pos.saturating_add(2)),
                    read_f64_le_at(data, tag_pos.saturating_add(10)),
                )
            {
                add_coordinate_candidate(probe, x, y);
                break;
            }
        }
    }
}

/// Performs a structure-only scan of a decoded SolidWorks binary stream.
#[must_use]
pub fn probe_drawing_binary(data: &[u8]) -> DrawingBinaryProbe {
    let mut probe = DrawingBinaryProbe {
        byte_size: u64::try_from(data.len()).unwrap_or(0),
        current_sketch_markers: count_markers(data, &SKETCH_MARKER),
        legacy_sketch_markers: count_markers(data, &LEGACY_SKETCH_MARKER),
        legacy_extended_sketch_markers: count_markers(data, &LEGACY_EXTENDED_SKETCH_MARKER),
        ..DrawingBinaryProbe::default()
    };

    probe_coordinates(data, &SKETCH_MARKER, &mut probe);
    probe_coordinates(data, &LEGACY_SKETCH_MARKER, &mut probe);
    probe_coordinates(data, &LEGACY_EXTENDED_SKETCH_MARKER, &mut probe);

    let min_len = CLASS_MARKER.len().saturating_add(2);
    if data.len() < min_len {
        return probe;
    }

    let mut offset = 0usize;
    let max_offset = data.len().saturating_sub(min_len);
    while offset <= max_offset {
        if data.get(offset..offset.saturating_add(CLASS_MARKER.len()))
            != Some(CLASS_MARKER.as_slice())
        {
            offset = offset.saturating_add(1);
            continue;
        }
        let length_offset = offset.saturating_add(CLASS_MARKER.len());
        let Some(length) = read_u16_le_at(data, length_offset) else {
            offset = offset.saturating_add(1);
            continue;
        };
        if length == 0 || length > MAX_CLASS_NAME_LENGTH {
            offset = offset.saturating_add(1);
            continue;
        }
        let name_offset = length_offset.saturating_add(2);
        let name_end = name_offset.saturating_add(usize::from(length));
        let Some(name_bytes) = data.get(name_offset..name_end) else {
            offset = offset.saturating_add(1);
            continue;
        };
        if !name_bytes.iter().copied().all(is_class_name_byte) {
            offset = offset.saturating_add(1);
            continue;
        }
        probe.classes.push(BinaryClassDeclaration {
            offset: u64::try_from(offset).unwrap_or(0),
            name: String::from_utf8_lossy(name_bytes).into_owned(),
        });
        offset = name_end;
    }
    probe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_class_declarations_and_sketch_coordinates() {
        let mut data = Vec::new();
        data.extend_from_slice(&CLASS_MARKER);
        data.extend_from_slice(&12u16.to_le_bytes());
        data.extend_from_slice(b"moDrawing_c_");

        let sketch_start = data.len();
        data.extend_from_slice(&SKETCH_MARKER);
        data.resize(sketch_start + 56, 0);
        data.extend_from_slice(&[0x1E, 0x00]);
        data.extend_from_slice(&0.125f64.to_le_bytes());
        data.extend_from_slice(&0.250f64.to_le_bytes());

        let probe = probe_drawing_binary(&data);
        assert_eq!(probe.classes.len(), 1);
        assert_eq!(probe.classes[0].name, "moDrawing_c_");
        assert_eq!(probe.current_sketch_markers, 1);
        assert_eq!(probe.coordinate_pair_candidates, 1);
        assert!(probe.has_coordinate_bounds);
        assert_eq!(probe.coordinate_min_x, 0.125);
        assert_eq!(probe.coordinate_min_y, 0.250);
    }
}
