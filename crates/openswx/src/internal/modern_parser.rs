//! Parser for the SolidWorks 2015+ modern chunk/stream container format.

use flate2::Crc;

use crate::container::{
    CacheCellInfo, ContainerInspection, DirectoryEntryInfo, StreamDecodeStatus, StreamInfo,
    UnknownMarkerInfo, UnknownRegion,
};
use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};
use crate::internal::decompressor::inflate_raw;
use crate::internal::rol_codec::{is_valid_stream_name, rol_decode};
use crate::internal::stream_store::StreamMap;

const HEADER_SIZE_FROM_MARKER: usize = 0x1A;
const MAX_NAME_SIZE: u32 = 512;
const MAX_COMPRESSED_SIZE: u32 = 64 * 1024 * 1024;
const DIRECTORY_HEADER_SIZE: usize = 40;
const DIRECTORY_TRAILER_SIZE: usize = 6;
const MARKER_PREFIX: [u8; 6] = [0x14, 0x00, 0x06, 0x00, 0x08, 0x00];
const MODERN_SEARCH_LIMIT: usize = 64;
const ZIP_OPC_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const OLE2_PREFIX: [u8; 4] = [0xD0, 0xCF, 0x11, 0xE0];

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    let tail = haystack.get(start..)?;
    let rel = tail.windows(needle.len()).position(|w| w == needle)?;
    start.checked_add(rel)
}

/// Returns `true` iff `data` begins with the ZIP/OPC magic `PK\x03\x04`.
pub(crate) fn is_zip_opc(data: &[u8]) -> bool {
    data.get(..4) == Some(ZIP_OPC_MAGIC.as_slice())
}

/// Returns `true` iff `data` looks like a modern SolidWorks 2015+ chunk container.
pub(crate) fn is_modern_swx(data: &[u8]) -> bool {
    if data.len() < 22 {
        return false;
    }
    if data.get(..4) == Some(OLE2_PREFIX.as_slice()) || is_zip_opc(data) {
        return false;
    }
    let limit = data.len().min(MODERN_SEARCH_LIMIT);
    let prefix = data.get(..limit).unwrap_or(&[]);
    find_subslice(prefix, &MARKER_PREFIX, 0).is_some()
}

fn try_cache_cell(data: &[u8], marker_pos: usize, key: u32) -> Option<CacheCellInfo> {
    let header_end = marker_pos.checked_add(HEADER_SIZE_FROM_MARKER)?;
    if header_end > data.len() {
        return None;
    }
    let two_l = read_u32_le_at(data, marker_pos.checked_add(0x0A)?)?;
    let half_l = read_u32_le_at(data, marker_pos.checked_add(0x0E)?)?;
    let logical_size = read_u32_le_at(data, marker_pos.checked_add(0x12)?)?;
    let name_size = read_u32_le_at(data, marker_pos.checked_add(0x16)?)?;

    if logical_size == 0
        || logical_size.checked_mul(2) != Some(two_l)
        || half_l != logical_size / 2
        || name_size == 0
        || name_size >= 500
    {
        return None;
    }

    let name_len = usize::try_from(name_size).ok()?;
    let name_end = header_end.checked_add(name_len)?;
    let name_bytes = data.get(header_end..name_end)?;
    let name = rol_decode(name_bytes, key);
    if !is_valid_stream_name(&name) {
        return None;
    }

    Some(CacheCellInfo {
        marker_offset: u64::try_from(marker_pos).ok()?,
        record_size: u64::try_from(HEADER_SIZE_FROM_MARKER.checked_add(name_len)?).ok()?,
        type_id: read_u32_le_at(data, marker_pos.checked_add(0x06)?)?,
        logical_size,
        name,
    })
}

fn try_directory_entry(data: &[u8], marker_pos: usize, key: u32) -> Option<DirectoryEntryInfo> {
    let name_start = marker_pos.checked_add(DIRECTORY_HEADER_SIZE)?;
    if name_start > data.len() {
        return None;
    }
    if read_u32_le_at(data, marker_pos.checked_add(0x0A)?)? != 0
        || read_u32_le_at(data, marker_pos.checked_add(0x12)?)? != 0
    {
        return None;
    }

    let name_size = read_u32_le_at(data, marker_pos.checked_add(0x16)?)?;
    if name_size == 0 || name_size >= 500 {
        return None;
    }
    let name_len = usize::try_from(name_size).ok()?;
    let name_end = name_start.checked_add(name_len)?;
    let record_end = name_end.checked_add(DIRECTORY_TRAILER_SIZE)?;
    let name_bytes = data.get(name_start..name_end)?;
    let name = rol_decode(name_bytes, key);
    if !is_valid_stream_name(&name) {
        return None;
    }

    let desc_start = marker_pos.checked_add(HEADER_SIZE_FROM_MARKER)?;
    let desc_end = desc_start.checked_add(14)?;
    let descriptor: [u8; 14] = data.get(desc_start..desc_end)?.try_into().ok()?;
    let trailer: [u8; 6] = data.get(name_end..record_end)?.try_into().ok()?;

    Some(DirectoryEntryInfo {
        marker_offset: u64::try_from(marker_pos).ok()?,
        record_size: u64::try_from(record_end.checked_sub(marker_pos)?).ok()?,
        type_id: read_u32_le_at(data, marker_pos.checked_add(0x06)?)?,
        stored_size: read_u32_le_at(data, marker_pos.checked_add(0x0E)?)?,
        name,
        descriptor,
        trailer,
    })
}

fn classify_index_record(
    data: &[u8],
    marker_pos: usize,
    key: u32,
    inspection: &mut Option<&mut ContainerInspection>,
) -> bool {
    if let Some(cell) = try_cache_cell(data, marker_pos, key) {
        if let Some(insp) = inspection.as_deref_mut() {
            insp.cache_cells.push(cell);
        }
        return true;
    }
    if let Some(entry) = try_directory_entry(data, marker_pos, key) {
        if let Some(insp) = inspection.as_deref_mut() {
            insp.directory_entries.push(entry);
        }
        return true;
    }
    false
}

fn record_unknown(
    inspection: &mut Option<&mut ContainerInspection>,
    marker_pos: usize,
    type_id: u32,
    status: StreamDecodeStatus,
    candidate_name: String,
) {
    if let Some(insp) = inspection.as_deref_mut() {
        insp.unknown_markers.push(UnknownMarkerInfo {
            marker_offset: u64::try_from(marker_pos).unwrap_or(0),
            type_id,
            inline_decode_status: status,
            candidate_name,
        });
    }
}

fn build_coverage(file_size: usize, inspection: &mut ContainerInspection) {
    let file_size_u64 = u64::try_from(file_size).unwrap_or(0);
    inspection.file_size = file_size_u64;

    let mut ranges: Vec<(u64, u64)> = Vec::new();
    ranges.push((0, file_size_u64.min(8)));
    for s in &inspection.streams {
        ranges.push((
            s.marker_offset,
            s.marker_offset.saturating_add(s.record_size),
        ));
    }
    for c in &inspection.cache_cells {
        ranges.push((
            c.marker_offset,
            c.marker_offset.saturating_add(c.record_size),
        ));
    }
    for e in &inspection.directory_entries {
        ranges.push((
            e.marker_offset,
            e.marker_offset.saturating_add(e.record_size),
        ));
    }
    let marker_len = u64::try_from(MARKER_PREFIX.len()).unwrap_or(6);
    for m in &inspection.unknown_markers {
        ranges.push((
            m.marker_offset,
            file_size_u64.min(m.marker_offset.saturating_add(marker_len)),
        ));
    }

    ranges.sort_unstable();
    let mut covered_end = 0u64;
    for (raw_start, raw_end) in ranges {
        let start = raw_start.min(file_size_u64);
        let end = raw_end.min(file_size_u64);
        if start > covered_end {
            inspection.unknown_regions.push(UnknownRegion {
                offset: covered_end,
                size: start.saturating_sub(covered_end),
            });
        }
        if end > covered_end {
            covered_end = end;
        }
    }
    if covered_end < file_size_u64 {
        inspection.unknown_regions.push(UnknownRegion {
            offset: covered_end,
            size: file_size_u64.saturating_sub(covered_end),
        });
    }
    inspection.unknown_bytes = inspection
        .unknown_regions
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.size));
    inspection.claimed_bytes = inspection
        .file_size
        .saturating_sub(inspection.unknown_bytes);
}

fn crc32_of(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

struct ChunkHeader {
    type_id: u32,
    expected_crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    encoded_name_size: u32,
    name_end: usize,
    name: String,
}

fn fail_or_classify(
    data: &[u8],
    marker_pos: usize,
    key: u32,
    type_id: u32,
    status: StreamDecodeStatus,
    name: String,
    inspection: &mut Option<&mut ContainerInspection>,
) {
    if !classify_index_record(data, marker_pos, key, inspection) {
        record_unknown(inspection, marker_pos, type_id, status, name);
    }
}

fn decode_chunk_name(
    data: &[u8],
    marker_pos: usize,
    name_start: usize,
    encoded_name_size: u32,
    key: u32,
    type_id: u32,
    inspection: &mut Option<&mut ContainerInspection>,
) -> Option<(usize, String)> {
    let name_end = usize::try_from(encoded_name_size)
        .ok()
        .and_then(|n| name_start.checked_add(n));
    let Some(name_bytes) = name_end.and_then(|end| data.get(name_start..end)) else {
        record_unknown(
            inspection,
            marker_pos,
            type_id,
            StreamDecodeStatus::TruncatedName,
            String::new(),
        );
        return None;
    };
    let name = rol_decode(name_bytes, key);
    if !is_valid_stream_name(&name) {
        fail_or_classify(
            data,
            marker_pos,
            key,
            type_id,
            StreamDecodeStatus::InvalidName,
            name,
            inspection,
        );
        return None;
    }
    Some((name_end.unwrap_or(data.len()), name))
}

fn read_chunk_header(
    data: &[u8],
    marker_pos: usize,
    key: u32,
    inspection: &mut Option<&mut ContainerInspection>,
) -> Option<ChunkHeader> {
    let type_id = marker_pos
        .checked_add(0x06)
        .and_then(|off| read_u32_le_at(data, off))
        .unwrap_or(0);
    let Some(name_start) = marker_pos
        .checked_add(HEADER_SIZE_FROM_MARKER)
        .filter(|&s| s <= data.len())
    else {
        record_unknown(
            inspection,
            marker_pos,
            type_id,
            StreamDecodeStatus::TruncatedHeader,
            String::new(),
        );
        return None;
    };

    let expected_crc32 = read_u32_le_at(data, marker_pos.saturating_add(0x0A)).unwrap_or(0);
    let compressed_size = read_u32_le_at(data, marker_pos.saturating_add(0x0E)).unwrap_or(0);
    let uncompressed_size = read_u32_le_at(data, marker_pos.saturating_add(0x12)).unwrap_or(0);
    let encoded_name_size = read_u32_le_at(data, marker_pos.saturating_add(0x16)).unwrap_or(0);

    let limit_err = if encoded_name_size > MAX_NAME_SIZE {
        Some(StreamDecodeStatus::NameTooLarge)
    } else if compressed_size > MAX_COMPRESSED_SIZE {
        Some(StreamDecodeStatus::CompressedSizeTooLarge)
    } else {
        None
    };
    if let Some(status) = limit_err {
        fail_or_classify(
            data,
            marker_pos,
            key,
            type_id,
            status,
            String::new(),
            inspection,
        );
        return None;
    }
    let (name_end, name) = decode_chunk_name(
        data,
        marker_pos,
        name_start,
        encoded_name_size,
        key,
        type_id,
        inspection,
    )?;

    Some(ChunkHeader {
        type_id,
        expected_crc32,
        compressed_size,
        uncompressed_size,
        encoded_name_size,
        name_end,
        name,
    })
}

fn build_stream_info(
    hdr: &ChunkHeader,
    marker_pos: usize,
    data_end: usize,
    decoded_size: u64,
    duplicate_name: bool,
) -> StreamInfo {
    StreamInfo {
        marker_offset: u64::try_from(marker_pos).unwrap_or(0),
        record_size: u64::try_from(data_end.saturating_sub(marker_pos)).unwrap_or(0),
        type_id: hdr.type_id,
        expected_crc32: hdr.expected_crc32,
        compressed_size: hdr.compressed_size,
        uncompressed_size: hdr.uncompressed_size,
        encoded_name_size: hdr.encoded_name_size,
        decoded_size,
        name: hdr.name.clone(),
        status: if decoded_size == 0 {
            StreamDecodeStatus::Empty
        } else {
            StreamDecodeStatus::Decoded
        },
        size_matches: true,
        crc_matches: true,
        duplicate_name,
        selected_as_primary: !duplicate_name,
        decoded_data: Vec::new(),
    }
}

fn parse_chunk_at(
    data: &[u8],
    marker_pos: usize,
    key: u32,
    streams: &mut StreamMap,
    inspection: &mut Option<&mut ContainerInspection>,
) -> usize {
    let fallback_next = marker_pos.saturating_add(MARKER_PREFIX.len());
    let Some(hdr) = read_chunk_header(data, marker_pos, key, inspection) else {
        return fallback_next;
    };

    let data_end = usize::try_from(hdr.compressed_size)
        .ok()
        .and_then(|n| hdr.name_end.checked_add(n));
    let Some(payload_bytes) = data_end.and_then(|end| data.get(hdr.name_end..end)) else {
        if !classify_index_record(data, marker_pos, key, inspection) {
            record_unknown(
                inspection,
                marker_pos,
                hdr.type_id,
                StreamDecodeStatus::TruncatedPayload,
                hdr.name,
            );
        }
        return fallback_next;
    };

    let Some(decompressed) = inflate_raw(payload_bytes) else {
        if !classify_index_record(data, marker_pos, key, inspection) {
            record_unknown(
                inspection,
                marker_pos,
                hdr.type_id,
                StreamDecodeStatus::DecompressionFailed,
                hdr.name,
            );
        }
        return fallback_next;
    };

    let decoded_size = u64::try_from(decompressed.len()).unwrap_or(0);
    let size_matches = decoded_size == u64::from(hdr.uncompressed_size);
    let crc_matches = crc32_of(&decompressed) == hdr.expected_crc32;
    if !size_matches || !crc_matches {
        let status = if !size_matches {
            StreamDecodeStatus::UncompressedSizeMismatch
        } else {
            StreamDecodeStatus::CrcMismatch
        };
        if !classify_index_record(data, marker_pos, key, inspection) {
            record_unknown(inspection, marker_pos, hdr.type_id, status, hdr.name);
        }
        return fallback_next;
    }

    let end_pos = data_end.unwrap_or(fallback_next);
    let duplicate_name = streams.contains_key(&hdr.name);
    let mut info = build_stream_info(&hdr, marker_pos, end_pos, decoded_size, duplicate_name);
    if !duplicate_name {
        streams.insert(hdr.name, decompressed);
    } else if inspection.is_some() {
        info.decoded_data = decompressed;
    }
    if let Some(insp) = inspection.as_deref_mut() {
        insp.streams.push(info);
    }
    end_pos
}

/// Parses a modern-format SolidWorks container into `streams` and optional `inspection`.
pub(crate) fn parse_modern_format(
    data: &[u8],
    streams: &mut StreamMap,
    mut inspection: Option<&mut ContainerInspection>,
) -> bool {
    let Some(&key_byte) = data.get(7) else {
        return false;
    };
    let key = u32::from(key_byte);

    let mut search_pos = 0usize;
    while let Some(marker_pos) = find_subslice(data, &MARKER_PREFIX, search_pos) {
        search_pos = parse_chunk_at(data, marker_pos, key, streams, &mut inspection);
    }

    if let Some(insp) = inspection {
        build_coverage(data.len(), insp);
    }
    true
}

/// Fast-path parser for [`crate::SwxDocument`]: uses the ZIP Central Directory to
/// decompress only metadata/preview/reference streams, skipping heavy geometry
/// payloads (`Partition`, `DisplayLists`, `ResolvedFeatures`, `VBLists`, etc.).
///
/// Non-metadata stream names needed for discovery (`_MO_VERSION_*`, `Config-N-*`,
/// `VirtualComp-*`) are registered with empty payloads without decompression.
/// Falls back to [`parse_modern_format`] if no valid Central Directory is found.
pub(crate) fn parse_modern_metadata_only(data: &[u8], streams: &mut StreamMap) -> bool {
    let Some(&key_byte) = data.get(7) else {
        return false;
    };
    let key = u32::from(key_byte);
    if try_parse_via_central_directory(data, key, streams) {
        return true;
    }
    parse_modern_format(data, streams, None)
}

fn should_inflate_for_metadata(name: &str) -> bool {
    name.starts_with("docProps/")
        || name.starts_with("swXmlContents/")
        || name.starts_with("SheetPreviews/")
        || name.starts_with("Images/Sheet_")
        || name.starts_with("Preview")
        || name.ends_with("-PreviewPNG")
        || name.ends_with("-Header")
        || name.ends_with("-ModelHeader")
        || matches!(
            name,
            "Header2"
                | "Contents/Header"
                | "Contents/ModelHeader"
                | "Contents/CMgrHdr2"
                | "Contents/CMgrHdr"
                | "SwDocMgrTempStorage/ReplaceRef"
        )
}

fn should_register_name_only(name: &str) -> bool {
    name.starts_with("_MO_VERSION_")
        || name.starts_with("Contents/Config-")
        || name.starts_with("Contents/VirtualComp-")
        || name.starts_with("VirtualComp-")
}

fn try_parse_via_central_directory(data: &[u8], key: u32, streams: &mut StreamMap) -> bool {
    const OUTER_LEN: usize = 8;
    const EOCD_LEN: usize = 22;
    let Some(max_root) = data.len().checked_sub(EOCD_LEN) else {
        return false;
    };
    for root in (OUTER_LEN..=max_root).rev() {
        if let Some((cd_start, cd_end, count)) = match_eocd_at(data, root)
            && read_metadata_from_cd(data, cd_start, cd_end, count, key, streams)
        {
            return true;
        }
    }
    false
}

fn match_eocd_at(data: &[u8], root: usize) -> Option<(usize, usize, usize)> {
    const OUTER_LEN: usize = 8;
    if read_u32_le_at(data, root.checked_add(4)?)? != 0 {
        return None;
    }
    let count = read_u16_le_at(data, root.checked_add(8)?)?;
    if count == 0 || read_u16_le_at(data, root.checked_add(10)?)? != count {
        return None;
    }
    if read_u16_le_at(data, root.checked_add(20)?)? != 0 {
        return None;
    }
    let cd_size = usize::try_from(read_u32_le_at(data, root.checked_add(12)?)?).ok()?;
    let cd_rel = usize::try_from(read_u32_le_at(data, root.checked_add(16)?)?).ok()?;
    let cd_start = OUTER_LEN.checked_add(cd_rel)?;
    if cd_start.checked_add(cd_size)? != root {
        return None;
    }
    Some((cd_start, root, usize::from(count)))
}

fn scan_cd_entries(
    data: &[u8],
    cd_start: usize,
    cd_end: usize,
    count: usize,
    key: u32,
) -> Option<Vec<(String, usize)>> {
    const CENTRAL_FIXED_LEN: usize = 46;
    const OUTER_LEN: usize = 8;
    let mut pos = cd_start;
    let mut entries = Vec::with_capacity(count);

    for _ in 0..count {
        let fixed_end = pos.checked_add(CENTRAL_FIXED_LEN)?;
        if fixed_end > cd_end
            || data.get(pos.checked_add(6)?..pos.checked_add(12)?) != Some(MARKER_PREFIX.as_slice())
        {
            return None;
        }
        let name_len = usize::from(read_u16_le_at(data, pos.checked_add(28)?)?);
        let extra_len = usize::from(read_u16_le_at(data, pos.checked_add(30)?)?);
        let comment_len = usize::from(read_u16_le_at(data, pos.checked_add(32)?)?);
        let local_rel = usize::try_from(read_u32_le_at(data, pos.checked_add(42)?)?).ok()?;
        let name_end = fixed_end.checked_add(name_len)?;
        let name = rol_decode(data.get(fixed_end..name_end)?, key);
        if !is_valid_stream_name(&name) {
            return None;
        }
        let local_marker = OUTER_LEN.checked_add(local_rel)?.checked_add(4)?;
        entries.push((name, local_marker));
        pos = name_end.checked_add(extra_len)?.checked_add(comment_len)?;
    }
    if pos > cd_end {
        return None;
    }
    Some(entries)
}

fn find_cd_entries(data: &[u8]) -> Option<(u32, Vec<(String, usize)>)> {
    if data.len() < 30 {
        return None;
    }
    let key = u32::from(*data.get(7)?);
    let max_root = data.len().saturating_sub(22);
    for root in (8..=max_root).rev() {
        if let Some((cd_start, cd_end, count)) = match_eocd_at(data, root)
            && let Some(entries) = scan_cd_entries(data, cd_start, cd_end, count, key)
        {
            return Some((key, entries));
        }
    }
    None
}

fn read_metadata_from_cd(
    data: &[u8],
    cd_start: usize,
    cd_end: usize,
    count: usize,
    key: u32,
    streams: &mut StreamMap,
) -> bool {
    let Some(entries) = scan_cd_entries(data, cd_start, cd_end, count, key) else {
        return false;
    };
    for (name, local_marker) in entries {
        if should_inflate_for_metadata(&name) {
            let mut none_insp = None;
            // Next-offset return value is unused because CD entries supply exact local offsets.
            let _ = parse_chunk_at(data, local_marker, key, streams, &mut none_insp);
        } else if should_register_name_only(&name) {
            streams.entry(name).or_default();
        }
    }
    !streams.is_empty()
}

/// Lists all stream names in a modern SolidWorks 2015+ file without inflating payloads.
pub(crate) fn list_modern_stream_names(data: &[u8]) -> Option<Vec<String>> {
    if let Some((_, entries)) = find_cd_entries(data) {
        return Some(entries.into_iter().map(|(name, _)| name).collect());
    }
    let mut streams = StreamMap::new();
    if parse_modern_format(data, &mut streams, None) {
        return Some(streams.into_keys().collect());
    }
    None
}

/// Reads and inflates a single named stream from a modern SolidWorks 2015+ file on demand.
pub(crate) fn read_single_modern_stream(data: &[u8], target_name: &str) -> Option<Vec<u8>> {
    if let Some((key, entries)) = find_cd_entries(data) {
        for (name, local_marker) in entries {
            if name == target_name {
                let mut streams = StreamMap::new();
                let mut none_insp = None;
                // Next-offset return value is unused; presence is checked via `streams.remove`.
                let _ = parse_chunk_at(data, local_marker, key, &mut streams, &mut none_insp);
                return streams.remove(target_name);
            }
        }
        return None;
    }
    let mut streams = StreamMap::new();
    if parse_modern_format(data, &mut streams, None) {
        return streams.remove(target_name);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    use super::*;
    use crate::internal::rol_codec::rol_byte;

    fn build_modern_file(key: u8, chunks: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = vec![0x41, 0x42, 0x43, 0x44, 0, 0, 0, key, 0, 0, 0, 0, 0];
        let inv_shift = (8u32.saturating_sub(u32::from(key & 7))) & 7;
        for (name, payload) in chunks {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            let compressed = enc.finish().unwrap();
            let crc = crc32_of(payload);

            out.extend_from_slice(&MARKER_PREFIX);
            out.extend_from_slice(&1u32.to_le_bytes()); // type_id
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&u32::try_from(compressed.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&u32::try_from(name.len()).unwrap().to_le_bytes());
            for &b in name.as_bytes() {
                out.push(rol_byte(b, inv_shift));
            }
            out.extend_from_slice(&compressed);
        }
        out
    }

    #[test]
    fn parses_modern_chunks_and_tracks_duplicates() {
        let file = build_modern_file(
            3,
            &[
                ("docProps/custom.xml", b"<root/>"),
                ("docProps/custom.xml", b"<older/>"),
            ],
        );
        assert!(is_modern_swx(&file));
        assert!(!is_zip_opc(&file));

        let mut streams = StreamMap::new();
        let mut inspection = ContainerInspection::default();
        assert!(parse_modern_format(
            &file,
            &mut streams,
            Some(&mut inspection)
        ));

        assert_eq!(
            streams.get("docProps/custom.xml").map(Vec::as_slice),
            Some(b"<root/>".as_slice())
        );
        assert_eq!(inspection.streams.len(), 2);
        assert!(inspection.streams[0].selected_as_primary);
        assert!(!inspection.streams[0].duplicate_name);
        assert!(!inspection.streams[1].selected_as_primary);
        assert!(inspection.streams[1].duplicate_name);
        assert_eq!(inspection.streams[1].decoded_data, b"<older/>");
    }
}
