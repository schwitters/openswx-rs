//! Minimal pure-Rust OLE2 Compound Binary File (MS-CFB v3) writer.
//!
//! Used to serialize embedded 3rd-party storages (`ThirdPtyStore/ThirdPtySTGStore`)
//! in a format compatible with Windows COM `StgOpenStorageOnILockBytes` and
//! SolidWorks DocumentManager `Get3rdPartyStorageStore`.

use std::collections::BTreeMap;

use crate::error::{Error, Result};

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const SECTOR_SIZE: usize = 512;
const MINI_SECTOR_SIZE: usize = 64;
const MINI_STREAM_CUTOFF: usize = 4096;
const DIR_ENTRY_SIZE: usize = 128;
const MAX_DIFAT_IN_HEADER: usize = 109;
const MAX_NAME_UTF16_CHARS: usize = 31;

const FREE_SECT: u32 = 0xFFFF_FFFF;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
const FAT_SECT: u32 = 0xFFFF_FFFD;
const NO_ENTRY: u32 = 0xFFFF_FFFF;

const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;

const COLOR_RED: u8 = 0;
const COLOR_BLACK: u8 = 1;

struct TreeNode {
    name: String,
    is_storage: bool,
    data: Vec<u8>,
    children: BTreeMap<String, Self>,
}

impl TreeNode {
    fn new_storage(name: String) -> Self {
        Self {
            name,
            is_storage: true,
            data: Vec::new(),
            children: BTreeMap::new(),
        }
    }

    fn new_stream(name: String, data: Vec<u8>) -> Self {
        Self {
            name,
            is_storage: false,
            data,
            children: BTreeMap::new(),
        }
    }
}

struct FlatEntry {
    name: String,
    entry_type: u8,
    color: u8,
    left: u32,
    right: u32,
    child: u32,
    start_sector: u32,
    size: u32,
    data: Vec<u8>,
}

fn cfb_name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let ua: Vec<u16> = a.encode_utf16().collect();
    let ub: Vec<u16> = b.encode_utf16().collect();
    ua.len().cmp(&ub.len()).then_with(|| {
        let up_a: Vec<u16> = a.to_uppercase().encode_utf16().collect();
        let up_b: Vec<u16> = b.to_uppercase().encode_utf16().collect();
        up_a.cmp(&up_b)
    })
}

fn validate_segment(seg: &str) -> Result<()> {
    if seg.is_empty() || seg == "." || seg == ".." {
        return Err(Error::InvalidArgument {
            reason: format!("invalid CFB path segment '{seg}'"),
        });
    }
    if seg
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '!') || u32::from(c) < 0x20)
    {
        return Err(Error::InvalidArgument {
            reason: format!("illegal character in CFB path segment '{seg}'"),
        });
    }
    if seg.encode_utf16().count() > MAX_NAME_UTF16_CHARS {
        return Err(Error::InvalidArgument {
            reason: format!("CFB segment '{seg}' exceeds 31 UTF-16 characters"),
        });
    }
    Ok(())
}

fn insert_path(root: &mut TreeNode, path: &str, payload: Vec<u8>) -> Result<()> {
    let segments: Vec<&str> = path.split('/').collect();
    if segments.is_empty() {
        return Err(Error::InvalidArgument {
            reason: "CFB stream path must not be empty".to_owned(),
        });
    }
    for &seg in &segments {
        validate_segment(seg)?;
    }

    let mut cur = root;
    let last_idx = segments.len().saturating_sub(1);
    for &seg in segments.get(..last_idx).unwrap_or(&[]) {
        cur = cur
            .children
            .entry(seg.to_owned())
            .or_insert_with(|| TreeNode::new_storage(seg.to_owned()));
        if !cur.is_storage {
            return Err(Error::InvalidArgument {
                reason: format!("path conflict: '{seg}' is both a stream and a storage"),
            });
        }
    }
    let Some(&leaf) = segments.last() else {
        return Ok(());
    };
    cur.children.insert(
        leaf.to_owned(),
        TreeNode::new_stream(leaf.to_owned(), payload),
    );
    Ok(())
}

fn max_bst_depth(len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let mid = len / 2;
    let left_d = max_bst_depth(mid);
    let right_d = max_bst_depth(len.saturating_sub(mid).saturating_sub(1));
    1usize.saturating_add(left_d.max(right_d))
}

fn build_sibling_bst(
    ids: &[u32],
    depth: usize,
    max_depth: usize,
    is_perfect: bool,
    entries: &mut [FlatEntry],
) -> u32 {
    if ids.is_empty() {
        return NO_ENTRY;
    }
    let mid = ids.len() / 2;
    let Some(&root_id) = ids.get(mid) else {
        return NO_ENTRY;
    };
    let left_slice = ids.get(..mid).unwrap_or(&[]);
    let right_slice = ids.get(mid.saturating_add(1)..).unwrap_or(&[]);

    let left_id = build_sibling_bst(
        left_slice,
        depth.saturating_add(1),
        max_depth,
        is_perfect,
        entries,
    );
    let right_id = build_sibling_bst(
        right_slice,
        depth.saturating_add(1),
        max_depth,
        is_perfect,
        entries,
    );

    if let Some(entry) = usize::try_from(root_id)
        .ok()
        .and_then(|idx| entries.get_mut(idx))
    {
        entry.left = left_id;
        entry.right = right_id;
        entry.color = if !is_perfect && depth == max_depth && depth > 1 {
            COLOR_RED
        } else {
            COLOR_BLACK
        };
    }
    root_id
}

fn flatten_children(node: &TreeNode, entries: &mut Vec<FlatEntry>) -> Result<u32> {
    if node.children.is_empty() {
        return Ok(NO_ENTRY);
    }
    let mut sorted: Vec<&TreeNode> = node.children.values().collect();
    sorted.sort_by(|a, b| cfb_name_cmp(&a.name, &b.name));

    let mut child_ids = Vec::with_capacity(sorted.len());
    for child in sorted {
        let id = u32::try_from(entries.len()).map_err(|_| Error::ResourceLimit {
            reason: "too many CFB directory entries".to_owned(),
        })?;
        let size = u32::try_from(child.data.len()).map_err(|_| Error::ResourceLimit {
            reason: format!("CFB stream '{}' exceeds 4 GiB", child.name),
        })?;
        entries.push(FlatEntry {
            name: child.name.clone(),
            entry_type: if child.is_storage {
                TYPE_STORAGE
            } else {
                TYPE_STREAM
            },
            color: COLOR_BLACK,
            left: NO_ENTRY,
            right: NO_ENTRY,
            child: NO_ENTRY,
            start_sector: 0,
            size,
            data: child.data.clone(),
        });
        if child.is_storage {
            let sub_root = flatten_children(child, entries)?;
            if let Some(slot) = usize::try_from(id).ok().and_then(|i| entries.get_mut(i)) {
                slot.child = sub_root;
            }
        }
        child_ids.push(id);
    }

    let max_depth = max_bst_depth(child_ids.len());
    let is_perfect = child_ids.len().saturating_add(1).is_power_of_two();
    Ok(build_sibling_bst(
        &child_ids, 1, max_depth, is_perfect, entries,
    ))
}

struct SectorAllocator {
    sectors: Vec<[u8; SECTOR_SIZE]>,
    fat: Vec<u32>,
}

impl SectorAllocator {
    fn new() -> Self {
        Self {
            sectors: Vec::new(),
            fat: Vec::new(),
        }
    }

    fn alloc_chain(&mut self, bytes: &[u8]) -> Result<u32> {
        if bytes.is_empty() {
            return Ok(END_OF_CHAIN);
        }
        let first = u32::try_from(self.sectors.len()).map_err(|_| Error::ResourceLimit {
            reason: "CFB sector count overflow".to_owned(),
        })?;
        let chunks: Vec<&[u8]> = bytes.chunks(SECTOR_SIZE).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let mut sec = [0u8; SECTOR_SIZE];
            if let Some(dst) = sec.get_mut(..chunk.len()) {
                dst.copy_from_slice(chunk);
            }
            let cur_idx = u32::try_from(self.sectors.len()).map_err(|_| Error::ResourceLimit {
                reason: "CFB sector count overflow".to_owned(),
            })?;
            self.sectors.push(sec);
            let next = if i.saturating_add(1) < chunks.len() {
                cur_idx.checked_add(1).ok_or_else(|| Error::ResourceLimit {
                    reason: "CFB sector count overflow".to_owned(),
                })?
            } else {
                END_OF_CHAIN
            };
            self.fat.push(next);
        }
        Ok(first)
    }

    fn reserve_fat_sectors(&mut self) -> Result<Vec<u32>> {
        let entries_per_sector = SECTOR_SIZE / 4;
        let mut fat_count = 1usize;
        loop {
            let total = self.sectors.len().saturating_add(fat_count);
            let needed = total.div_ceil(entries_per_sector).max(1);
            if needed <= fat_count {
                break;
            }
            fat_count = needed;
        }
        if fat_count > MAX_DIFAT_IN_HEADER {
            return Err(Error::ResourceLimit {
                reason: "embedded CFB exceeds 109 FAT sectors".to_owned(),
            });
        }
        let mut fat_sector_ids = Vec::with_capacity(fat_count);
        for _ in 0..fat_count {
            let id = u32::try_from(self.sectors.len()).map_err(|_| Error::ResourceLimit {
                reason: "CFB sector count overflow".to_owned(),
            })?;
            self.sectors.push([0u8; SECTOR_SIZE]);
            self.fat.push(FAT_SECT);
            fat_sector_ids.push(id);
        }

        // Write FAT entries into the reserved FAT sectors.
        for (sec_ordinal, &sec_id) in fat_sector_ids.iter().enumerate() {
            let Some(sec_buf) = usize::try_from(sec_id)
                .ok()
                .and_then(|idx| self.sectors.get_mut(idx))
            else {
                continue;
            };
            let base = sec_ordinal.saturating_mul(entries_per_sector);
            for slot in 0..entries_per_sector {
                let val = self
                    .fat
                    .get(base.saturating_add(slot))
                    .copied()
                    .unwrap_or(FREE_SECT);
                let off = slot.saturating_mul(4);
                if let Some(dst) = sec_buf.get_mut(off..off.saturating_add(4)) {
                    dst.copy_from_slice(&val.to_le_bytes());
                }
            }
        }
        Ok(fat_sector_ids)
    }
}

fn encode_dir_entry(entry: &FlatEntry) -> [u8; DIR_ENTRY_SIZE] {
    let mut buf = [0u8; DIR_ENTRY_SIZE];
    let units: Vec<u16> = entry.name.encode_utf16().collect();
    let max_units = units.len().min(MAX_NAME_UTF16_CHARS);
    for (i, &u) in units.get(..max_units).unwrap_or(&[]).iter().enumerate() {
        let off = i.saturating_mul(2);
        if let Some(dst) = buf.get_mut(off..off.saturating_add(2)) {
            dst.copy_from_slice(&u.to_le_bytes());
        }
    }
    let name_bytes = u16::try_from(max_units.saturating_add(1).saturating_mul(2)).unwrap_or(2);
    if let Some(dst) = buf.get_mut(64..66) {
        dst.copy_from_slice(&name_bytes.to_le_bytes());
    }
    if let Some(slot) = buf.get_mut(66) {
        *slot = entry.entry_type;
    }
    if let Some(slot) = buf.get_mut(67) {
        *slot = entry.color;
    }
    if let Some(dst) = buf.get_mut(68..72) {
        dst.copy_from_slice(&entry.left.to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(72..76) {
        dst.copy_from_slice(&entry.right.to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(76..80) {
        dst.copy_from_slice(&entry.child.to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(116..120) {
        dst.copy_from_slice(&entry.start_sector.to_le_bytes());
    }
    if let Some(dst) = buf.get_mut(120..124) {
        dst.copy_from_slice(&entry.size.to_le_bytes());
    }
    buf
}

fn build_header(
    fat_sectors: &[u32],
    first_dir_sector: u32,
    first_mfat_sector: u32,
    mfat_sector_count: u32,
) -> [u8; SECTOR_SIZE] {
    let mut hdr = [0u8; SECTOR_SIZE];
    if let Some(dst) = hdr.get_mut(0..8) {
        dst.copy_from_slice(&OLE2_MAGIC);
    }
    if let Some(dst) = hdr.get_mut(24..26) {
        dst.copy_from_slice(&0x003Eu16.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(26..28) {
        dst.copy_from_slice(&0x0003u16.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(28..30) {
        dst.copy_from_slice(&0xFFFEu16.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(30..32) {
        dst.copy_from_slice(&9u16.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(32..34) {
        dst.copy_from_slice(&6u16.to_le_bytes());
    }
    let fat_count = u32::try_from(fat_sectors.len()).unwrap_or(0);
    if let Some(dst) = hdr.get_mut(44..48) {
        dst.copy_from_slice(&fat_count.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(48..52) {
        dst.copy_from_slice(&first_dir_sector.to_le_bytes());
    }
    let cutoff = u32::try_from(MINI_STREAM_CUTOFF).unwrap_or(4096);
    if let Some(dst) = hdr.get_mut(56..60) {
        dst.copy_from_slice(&cutoff.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(60..64) {
        dst.copy_from_slice(&first_mfat_sector.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(64..68) {
        dst.copy_from_slice(&mfat_sector_count.to_le_bytes());
    }
    if let Some(dst) = hdr.get_mut(68..72) {
        dst.copy_from_slice(&END_OF_CHAIN.to_le_bytes());
    }
    for i in 0..MAX_DIFAT_IN_HEADER {
        let val = fat_sectors.get(i).copied().unwrap_or(FREE_SECT);
        let off = 76usize.saturating_add(i.saturating_mul(4));
        if let Some(dst) = hdr.get_mut(off..off.saturating_add(4)) {
            dst.copy_from_slice(&val.to_le_bytes());
        }
    }
    hdr
}

fn alloc_mini_chain(
    data: &[u8],
    mini_stream: &mut Vec<u8>,
    mini_fat: &mut Vec<u32>,
) -> Result<u32> {
    let first_ms = u32::try_from(mini_fat.len()).map_err(|_| Error::ResourceLimit {
        reason: "CFB mini-sector count overflow".to_owned(),
    })?;
    let chunks: Vec<&[u8]> = data.chunks(MINI_SECTOR_SIZE).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let mut ms = [0u8; MINI_SECTOR_SIZE];
        if let Some(dst) = ms.get_mut(..chunk.len()) {
            dst.copy_from_slice(chunk);
        }
        mini_stream.extend_from_slice(&ms);
        let cur = u32::try_from(mini_fat.len()).map_err(|_| Error::ResourceLimit {
            reason: "CFB mini-sector count overflow".to_owned(),
        })?;
        let next = if i.saturating_add(1) < chunks.len() {
            cur.checked_add(1).ok_or_else(|| Error::ResourceLimit {
                reason: "CFB mini-sector count overflow".to_owned(),
            })?
        } else {
            END_OF_CHAIN
        };
        mini_fat.push(next);
    }
    Ok(first_ms)
}

fn serialize_mini_fat(alloc: &mut SectorAllocator, mini_fat: &[u32]) -> Result<(u32, u32)> {
    if mini_fat.is_empty() {
        return Ok((END_OF_CHAIN, 0));
    }
    let entries_per_sec = SECTOR_SIZE / 4;
    let padded_len = mini_fat
        .len()
        .div_ceil(entries_per_sec)
        .saturating_mul(entries_per_sec);
    let mut mfat_bytes = Vec::with_capacity(padded_len.saturating_mul(4));
    for i in 0..padded_len {
        let v = mini_fat.get(i).copied().unwrap_or(FREE_SECT);
        mfat_bytes.extend_from_slice(&v.to_le_bytes());
    }
    let sec_count = u32::try_from(padded_len / entries_per_sec).unwrap_or(0);
    Ok((alloc.alloc_chain(&mfat_bytes)?, sec_count))
}

/// Serializes `stream_entries` (`"Store/SubA" -> bytes`) into a valid MS-CFB v3 file.
pub(crate) fn build_ole2_cfb(stream_entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let mut root = TreeNode::new_storage("Root Entry".to_owned());
    for (path, payload) in stream_entries {
        insert_path(&mut root, path, payload.clone())?;
    }

    let mut entries = vec![FlatEntry {
        name: "Root Entry".to_owned(),
        entry_type: TYPE_ROOT,
        color: COLOR_BLACK,
        left: NO_ENTRY,
        right: NO_ENTRY,
        child: NO_ENTRY,
        start_sector: END_OF_CHAIN,
        size: 0,
        data: Vec::new(),
    }];
    let root_child = flatten_children(&root, &mut entries)?;
    if let Some(r) = entries.first_mut() {
        r.child = root_child;
    }

    let mut alloc = SectorAllocator::new();
    let mut mini_stream = Vec::new();
    let mut mini_fat: Vec<u32> = Vec::new();

    for entry in entries.iter_mut().skip(1) {
        if entry.entry_type != TYPE_STREAM || entry.data.is_empty() {
            entry.start_sector = 0;
        } else if entry.data.len() < MINI_STREAM_CUTOFF {
            entry.start_sector = alloc_mini_chain(&entry.data, &mut mini_stream, &mut mini_fat)?;
        } else {
            entry.start_sector = alloc.alloc_chain(&entry.data)?;
        }
    }

    if let Some(r) = entries.first_mut() {
        r.start_sector = alloc.alloc_chain(&mini_stream)?;
        r.size = u32::try_from(mini_stream.len()).map_err(|_| Error::ResourceLimit {
            reason: "CFB mini-stream exceeds 4 GiB".to_owned(),
        })?;
    }

    let (first_mfat_sector, mfat_sector_count) = serialize_mini_fat(&mut alloc, &mini_fat)?;
    let mut dir_bytes = Vec::with_capacity(entries.len().saturating_mul(DIR_ENTRY_SIZE));
    for e in &entries {
        dir_bytes.extend_from_slice(&encode_dir_entry(e));
    }
    let first_dir_sector = alloc.alloc_chain(&dir_bytes)?;
    let fat_sectors = alloc.reserve_fat_sectors()?;

    let hdr = build_header(
        &fat_sectors,
        first_dir_sector,
        first_mfat_sector,
        mfat_sector_count,
    );
    let mut out = Vec::with_capacity(
        SECTOR_SIZE.saturating_add(alloc.sectors.len().saturating_mul(SECTOR_SIZE)),
    );
    out.extend_from_slice(&hdr);
    for sec in &alloc.sectors {
        out.extend_from_slice(sec);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::ole2_parser::parse_ole2_format;
    use crate::internal::stream_store::StreamMap;

    #[test]
    fn ole2_cfb_roundtrip_mini_and_large_nested_streams() {
        let mut input = BTreeMap::new();
        input.insert("MyStore/SubA".to_owned(), b"PayloadA".to_vec());
        input.insert("MyStore/Nested/SubB".to_owned(), b"PayloadB".to_vec());
        input.insert("MyStore/Empty".to_owned(), Vec::new());
        input.insert("MyStore/Large".to_owned(), vec![0x5Au8; 6000]);
        input.insert("OtherStore/Item".to_owned(), b"Hello".to_vec());

        let cfb = build_ole2_cfb(&input).expect("build cfb");
        assert_eq!(cfb.len() % SECTOR_SIZE, 0);

        let mut parsed = StreamMap::new();
        assert!(parse_ole2_format(&cfb, &mut parsed));
        for (k, v) in &input {
            assert_eq!(parsed.get(k), Some(v), "mismatch on {k}");
        }
    }
}
