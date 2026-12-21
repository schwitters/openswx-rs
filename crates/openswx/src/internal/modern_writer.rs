//! Writer and in-place rebuilder for the SolidWorks 2015+ modern chunk container.
//!
//! Modern SolidWorks files (`.SLDPRT`, `.SLDASM`, `.SLDDRW`) use an 8-byte outer
//! header (`file_id: u32`, `version: u32 BE = 4`) followed by a ZIP-structured
//! archive with substituted 4-byte local, 6-byte central, and 4-byte EOCD
//! signature tokens and ROL-encoded (typically nibble-swapped) member names.

use flate2::Crc;

use crate::container::ContainerInspection;
use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};
use crate::internal::decompressor::deflate_raw;
use crate::internal::modern_parser::{is_modern_swx, parse_modern_format};
use crate::internal::rol_codec::{is_valid_stream_name, rol_encode};
use crate::internal::stream_store::StreamMap;

const OUTER_HEADER_LEN: usize = 8;
const MARKER_PREFIX: [u8; 6] = [0x14, 0x00, 0x06, 0x00, 0x08, 0x00];
const EOCD_LEN: usize = 22;
const DEFAULT_LOCAL_SIG: [u8; 4] = [0x01, 0x02, 0x03, 0x04];
const DEFAULT_CENTRAL_SIG: [u8; 6] = [0x05, 0x06, 0x07, 0x08, 0x00, 0x00];
const DEFAULT_EOCD_SIG: [u8; 4] = [0x09, 0x0A, 0x0B, 0x0C];
#[cfg(test)]
const DEFAULT_HEADER: [u8; 8] = [0x53, 0x57, 0x58, 0x31, 0x00, 0x00, 0x00, 0x04];
const PLACEHOLDER_TIME_DATE: u32 = 0x20;

/// One stream member inside a [`ModernEnvelope`].
#[derive(Debug, Clone)]
pub(crate) struct EnvelopeEntry {
    pub(crate) name: String,
    pub(crate) type_id: u32,
    pub(crate) payload: Vec<u8>,
    pub(crate) local_sig: [u8; 4],
    pub(crate) central_sig: [u8; 6],
    pub(crate) descriptor_attrs: [u8; 10],
}

/// Editable in-memory representation of a modern SolidWorks 2015+ container.
#[derive(Debug, Clone)]
pub(crate) struct ModernEnvelope {
    header: [u8; OUTER_HEADER_LEN],
    rol_key: u32,
    default_local_sig: [u8; 4],
    default_central_sig: [u8; 6],
    eocd_sig: [u8; 4],
    entries: Vec<EnvelopeEntry>,
}

impl ModernEnvelope {
    /// Creates an empty synthetic modern container (useful for testing).
    #[cfg(test)]
    pub(crate) fn new_synthetic() -> Self {
        Self {
            header: DEFAULT_HEADER,
            rol_key: 4,
            default_local_sig: DEFAULT_LOCAL_SIG,
            default_central_sig: DEFAULT_CENTRAL_SIG,
            eocd_sig: DEFAULT_EOCD_SIG,
            entries: Vec::new(),
        }
    }

    /// Parses an existing modern SolidWorks 2015+ file into an editable envelope,
    /// preserving its outer header, signature tokens, member timestamps, and order.
    pub(crate) fn from_bytes(data: &[u8]) -> Result<Self> {
        if !is_modern_swx(data) {
            return Err(Error::UnsupportedFormat {
                reason:
                    "editing is currently supported only for modern SolidWorks 2015+ containers"
                        .to_owned(),
            });
        }
        let header: [u8; OUTER_HEADER_LEN] = data
            .get(..OUTER_HEADER_LEN)
            .and_then(|s| s.try_into().ok())
            .ok_or_else(|| Error::InvalidFormat {
                reason: "truncated outer container header".to_owned(),
            })?;

        let mut streams = StreamMap::new();
        let mut inspection = ContainerInspection::default();
        if !parse_modern_format(data, &mut streams, Some(&mut inspection)) {
            return Err(Error::InvalidFormat {
                reason: "failed to parse modern SolidWorks container".to_owned(),
            });
        }

        let proved = prove_source_envelope(data);
        let default_local_sig = proved
            .as_ref()
            .map(|p| p.local_sig)
            .or_else(|| extract_local_sig(data, &inspection))
            .unwrap_or(DEFAULT_LOCAL_SIG);
        let default_central_sig = proved
            .as_ref()
            .map(|p| p.central_sig)
            .or_else(|| extract_central_sig(data, &inspection))
            .unwrap_or(DEFAULT_CENTRAL_SIG);
        let eocd_sig = proved
            .as_ref()
            .map(|p| p.eocd_sig)
            .unwrap_or(DEFAULT_EOCD_SIG);

        let entries = build_entries(
            data,
            &inspection,
            &mut streams,
            proved.as_ref(),
            default_local_sig,
            default_central_sig,
        );

        Ok(Self {
            header,
            rol_key: u32::from(header[7]),
            default_local_sig,
            default_central_sig,
            eocd_sig,
            entries,
        })
    }

    /// Returns the uncompressed bytes of `name`, if present.
    pub(crate) fn stream(&self, name: &str) -> Option<&[u8]> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.payload.as_slice())
    }

    /// Returns all stream names in container order.
    pub(crate) fn stream_names(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.name.as_str()).collect()
    }

    /// Replaces the payload of `name` if it exists, or appends a new stream entry.
    pub(crate) fn set_stream(&mut self, name: &str, payload: Vec<u8>) -> Result<()> {
        if !is_valid_stream_name(name) || u16::try_from(name.len()).is_err() {
            return Err(Error::InvalidArgument {
                reason: format!("invalid SolidWorks stream name: '{name}'"),
            });
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.name == name) {
            existing.payload = payload;
            return Ok(());
        }
        let idx = u32::try_from(self.entries.len()).unwrap_or(0);
        self.entries.push(EnvelopeEntry {
            name: name.to_owned(),
            type_id: PLACEHOLDER_TIME_DATE.saturating_add(idx),
            payload,
            local_sig: self.default_local_sig,
            central_sig: self.default_central_sig,
            descriptor_attrs: [0u8; 10],
        });
        Ok(())
    }

    /// Removes the first stream named `name`, returning `true` if one was removed.
    pub(crate) fn remove_stream(&mut self, name: &str) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.name == name) {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }

    /// Serializes the envelope back into a valid modern SolidWorks container byte stream.
    pub(crate) fn to_bytes(&self) -> Result<Vec<u8>> {
        let entry_count = u16::try_from(self.entries.len()).map_err(|_| Error::ResourceLimit {
            reason: "container exceeds 65535 stream entries".to_owned(),
        })?;

        let mut output = Vec::new();
        output.extend_from_slice(&self.header);

        let mut central_dir = Vec::new();
        for entry in &self.entries {
            write_entry(entry, self.rol_key, &mut output, &mut central_dir)?;
        }

        let central_offset =
            u32::try_from(output.len().saturating_sub(OUTER_HEADER_LEN)).map_err(|_| {
                Error::ResourceLimit {
                    reason: "container exceeds 4 GiB offset limit".to_owned(),
                }
            })?;
        let central_size = u32::try_from(central_dir.len()).map_err(|_| Error::ResourceLimit {
            reason: "central directory exceeds 4 GiB limit".to_owned(),
        })?;

        output.extend_from_slice(&central_dir);
        write_eocd(
            &mut output,
            self.eocd_sig,
            entry_count,
            central_size,
            central_offset,
        );
        Ok(output)
    }
}

fn write_entry(
    entry: &EnvelopeEntry,
    rol_key: u32,
    output: &mut Vec<u8>,
    central_dir: &mut Vec<u8>,
) -> Result<()> {
    let encoded_name = rol_encode(&entry.name, rol_key);
    let name_len = u16::try_from(encoded_name.len()).map_err(|_| Error::InvalidArgument {
        reason: format!("stream name too long: '{}'", entry.name),
    })?;
    let compressed = deflate_raw(&entry.payload).ok_or_else(|| Error::Decompression {
        reason: format!("failed to compress stream '{}'", entry.name),
    })?;
    let comp_sz = u32::try_from(compressed.len()).map_err(|_| Error::ResourceLimit {
        reason: format!("compressed stream '{}' exceeds 4 GiB", entry.name),
    })?;
    let uncomp_sz = u32::try_from(entry.payload.len()).map_err(|_| Error::ResourceLimit {
        reason: format!("uncompressed stream '{}' exceeds 4 GiB", entry.name),
    })?;
    let crc = crc32_of(&entry.payload);
    let local_rel_offset =
        u32::try_from(output.len().saturating_sub(OUTER_HEADER_LEN)).map_err(|_| {
            Error::ResourceLimit {
                reason: "container exceeds 4 GiB offset limit".to_owned(),
            }
        })?;

    let mut common_fields = [0u8; 26];
    common_fields[0..6].copy_from_slice(&MARKER_PREFIX);
    common_fields[6..10].copy_from_slice(&entry.type_id.to_le_bytes());
    common_fields[10..14].copy_from_slice(&crc.to_le_bytes());
    common_fields[14..18].copy_from_slice(&comp_sz.to_le_bytes());
    common_fields[18..22].copy_from_slice(&uncomp_sz.to_le_bytes());
    common_fields[22..24].copy_from_slice(&name_len.to_le_bytes());
    common_fields[24..26].copy_from_slice(&0u16.to_le_bytes());

    output.extend_from_slice(&entry.local_sig);
    output.extend_from_slice(&common_fields);
    output.extend_from_slice(&encoded_name);
    output.extend_from_slice(&compressed);

    central_dir.extend_from_slice(&entry.central_sig);
    central_dir.extend_from_slice(&common_fields);
    central_dir.extend_from_slice(&entry.descriptor_attrs);
    central_dir.extend_from_slice(&local_rel_offset.to_le_bytes());
    central_dir.extend_from_slice(&encoded_name);
    Ok(())
}

fn write_eocd(
    output: &mut Vec<u8>,
    eocd_sig: [u8; 4],
    entry_count: u16,
    central_size: u32,
    central_offset: u32,
) {
    output.extend_from_slice(&eocd_sig);
    output.extend_from_slice(&[0u8; 4]);
    output.extend_from_slice(&entry_count.to_le_bytes());
    output.extend_from_slice(&entry_count.to_le_bytes());
    output.extend_from_slice(&central_size.to_le_bytes());
    output.extend_from_slice(&central_offset.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
}

struct ProvedCentralEntry {
    local_marker_offset: usize,
    central_sig: [u8; 6],
    descriptor_attrs: [u8; 10],
}

struct ProvedEnvelope {
    eocd_sig: [u8; 4],
    local_sig: [u8; 4],
    central_sig: [u8; 6],
    entries: Vec<ProvedCentralEntry>,
}

fn prove_source_envelope(data: &[u8]) -> Option<ProvedEnvelope> {
    let max_root = data.len().checked_sub(EOCD_LEN)?;
    for root in (OUTER_HEADER_LEN..=max_root).rev() {
        if let Some(proved) = try_eocd_at(data, root) {
            return Some(proved);
        }
    }
    None
}

fn try_eocd_at(data: &[u8], root: usize) -> Option<ProvedEnvelope> {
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
    let cd_start = OUTER_HEADER_LEN.checked_add(cd_rel)?;
    if cd_start.checked_add(cd_size)? != root {
        return None;
    }

    let entries = walk_central_directory(data, cd_start, root, usize::from(count))?;
    let eocd_sig: [u8; 4] = data.get(root..root.checked_add(4)?)?.try_into().ok()?;
    let first = entries.first()?;
    let central_sig = first.central_sig;
    let local_sig_start = first.local_marker_offset.checked_sub(4)?;
    let local_sig: [u8; 4] = data
        .get(local_sig_start..local_sig_start.checked_add(4)?)?
        .try_into()
        .ok()?;
    Some(ProvedEnvelope {
        eocd_sig,
        local_sig,
        central_sig,
        entries,
    })
}

fn walk_central_directory(
    data: &[u8],
    cd_start: usize,
    cd_end: usize,
    count: usize,
) -> Option<Vec<ProvedCentralEntry>> {
    const CENTRAL_FIXED_LEN: usize = 46;
    let mut entries = Vec::with_capacity(count);
    let mut pos = cd_start;
    for _ in 0..count {
        let fixed_end = pos.checked_add(CENTRAL_FIXED_LEN)?;
        if fixed_end > cd_end {
            return None;
        }
        if data.get(pos.checked_add(6)?..pos.checked_add(12)?) != Some(MARKER_PREFIX.as_slice()) {
            return None;
        }
        let name_len = usize::from(read_u16_le_at(data, pos.checked_add(28)?)?);
        let extra_len = usize::from(read_u16_le_at(data, pos.checked_add(30)?)?);
        let comment_len = usize::from(read_u16_le_at(data, pos.checked_add(32)?)?);
        let local_rel = usize::try_from(read_u32_le_at(data, pos.checked_add(42)?)?).ok()?;
        let local_marker_offset = OUTER_HEADER_LEN.checked_add(local_rel)?.checked_add(4)?;
        let central_sig: [u8; 6] = data.get(pos..pos.checked_add(6)?)?.try_into().ok()?;
        let descriptor_attrs: [u8; 10] = data
            .get(pos.checked_add(32)?..pos.checked_add(42)?)?
            .try_into()
            .ok()?;

        entries.push(ProvedCentralEntry {
            local_marker_offset,
            central_sig,
            descriptor_attrs,
        });
        pos = fixed_end
            .checked_add(name_len)?
            .checked_add(extra_len)?
            .checked_add(comment_len)?;
    }
    (pos <= cd_end).then_some(entries)
}

fn build_entries(
    data: &[u8],
    inspection: &ContainerInspection,
    streams: &mut StreamMap,
    proved: Option<&ProvedEnvelope>,
    default_local_sig: [u8; 4],
    default_central_sig: [u8; 6],
) -> Vec<EnvelopeEntry> {
    let mut entries = Vec::with_capacity(inspection.streams.len());
    for info in &inspection.streams {
        let Some(payload) = streams.remove(&info.name) else {
            continue;
        };
        let marker_usize = usize::try_from(info.marker_offset).ok();
        let local_sig = marker_usize
            .and_then(|off| off.checked_sub(4))
            .and_then(|start| data.get(start..start.checked_add(4)?))
            .and_then(|s| s.try_into().ok())
            .unwrap_or(default_local_sig);

        let proved_match = proved.and_then(|env| {
            let m = marker_usize?;
            env.entries.iter().find(|e| e.local_marker_offset == m)
        });

        let (central_sig, descriptor_attrs) = match proved_match {
            Some(entry) => (entry.central_sig, entry.descriptor_attrs),
            None => (default_central_sig, [0u8; 10]),
        };

        entries.push(EnvelopeEntry {
            name: info.name.clone(),
            type_id: info.type_id,
            payload,
            local_sig,
            central_sig,
            descriptor_attrs,
        });
    }
    entries
}

fn extract_local_sig(data: &[u8], inspection: &ContainerInspection) -> Option<[u8; 4]> {
    let first = inspection.streams.first()?;
    let off = usize::try_from(first.marker_offset).ok()?.checked_sub(4)?;
    data.get(off..off.checked_add(4)?)?.try_into().ok()
}

fn extract_central_sig(data: &[u8], inspection: &ContainerInspection) -> Option<[u8; 6]> {
    let first = inspection.directory_entries.first()?;
    let off = usize::try_from(first.marker_offset).ok()?.checked_sub(6)?;
    data.get(off..off.checked_add(6)?)?.try_into().ok()
}

fn crc32_of(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::container::inspect_container_bytes;

    #[test]
    fn roundtrip_modern_envelope_preserves_streams_and_signatures() {
        let mut env = ModernEnvelope::new_synthetic();
        env.set_stream("docProps/custom.xml", b"<properties/>".to_vec())
            .unwrap();
        env.set_stream("_MO_VERSION_15000/Header", b"hdr".to_vec())
            .unwrap();

        let bytes = env.to_bytes().unwrap();
        assert!(is_modern_swx(&bytes));

        let insp = inspect_container_bytes(&bytes).unwrap();
        assert_eq!(insp.streams.len(), 2);

        let mut reopened = ModernEnvelope::from_bytes(&bytes).unwrap();
        assert_eq!(
            reopened.stream("docProps/custom.xml"),
            Some(b"<properties/>".as_slice())
        );
        reopened
            .set_stream(
                "docProps/custom.xml",
                b"<properties updated=\"1\"/>".to_vec(),
            )
            .unwrap();
        reopened
            .set_stream("PreviewPNG", vec![0x89, 0x50, 0x4E, 0x47])
            .unwrap();

        let bytes2 = reopened.to_bytes().unwrap();
        let reopened2 = ModernEnvelope::from_bytes(&bytes2).unwrap();
        assert_eq!(
            reopened2.stream("docProps/custom.xml"),
            Some(b"<properties updated=\"1\"/>".as_slice())
        );
        assert_eq!(
            reopened2.stream("PreviewPNG"),
            Some([0x89, 0x50, 0x4E, 0x47].as_slice())
        );
        assert_eq!(
            reopened2.stream("_MO_VERSION_15000/Header"),
            Some(b"hdr".as_slice())
        );
    }
}
