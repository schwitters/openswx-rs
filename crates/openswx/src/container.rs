//! Low-level inspection of modern SolidWorks (2015+) container files and
//! extraction of embedded Parasolid streams.

use std::path::Path;

use crate::error::{Error, Result};
use crate::internal::byte_reader::read_u32_le_at;
use crate::internal::decompressor::{MAX_INFLATED_SIZE, inflate_zlib};
use crate::internal::modern_parser::{is_modern_swx, is_zip_opc, parse_modern_format};
use crate::internal::ole2_parser::{is_ole2, parse_ole2_format};
use crate::internal::stream_store::StreamMap;

const PARASOLID_WRAPPER_MARKER: [u8; 16] = [
    0x23, 0x1D, 0xD5, 0x71, 0xDA, 0x81, 0x48, 0xA2, 0xA8, 0x58, 0x98, 0xB2, 0x1B, 0x89, 0xEF, 0x99,
];
const WRAPPER_HEADER_SIZE: usize = 16 + 8;

/// Supported SolidWorks container kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ContainerKind {
    /// SolidWorks 2015+ modern chunk/stream container.
    #[default]
    Modern,
    /// Legacy pre-2015 OLE2/CFB compound document container.
    Ole2,
}

/// Decode status of an inline stream chunk inside a modern container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StreamDecodeStatus {
    /// Successfully decompressed with matching size and CRC32.
    Decoded,
    /// Successfully decoded empty stream.
    Empty,
    /// Chunk header truncated before end of file.
    #[default]
    TruncatedHeader,
    /// Encoded stream name length exceeded sanity limit.
    NameTooLarge,
    /// Compressed payload length exceeded sanity limit.
    CompressedSizeTooLarge,
    /// Stream name truncated before end of file.
    TruncatedName,
    /// Decoded stream name contained non-printable or non-ASCII bytes.
    InvalidName,
    /// Compressed payload truncated before end of file.
    TruncatedPayload,
    /// Raw-deflate decompression failed.
    DecompressionFailed,
    /// Decompressed byte length did not match header `uncompressed_size`.
    UncompressedSizeMismatch,
    /// Decompressed CRC32 did not match header `expected_crc32`.
    CrcMismatch,
}

impl StreamDecodeStatus {
    /// Returns the canonical snake_case string name matching `openswx::ToString`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Decoded => "decoded",
            Self::Empty => "empty",
            Self::TruncatedHeader => "truncated_header",
            Self::NameTooLarge => "name_too_large",
            Self::CompressedSizeTooLarge => "compressed_size_too_large",
            Self::TruncatedName => "truncated_name",
            Self::InvalidName => "invalid_name",
            Self::TruncatedPayload => "truncated_payload",
            Self::DecompressionFailed => "decompression_failed",
            Self::UncompressedSizeMismatch => "uncompressed_size_mismatch",
            Self::CrcMismatch => "crc_mismatch",
        }
    }
}

/// Metadata and decoded payload for one inline stream chunk.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamInfo {
    /// File offset of the 6-byte chunk marker.
    pub marker_offset: u64,
    /// Total byte span of the record including header, name, and compressed payload.
    pub record_size: u64,
    /// Chunk type identifier.
    pub type_id: u32,
    /// Expected CRC32 of the uncompressed payload.
    pub expected_crc32: u32,
    /// Compressed byte count stored in the chunk header.
    pub compressed_size: u32,
    /// Uncompressed byte count stored in the chunk header.
    pub uncompressed_size: u32,
    /// Encoded stream name length in bytes.
    pub encoded_name_size: u32,
    /// Actual decompressed byte count.
    pub decoded_size: u64,
    /// Decoded stream name.
    pub name: String,
    /// Decode outcome.
    pub status: StreamDecodeStatus,
    /// Whether `decoded_size == uncompressed_size`.
    pub size_matches: bool,
    /// Whether computed CRC32 matched `expected_crc32`.
    pub crc_matches: bool,
    /// Whether an earlier chunk already used the same stream name.
    pub duplicate_name: bool,
    /// Whether this chunk was selected as the primary active stream.
    pub selected_as_primary: bool,
    /// Decompressed stream bytes.
    pub decoded_data: Vec<u8>,
}

/// Metadata for a cache-cell index record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CacheCellInfo {
    /// File offset of the 6-byte marker.
    pub marker_offset: u64,
    /// Total byte span of the cache-cell record.
    pub record_size: u64,
    /// Record type identifier.
    pub type_id: u32,
    /// Logical size stored in the record.
    pub logical_size: u32,
    /// Decoded stream name.
    pub name: String,
}

/// Metadata for a directory entry record.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirectoryEntryInfo {
    /// File offset of the 6-byte marker.
    pub marker_offset: u64,
    /// Total byte span of the directory entry record.
    pub record_size: u64,
    /// Record type identifier.
    pub type_id: u32,
    /// Stored size field.
    pub stored_size: u32,
    /// Decoded stream name.
    pub name: String,
    /// 14-byte descriptor slice.
    pub descriptor: [u8; 14],
    /// 6-byte trailer slice.
    pub trailer: [u8; 6],
}

/// Diagnostic record for an unrecognised or failed chunk marker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UnknownMarkerInfo {
    /// File offset of the 6-byte marker.
    pub marker_offset: u64,
    /// Type identifier following the marker.
    pub type_id: u32,
    /// Inline decode failure reason.
    pub inline_decode_status: StreamDecodeStatus,
    /// Candidate stream name if name decoding succeeded.
    pub candidate_name: String,
}

/// Contiguous byte range not claimed by any parsed container record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UnknownRegion {
    /// Start byte offset in the file.
    pub offset: u64,
    /// Length in bytes.
    pub size: u64,
}

/// Full structural inspection of a modern SolidWorks container.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContainerInspection {
    /// Detected container kind.
    pub kind: ContainerKind,
    /// Total file size in bytes.
    pub file_size: u64,
    /// Bytes covered by recognised container records.
    pub claimed_bytes: u64,
    /// Bytes not covered by any recognised container record.
    pub unknown_bytes: u64,
    /// All decoded inline stream chunks.
    pub streams: Vec<StreamInfo>,
    /// All recognised cache-cell records.
    pub cache_cells: Vec<CacheCellInfo>,
    /// All recognised directory entry records.
    pub directory_entries: Vec<DirectoryEntryInfo>,
    /// All unrecognised or damaged markers.
    pub unknown_markers: Vec<UnknownMarkerInfo>,
    /// All unclaimed byte ranges.
    pub unknown_regions: Vec<UnknownRegion>,
}

/// One compressed frame within an embedded Parasolid wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParasolidFrame {
    /// Offset of the two `u32` size fields within the decoded source stream.
    pub header_offset: u64,
    /// Uncompressed frame size in bytes.
    pub uncompressed_size: u32,
    /// Compressed frame size in bytes.
    pub compressed_size: u32,
}

/// An embedded Parasolid stream extracted from a decoded SolidWorks stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbeddedParasolidStream {
    /// Offset of the 16-byte wrapper marker within the decoded stream.
    pub marker_offset: u64,
    /// Sum of uncompressed frame sizes.
    pub uncompressed_size: u64,
    /// Sum of compressed frame sizes.
    pub compressed_size: u64,
    /// Concatenated inflated bytes of all frames.
    pub data: Vec<u8>,
    /// Individual compressed frames.
    pub frames: Vec<ParasolidFrame>,
    /// Offset of the leading section length word when framed as a chained section.
    pub section_offset: Option<u64>,
    /// Complete section or standalone wrapper size in bytes.
    pub stored_size: u64,
}

/// One extracted Parasolid payload along with container provenance.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParasolidPayload {
    /// Source stream name inside the container.
    pub source_stream: String,
    /// Container marker offset of the source stream chunk.
    pub container_marker_offset: u64,
    /// Numeric stream slot extracted from `Config-N-*` stream names.
    pub configuration_index: Option<u32>,
    /// Whether the source stream ends with `-GhostPartition`.
    pub ghost_partition: bool,
    /// Inflated embedded Parasolid stream (`PS\0\0` payload bytes).
    pub payload: EmbeddedParasolidStream,
}

/// Diagnostic issue encountered while extracting Parasolid payloads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParasolidExtractionIssue {
    /// Source stream name.
    pub source_stream: String,
    /// Wrapper offset within the decoded stream, or `None` for container-level failures.
    pub marker_offset: Option<u64>,
    /// Machine-readable issue code.
    pub message: String,
}

/// Aggregate result of extracting Parasolid payloads from a [`ContainerInspection`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParasolidExtraction {
    /// Number of active primary streams scanned.
    pub inspected_stream_count: u64,
    /// Number of 16-byte wrapper markers encountered.
    pub wrapper_count: u64,
    /// Number of valid wrappers whose payload did not start with `PS\0\0`.
    pub non_parasolid_block_count: u64,
    /// Extracted Parasolid payloads.
    pub payloads: Vec<ParasolidPayload>,
    /// Diagnostic issues encountered during extraction.
    pub issues: Vec<ParasolidExtractionIssue>,
}

/// Inspects a modern SolidWorks container from raw file bytes.
///
/// # Errors
/// Returns [`Error::UnsupportedFormat`] for OLE2/CFB or ZIP/OPC files, and
/// [`Error::InvalidFormat`] for empty, unrecognised, or corrupt files.
pub fn inspect_container_bytes(bytes: &[u8]) -> Result<ContainerInspection> {
    if bytes.is_empty() {
        return Err(Error::InvalidFormat {
            reason: "input container is empty".to_owned(),
        });
    }
    if is_ole2(bytes) {
        return inspect_ole2_bytes(bytes);
    }
    if is_zip_opc(bytes) {
        return Err(Error::UnsupportedFormat {
            reason: "ZIP/OPC (3DExperience) format is not supported".to_owned(),
        });
    }
    if !is_modern_swx(bytes) {
        return Err(Error::InvalidFormat {
            reason: "unrecognised SolidWorks container format".to_owned(),
        });
    }

    let mut inspection = ContainerInspection::default();
    let mut streams = StreamMap::new();
    if !parse_modern_format(bytes, &mut streams, Some(&mut inspection)) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse modern SolidWorks container".to_owned(),
        });
    }
    for info in &mut inspection.streams {
        if !info.selected_as_primary {
            continue;
        }
        if let Some(data) = streams.remove(&info.name) {
            info.decoded_data = data;
        }
    }
    Ok(inspection)
}

fn inspect_ole2_bytes(bytes: &[u8]) -> Result<ContainerInspection> {
    let mut streams = StreamMap::new();
    if !parse_ole2_format(bytes, &mut streams) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
        });
    }
    let file_size = u64::try_from(bytes.len()).unwrap_or(0);
    let mut entries: Vec<(String, Vec<u8>)> = streams.into_iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    let stream_infos = entries
        .into_iter()
        .map(|(name, decoded_data)| {
            let decoded_size = u64::try_from(decoded_data.len()).unwrap_or(0);
            let uncompressed_size = u32::try_from(decoded_data.len()).unwrap_or(u32::MAX);
            StreamInfo {
                decoded_size,
                uncompressed_size,
                name,
                status: if decoded_size == 0 {
                    StreamDecodeStatus::Empty
                } else {
                    StreamDecodeStatus::Decoded
                },
                size_matches: true,
                crc_matches: true,
                selected_as_primary: true,
                decoded_data,
                ..StreamInfo::default()
            }
        })
        .collect();

    Ok(ContainerInspection {
        kind: ContainerKind::Ole2,
        file_size,
        claimed_bytes: file_size,
        unknown_bytes: 0,
        streams: stream_infos,
        ..ContainerInspection::default()
    })
}

/// Inspects a SolidWorks container file (modern 2015+ or legacy pre-2015 OLE2/CFB)
/// on disk without interpreting its document metadata.
///
/// # Errors
/// Returns [`Error::Io`] if the file cannot be read, [`Error::UnsupportedFormat`]
/// for ZIP/OPC (3DExperience) files, or [`Error::InvalidFormat`] if the file is
/// empty or unrecognised.
pub fn inspect_container(path: impl AsRef<Path>) -> Result<ContainerInspection> {
    let path = path.as_ref();
    let data = std::fs::read(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    inspect_container_bytes(&data)
}

fn find_wrapper_marker(data: &[u8], start: usize) -> Option<usize> {
    let tail = data.get(start..)?;
    let rel = tail
        .windows(PARASOLID_WRAPPER_MARKER.len())
        .position(|w| w == PARASOLID_WRAPPER_MARKER)?;
    start.checked_add(rel)
}

struct ScanContext<'a> {
    issues: Option<&'a mut Vec<ParasolidExtractionIssue>>,
    source_stream: &'a str,
    wrapper_count: Option<&'a mut u64>,
    non_parasolid_block_count: Option<&'a mut u64>,
}

impl ScanContext<'_> {
    fn push_issue(&mut self, offset: usize, message: &str) {
        if let Some(issues) = self.issues.as_deref_mut() {
            issues.push(ParasolidExtractionIssue {
                source_stream: self.source_stream.to_owned(),
                marker_offset: u64::try_from(offset).ok(),
                message: message.to_owned(),
            });
        }
    }
}

fn decode_wrapper_frames(
    decoded_stream: &[u8],
    offset: usize,
    section_end: usize,
    chained: bool,
    stream: &mut EmbeddedParasolidStream,
    ctx: &mut ScanContext<'_>,
) -> Option<usize> {
    let mut frame_at = offset.checked_add(PARASOLID_WRAPPER_MARKER.len())?;
    while frame_at < section_end {
        let remaining = decoded_stream.get(frame_at..section_end)?;
        if chained && remaining.iter().all(|&b| b == 0) {
            return Some(section_end);
        }
        if remaining.len() < 8 {
            ctx.push_issue(offset, "truncated_frame_header");
            return None;
        }
        let uncompressed_size = read_u32_le_at(decoded_stream, frame_at)?;
        let compressed_size = read_u32_le_at(decoded_stream, frame_at.checked_add(4)?)?;
        let payload_offset = frame_at.checked_add(8)?;
        if compressed_size == 0 || uncompressed_size == 0 {
            ctx.push_issue(offset, "empty_frame");
            return None;
        }
        let csz = usize::try_from(compressed_size).ok()?;
        let usz = usize::try_from(uncompressed_size).ok()?;
        if csz > section_end.saturating_sub(payload_offset) {
            ctx.push_issue(offset, "truncated_wrapper_payload");
            return None;
        }
        if usz > MAX_INFLATED_SIZE.saturating_sub(stream.data.len()) {
            ctx.push_issue(offset, "stream_size_limit");
            return None;
        }
        let compressed = decoded_stream.get(payload_offset..payload_offset.checked_add(csz)?)?;
        let Some(inflated) = inflate_zlib(compressed, usz) else {
            ctx.push_issue(offset, "decompression_failed_or_size_limit");
            return None;
        };
        if inflated.consumed_size != csz {
            ctx.push_issue(offset, "compressed_size_mismatch");
            return None;
        }
        if inflated.data.len() != usz {
            ctx.push_issue(offset, "uncompressed_size_mismatch");
            return None;
        }
        stream.frames.push(ParasolidFrame {
            header_offset: u64::try_from(frame_at).unwrap_or(0),
            uncompressed_size,
            compressed_size,
        });
        stream.uncompressed_size = stream
            .uncompressed_size
            .saturating_add(u64::from(uncompressed_size));
        stream.compressed_size = stream
            .compressed_size
            .saturating_add(u64::from(compressed_size));
        stream.data.extend_from_slice(&inflated.data);
        frame_at = payload_offset.checked_add(csz)?;
        if !chained {
            break;
        }
    }
    Some(frame_at)
}

fn resolve_chain_section(
    decoded_stream: &[u8],
    offset: usize,
    ctx: &mut ScanContext<'_>,
) -> Option<(usize, bool)> {
    if offset < 4 {
        return Some((decoded_stream.len(), false));
    }
    let Some(raw_len) = read_u32_le_at(decoded_stream, offset.saturating_sub(4)) else {
        return Some((decoded_stream.len(), false));
    };
    let Ok(chain_len) = usize::try_from(raw_len) else {
        return Some((decoded_stream.len(), false));
    };
    let tail_len = decoded_stream.len().saturating_sub(offset);
    if chain_len >= WRAPPER_HEADER_SIZE && (chain_len <= tail_len || offset == 4) {
        if chain_len > tail_len {
            ctx.push_issue(offset, "truncated_chain_section");
            return None;
        }
        return Some((offset.saturating_add(chain_len), true));
    }
    Some((decoded_stream.len(), false))
}

fn scan_parasolid_blocks(
    decoded_stream: &[u8],
    ctx: &mut ScanContext<'_>,
) -> Vec<EmbeddedParasolidStream> {
    let mut result = Vec::new();
    let mut cursor = 0usize;

    while let Some(offset) = find_wrapper_marker(decoded_stream, cursor) {
        if let Some(count) = ctx.wrapper_count.as_deref_mut() {
            *count = count.saturating_add(1);
        }
        if decoded_stream.len().saturating_sub(offset) < WRAPPER_HEADER_SIZE {
            ctx.push_issue(offset, "truncated_wrapper_header");
            break;
        }

        let Some((section_end, chained)) = resolve_chain_section(decoded_stream, offset, ctx)
        else {
            cursor = offset.saturating_add(1);
            continue;
        };

        let mut stream = EmbeddedParasolidStream {
            marker_offset: u64::try_from(offset).unwrap_or(0),
            section_offset: chained.then(|| u64::try_from(offset.saturating_sub(4)).unwrap_or(0)),
            ..EmbeddedParasolidStream::default()
        };

        let Some(frame_end) = decode_wrapper_frames(
            decoded_stream,
            offset,
            section_end,
            chained,
            &mut stream,
            ctx,
        ) else {
            cursor = offset.saturating_add(1);
            continue;
        };

        if stream.frames.is_empty() {
            ctx.push_issue(offset, "empty_chain_section");
            cursor = offset.saturating_add(1);
            continue;
        }
        let base = stream
            .section_offset
            .unwrap_or_else(|| u64::try_from(offset).unwrap_or(0));
        stream.stored_size = u64::try_from(frame_end).unwrap_or(0).saturating_sub(base);
        if stream.data.get(..4) == Some(b"PS\0\0".as_slice()) {
            result.push(stream);
        } else if let Some(non_ps) = ctx.non_parasolid_block_count.as_deref_mut() {
            *non_ps = non_ps.saturating_add(1);
        }
        cursor = frame_end;
    }

    result
}

/// Finds and inflates valid Parasolid transmit payloads embedded in a decoded stream.
#[must_use]
pub fn extract_embedded_parasolid_streams(decoded_stream: &[u8]) -> Vec<EmbeddedParasolidStream> {
    let mut ctx = ScanContext {
        issues: None,
        source_stream: "",
        wrapper_count: None,
        non_parasolid_block_count: None,
    };
    scan_parasolid_blocks(decoded_stream, &mut ctx)
}

fn configuration_index_from_stream_name(name: &str) -> Option<u32> {
    let stripped = name.strip_prefix("Contents/").unwrap_or(name);
    let rest = stripped.strip_prefix("Config-")?;
    let sep = rest.find('-')?;
    if sep == 0 {
        return None;
    }
    rest.get(..sep)?.parse::<u32>().ok()
}

/// Extracts wrapped binary Parasolid payloads from every active, decoded
/// container stream.
#[must_use]
pub fn extract_parasolid_streams(inspection: &ContainerInspection) -> ParasolidExtraction {
    let mut result = ParasolidExtraction::default();
    for stream in &inspection.streams {
        if !matches!(
            stream.status,
            StreamDecodeStatus::Decoded | StreamDecodeStatus::Empty
        ) {
            result.issues.push(ParasolidExtractionIssue {
                source_stream: stream.name.clone(),
                marker_offset: None,
                message: format!("container_stream_{}", stream.status.as_str()),
            });
            continue;
        }
        if !stream.selected_as_primary {
            continue;
        }
        result.inspected_stream_count = result.inspected_stream_count.saturating_add(1);

        let blocks = {
            let mut ctx = ScanContext {
                issues: Some(&mut result.issues),
                source_stream: &stream.name,
                wrapper_count: Some(&mut result.wrapper_count),
                non_parasolid_block_count: Some(&mut result.non_parasolid_block_count),
            };
            scan_parasolid_blocks(&stream.decoded_data, &mut ctx)
        };

        for block in blocks {
            result.payloads.push(ParasolidPayload {
                source_stream: stream.name.clone(),
                container_marker_offset: stream.marker_offset,
                configuration_index: configuration_index_from_stream_name(&stream.name),
                ghost_partition: stream.name.ends_with("-GhostPartition"),
                payload: block,
            });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    use super::*;

    fn wrap_zlib_frame(raw: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        let comp = enc.finish().unwrap();

        let mut out = Vec::new();
        out.extend_from_slice(&PARASOLID_WRAPPER_MARKER);
        out.extend_from_slice(&u32::try_from(raw.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&u32::try_from(comp.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&comp);
        out
    }

    #[test]
    fn extracts_parasolid_payload_and_counts_non_parasolid() {
        let mut stream_bytes = wrap_zlib_frame(b"PS\0\0PART_BODY");
        stream_bytes.extend_from_slice(&wrap_zlib_frame(b"NOT_PS_DATA"));

        let inspection = ContainerInspection {
            streams: vec![StreamInfo {
                name: "Contents/Config-2-Partition".to_owned(),
                status: StreamDecodeStatus::Decoded,
                selected_as_primary: true,
                decoded_data: stream_bytes,
                ..StreamInfo::default()
            }],
            ..ContainerInspection::default()
        };

        let extracted = extract_parasolid_streams(&inspection);
        assert_eq!(extracted.inspected_stream_count, 1);
        assert_eq!(extracted.wrapper_count, 2);
        assert_eq!(extracted.non_parasolid_block_count, 1);
        assert_eq!(extracted.payloads.len(), 1);
        assert_eq!(extracted.payloads[0].configuration_index, Some(2));
        assert_eq!(extracted.payloads[0].payload.data, b"PS\0\0PART_BODY");
        assert!(extracted.issues.is_empty());
    }
}
