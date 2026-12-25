//! Minimal OLE2 Compound Document (CFB) detector and parser for pre-2015 files.
//!
//! Streams named `__ZLB` or `__Zip` are decompressed and stored without the suffix. If both
//! exist, `__Zip` is an outdated copy from an older version and is ignored.

use std::collections::BTreeSet;

use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at, read_u64_le_at};
use crate::internal::decompressor::inflate_zlb;
use crate::internal::explode::explode;
use crate::internal::stream_store::StreamMap;

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const HEADER_SIZE: usize = 512;
const DIR_ENTRY_SIZE: usize = 128;

const FREE_SECT: u32 = 0xFFFF_FFFF;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const FAT_SECT: u32 = 0xFFFF_FFFD;
const NO_ENTRY: u32 = 0xFFFF_FFFF;

const TYPE_EMPTY: u8 = 0;
const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;

/// Returns `true` iff `data` begins with the OLE2/CFB magic bytes.
pub(crate) fn is_ole2(data: &[u8]) -> bool {
    data.get(..OLE2_MAGIC.len()) == Some(OLE2_MAGIC.as_slice())
}

struct OleHeader {
    sector_size: usize,
    mini_sector_size: usize,
    mini_stream_cutoff: u64,
    first_dir_sector: u32,
    first_mini_fat_sector: u32,
    first_difat_sector: u32,
    difat: [u32; 109],
}

impl Default for OleHeader {
    fn default() -> Self {
        Self {
            sector_size: 512,
            mini_sector_size: 64,
            mini_stream_cutoff: 4096,
            first_dir_sector: END_OF_CHAIN,
            first_mini_fat_sector: END_OF_CHAIN,
            first_difat_sector: END_OF_CHAIN,
            difat: [FREE_SECT; 109],
        }
    }
}

#[derive(Default)]
struct DirEntry {
    name: String,
    entry_type: u8,
    left: u32,
    right: u32,
    child: u32,
    start_sector: u32,
    size: u64,
}

/// Streams found so far.
struct Collected<'a> {
    streams: &'a mut StreamMap,
    /// Names of `__ZLB` streams without the suffix, including damaged ones.
    zlb_names: BTreeSet<String>,
    /// `__Zip` streams with their names without the suffix.
    zip_streams: Vec<(&'a DirEntry, String)>,
}

struct OleReader<'a> {
    data: &'a [u8],
    header: OleHeader,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    dir: Vec<DirEntry>,
    mini_stream_data: Vec<u8>,
}

impl<'a> OleReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            header: OleHeader::default(),
            fat: Vec::new(),
            mini_fat: Vec::new(),
            dir: Vec::new(),
            mini_stream_data: Vec::new(),
        }
    }

    fn sector_offset(&self, sector: u32) -> Option<usize> {
        let sec_idx = usize::try_from(sector).ok()?;
        let slot = sec_idx.checked_add(1)?;
        slot.checked_mul(self.header.sector_size)
    }

    fn parse_header(&mut self) -> bool {
        if self.data.len() < HEADER_SIZE {
            return false;
        }
        let Some(ss_shift) = read_u16_le_at(self.data, 30) else {
            return false;
        };
        if !(6..=14).contains(&ss_shift) {
            return false;
        }
        let Some(sector_size) = 1usize.checked_shl(u32::from(ss_shift)) else {
            return false;
        };
        self.header.sector_size = sector_size;

        let mss_shift = read_u16_le_at(self.data, 32).unwrap_or(6);
        self.header.mini_sector_size = if mss_shift < 14 {
            1usize.checked_shl(u32::from(mss_shift)).unwrap_or(64)
        } else {
            64
        };

        self.header.mini_stream_cutoff = u64::from(read_u32_le_at(self.data, 56).unwrap_or(4096));
        self.header.first_dir_sector = read_u32_le_at(self.data, 48).unwrap_or(END_OF_CHAIN);
        self.header.first_mini_fat_sector = read_u32_le_at(self.data, 60).unwrap_or(END_OF_CHAIN);
        self.header.first_difat_sector = read_u32_le_at(self.data, 68).unwrap_or(END_OF_CHAIN);

        for (i, slot) in self.header.difat.iter_mut().enumerate() {
            let Some(off) = i.checked_mul(4).and_then(|d| 76usize.checked_add(d)) else {
                return false;
            };
            *slot = read_u32_le_at(self.data, off).unwrap_or(FREE_SECT);
        }
        true
    }

    fn build_fat(&mut self) -> bool {
        let mut fat_sectors = Vec::with_capacity(128);
        for s in self.header.difat {
            if s == FREE_SECT || s == END_OF_CHAIN || s == FAT_SECT {
                break;
            }
            fat_sectors.push(s);
        }

        let entries_per_sector = self.header.sector_size / 4;
        let mut difat_sec = self.header.first_difat_sector;
        let mut guard = 0usize;
        while difat_sec != END_OF_CHAIN && difat_sec != FREE_SECT && guard < 10_000 {
            guard = guard.saturating_add(1);
            let Some(off) = self.sector_offset(difat_sec) else {
                break;
            };
            if off >= self.data.len() || entries_per_sector == 0 {
                break;
            }
            let last_idx = entries_per_sector.saturating_sub(1);
            for i in 0..last_idx {
                let Some(entry_off) = i.checked_mul(4).and_then(|d| off.checked_add(d)) else {
                    break;
                };
                let s = read_u32_le_at(self.data, entry_off).unwrap_or(FREE_SECT);
                if s == FREE_SECT || s == END_OF_CHAIN || s == FAT_SECT {
                    break;
                }
                fat_sectors.push(s);
            }
            difat_sec = last_idx
                .checked_mul(4)
                .and_then(|d| off.checked_add(d))
                .and_then(|entry_off| read_u32_le_at(self.data, entry_off))
                .unwrap_or(END_OF_CHAIN);
        }

        self.fat.clear();
        for fs in fat_sectors {
            let Some(off) = self.sector_offset(fs) else {
                continue;
            };
            for i in 0..entries_per_sector {
                let Some(entry_off) = i.checked_mul(4).and_then(|d| off.checked_add(d)) else {
                    break;
                };
                let val = read_u32_le_at(self.data, entry_off).unwrap_or(FREE_SECT);
                self.fat.push(val);
            }
        }
        !self.fat.is_empty()
    }

    fn build_mini_fat(&mut self) {
        let entries_per_sector = self.header.sector_size / 4;
        let mut sec = self.header.first_mini_fat_sector;
        let mut guard = 0usize;
        while sec != END_OF_CHAIN && sec != FREE_SECT && guard < 100_000 {
            guard = guard.saturating_add(1);
            let Some(off) = self.sector_offset(sec) else {
                break;
            };
            if off >= self.data.len() {
                break;
            }
            for i in 0..entries_per_sector {
                let Some(entry_off) = i.checked_mul(4).and_then(|d| off.checked_add(d)) else {
                    break;
                };
                let val = read_u32_le_at(self.data, entry_off).unwrap_or(FREE_SECT);
                self.mini_fat.push(val);
            }
            let Some(&next) = usize::try_from(sec).ok().and_then(|idx| self.fat.get(idx)) else {
                break;
            };
            sec = next;
        }
    }

    fn read_sector_chain(&self, start_sector: u32, max_size: Option<usize>) -> Vec<u8> {
        let mut result = Vec::new();
        let mut sec = start_sector;
        let mut guard = 0usize;
        while sec != END_OF_CHAIN && sec != FREE_SECT && sec != FAT_SECT && guard < 1_000_000 {
            guard = guard.saturating_add(1);
            let Some(off) = self.sector_offset(sec) else {
                break;
            };
            let Some(tail) = self.data.get(off..) else {
                break;
            };
            let mut to_read = self.header.sector_size.min(tail.len());
            if let Some(limit) = max_size {
                to_read = to_read.min(limit.saturating_sub(result.len()));
            }
            if let Some(chunk) = tail.get(..to_read) {
                result.extend_from_slice(chunk);
            }
            if max_size.is_some_and(|limit| result.len() >= limit) {
                break;
            }
            let Some(&next) = usize::try_from(sec).ok().and_then(|idx| self.fat.get(idx)) else {
                break;
            };
            sec = next;
        }
        result
    }

    fn read_mini_sector_chain(&self, start_mini_sector: u32, size: usize) -> Vec<u8> {
        let mut result = Vec::new();
        let mut ms = start_mini_sector;
        let mut guard = 0usize;
        while ms != END_OF_CHAIN && ms != FREE_SECT && result.len() < size && guard < 1_000_000 {
            guard = guard.saturating_add(1);
            let Some(off) = usize::try_from(ms)
                .ok()
                .and_then(|idx| idx.checked_mul(self.header.mini_sector_size))
            else {
                break;
            };
            let Some(tail) = self.mini_stream_data.get(off..) else {
                break;
            };
            let to_read = self
                .header
                .mini_sector_size
                .min(size.saturating_sub(result.len()))
                .min(tail.len());
            if let Some(chunk) = tail.get(..to_read) {
                result.extend_from_slice(chunk);
            }
            let Some(&next) = usize::try_from(ms)
                .ok()
                .and_then(|idx| self.mini_fat.get(idx))
            else {
                break;
            };
            ms = next;
        }
        result
    }

    fn read_directory(&mut self) -> bool {
        let dir_data = self.read_sector_chain(self.header.first_dir_sector, None);
        for chunk in dir_data.chunks_exact(DIR_ENTRY_SIZE) {
            let name_bytes = read_u16_le_at(chunk, 64).unwrap_or(0).min(64);
            let name_units = if name_bytes >= 2 {
                usize::from(name_bytes / 2).saturating_sub(1)
            } else {
                0
            };
            let mut name = String::new();
            for j in 0..name_units {
                let cp = read_u16_le_at(chunk, j.saturating_mul(2)).unwrap_or(0);
                if cp == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(u32::from(cp)) {
                    name.push(ch);
                }
            }
            let size = if self.header.sector_size >= 4096 {
                read_u64_le_at(chunk, 120).unwrap_or(0)
            } else {
                u64::from(read_u32_le_at(chunk, 120).unwrap_or(0))
            };
            self.dir.push(DirEntry {
                name,
                entry_type: chunk.get(66).copied().unwrap_or(TYPE_EMPTY),
                left: read_u32_le_at(chunk, 68).unwrap_or(NO_ENTRY),
                right: read_u32_le_at(chunk, 72).unwrap_or(NO_ENTRY),
                child: read_u32_le_at(chunk, 76).unwrap_or(NO_ENTRY),
                start_sector: read_u32_le_at(chunk, 116).unwrap_or(END_OF_CHAIN),
                size,
            });
        }
        !self.dir.is_empty()
    }

    fn read_mini_stream(&mut self) -> bool {
        let Some(root) = self.dir.first() else {
            return false;
        };
        if root.entry_type != TYPE_ROOT && root.entry_type != TYPE_STORAGE {
            return false;
        }
        let size = usize::try_from(root.size).ok();
        self.mini_stream_data = self.read_sector_chain(root.start_sector, size);
        true
    }

    fn init(&mut self) -> bool {
        if !self.parse_header() || !self.build_fat() {
            return false;
        }
        self.build_mini_fat();
        self.read_directory() && self.read_mini_stream()
    }

    fn read_entry_data(&self, entry: &DirEntry) -> Vec<u8> {
        if entry.entry_type != TYPE_STREAM {
            return Vec::new();
        }
        let Ok(size) = usize::try_from(entry.size) else {
            return Vec::new();
        };
        if entry.size < self.header.mini_stream_cutoff {
            self.read_mini_sector_chain(entry.start_sector, size)
        } else {
            self.read_sector_chain(entry.start_sector, Some(size))
        }
    }

    fn traverse<'s>(
        &'s self,
        node_idx: u32,
        parent_path: &str,
        out: &mut Collected<'s>,
        depth: usize,
    ) {
        if node_idx == NO_ENTRY || depth > 256 {
            return;
        }
        let Some(node) = usize::try_from(node_idx)
            .ok()
            .and_then(|idx| self.dir.get(idx))
        else {
            return;
        };
        if node.entry_type == TYPE_EMPTY {
            return;
        }

        let next_depth = depth.saturating_add(1);
        self.traverse(node.left, parent_path, out, next_depth);

        let clean_name = node.name.strip_prefix('\x05').unwrap_or(&node.name);
        let path = if parent_path.is_empty() {
            clean_name.to_owned()
        } else {
            format!("{parent_path}/{clean_name}")
        };

        let has_control = path.bytes().any(|b| b < 0x20);
        if !has_control {
            if node.entry_type == TYPE_STREAM {
                self.add_stream(node, path, out);
            } else if node.entry_type == TYPE_STORAGE && node.child != NO_ENTRY {
                self.traverse(node.child, &path, out, next_depth);
            }
        }

        self.traverse(node.right, parent_path, out, next_depth);
    }

    fn add_stream<'s>(&'s self, node: &'s DirEntry, path: String, out: &mut Collected<'s>) {
        if let Some(name) = path.strip_suffix("__Zip")
            && !name.is_empty()
        {
            out.zip_streams.push((node, name.to_owned()));
            return;
        }
        let raw = self.read_entry_data(node);
        if let Some(name) = path.strip_suffix("__ZLB")
            && !name.is_empty()
        {
            out.zlb_names.insert(name.to_owned());
            if let Some(decompressed) = inflate_zlb(&raw) {
                out.streams.entry(name.to_owned()).or_insert(decompressed);
            }
        }
        out.streams.entry(path).or_insert(raw);
    }

    fn populate_streams(&self, streams: &mut StreamMap) {
        let mut out = Collected {
            streams,
            zlb_names: BTreeSet::new(),
            zip_streams: Vec::new(),
        };
        if let Some(root) = self.dir.first()
            && root.child != NO_ENTRY
        {
            self.traverse(root.child, "", &mut out, 0);
        }
        for (node, name) in out.zip_streams {
            if !out.zlb_names.contains(&name)
                && !out.streams.contains_key(&name)
                && let Some(data) = explode(&self.read_entry_data(node))
            {
                out.streams.insert(name, data);
            }
        }
    }
}

/// Parses a legacy OLE2/CFB file and populates `streams`.
pub(crate) fn parse_ole2_format(data: &[u8], streams: &mut StreamMap) -> bool {
    let mut reader = OleReader::new(data);
    if !reader.init() {
        return false;
    }
    reader.populate_streams(streams);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::compound_file::{CompoundContent, CompoundEntry, write_compound_file};

    /// Parses a file with the given root streams.
    fn parse(entries: &[(&str, &[u8])]) -> StreamMap {
        let children = entries
            .iter()
            .map(|(name, data)| {
                CompoundEntry::new(
                    name.encode_utf16().collect(),
                    CompoundContent::Stream(data.to_vec()),
                )
            })
            .collect();
        let root = CompoundEntry::new(Vec::new(), CompoundContent::Storage(children));
        let mut streams = StreamMap::new();
        assert!(parse_ole2_format(
            &write_compound_file(&root).unwrap(),
            &mut streams
        ));
        streams
    }

    #[test]
    fn explodes_zip_streams_unless_they_are_outdated() {
        let zip = [0x00, 0x04, 0x82, 0x24, 0x25, 0x8F, 0x80, 0x7F];
        let streams = parse(&[("Data__Zip", &zip)]);
        assert_eq!(streams.get("Data").unwrap(), b"AIAIAIAIAIAIA");

        // One frame with the byte "x" as a stored deflate block.
        let mut zlb = vec![0; 16];
        zlb.extend_from_slice(&[1, 0, 0, 0, 6, 0, 0, 0, 1, 1, 0, 0xFE, 0xFF, b'x']);
        let streams = parse(&[("Data__Zip", &zip), ("Data__ZLB", &zlb)]);
        assert_eq!(streams.get("Data").unwrap(), b"x");
        let streams = parse(&[("Data__Zip", &zip), ("Data__ZLB", b"damaged")]);
        assert_eq!(streams.get("Data"), None);
    }

    #[test]
    fn detects_ole2_magic_and_rejects_short_data() {
        assert!(is_ole2(&OLE2_MAGIC));
        assert!(!is_ole2(&[0xD0, 0xCF, 0x11]));
        let mut streams = StreamMap::new();
        assert!(!parse_ole2_format(&OLE2_MAGIC, &mut streams));
    }
}
