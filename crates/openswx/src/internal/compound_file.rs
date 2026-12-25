//! Lossless reader and writer for OLE2 compound files embedded in modern files.
//!
//! Unlike `ole2_parser`, which reads as much as possible from legacy documents,
//! this reader rejects damaged files, so that rewriting them loses nothing.
//! See Microsoft \[MS-CFB\] for format details.

use std::cmp::Ordering;

use crate::error::{Error, Result};
use crate::internal::byte_reader::{read_u16_le_at, read_u32_le_at};

const MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const DIFAT_SECTOR: u32 = 0xFFFF_FFFC;
const FAT_SECTOR: u32 = 0xFFFF_FFFD;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;
/// Also marks a missing directory entry.
const FREE: u32 = 0xFFFF_FFFF;
const HEADER_SIZE: usize = 512;
const HEADER_DIFAT: usize = 109;
const SECTOR_SIZE: usize = 512;
const ENTRIES_PER_SECTOR: usize = SECTOR_SIZE / 4;
const MINI_SECTOR_SIZE: usize = 64;
const MINI_CUTOFF: usize = 4096;
const ENTRY_SIZE: usize = 128;
const MAX_NAME_UNITS: usize = 31;
const MAX_DEPTH: usize = 64;
const MAX_FILE_SIZE: usize = 0x7FFF_FFFF;
const TYPE_STORAGE: u8 = 1;
const TYPE_STREAM: u8 = 2;
const TYPE_ROOT: u8 = 5;

/// Data of a stream or children of a storage in directory order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompoundContent {
    Stream(Vec<u8>),
    Storage(Vec<CompoundEntry>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompoundEntry {
    /// UTF-16 code units; empty for the root.
    pub(crate) name: Vec<u16>,
    pub(crate) class_id: [u8; 16],
    pub(crate) state_bits: [u8; 4],
    /// Creation and modification time.
    pub(crate) times: [u8; 16],
    pub(crate) content: CompoundContent,
}

impl CompoundEntry {
    pub(crate) const fn new(name: Vec<u16>, content: CompoundContent) -> Self {
        Self {
            name,
            class_id: [0; 16],
            state_bits: [0; 4],
            times: [0; 16],
            content,
        }
    }

    pub(crate) fn name_text(&self) -> String {
        String::from_utf16_lossy(&self.name)
    }

    /// Returns the children, or an empty slice for a stream.
    pub(crate) fn children(&self) -> &[Self] {
        match &self.content {
            CompoundContent::Storage(children) => children,
            CompoundContent::Stream(_) => &[],
        }
    }
}

/// Compares two names in directory order: by length, then by upper-case code
/// units. Only the case of ASCII and Latin-1 letters is known.
pub(crate) fn compare_names(a: &[u16], b: &[u16]) -> Ordering {
    let upper = |units: &[u16]| units.iter().copied().map(to_upper).collect::<Vec<u16>>();
    a.len().cmp(&b.len()).then_with(|| upper(a).cmp(&upper(b)))
}

const fn to_upper(unit: u16) -> u16 {
    match unit {
        0x61..=0x7A | 0xE0..=0xF6 | 0xF8..=0xFE => unit.saturating_sub(0x20),
        0xFF => 0x178,
        _ => unit,
    }
}

/// Returns the root storage.
///
/// # Errors
/// Returns [`Error::InvalidFormat`] if the file is damaged.
pub(crate) fn read_compound_file(data: &[u8]) -> Result<CompoundEntry> {
    Reader::open(data)
        .and_then(|mut reader| reader.read_entry(0, 0))
        .ok_or_else(|| Error::InvalidFormat {
            reason: "damaged embedded OLE2/CFB file".to_owned(),
        })
}

struct Reader<'a> {
    data: &'a [u8],
    sector_size: usize,
    sector_count: usize,
    /// Stream bytes that may still be read. Streams do not share sectors, so
    /// they cannot be larger than the file.
    budget: usize,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    mini_stream: Vec<u8>,
    directory: Vec<u8>,
    seen: Vec<bool>,
}

impl<'a> Reader<'a> {
    fn open(data: &'a [u8]) -> Option<Self> {
        if data.len() < HEADER_SIZE || data.get(..8)? != MAGIC {
            return None;
        }
        let sector_size = match (read_u16_le_at(data, 26)?, read_u16_le_at(data, 30)?) {
            (3, 9) => 512usize,
            (4, 12) => 4096,
            _ => return None,
        };
        if read_u16_le_at(data, 32)? != 6
            || index(read_u32_le_at(data, 56)?)? != MINI_CUTOFF
            || !data.len().is_multiple_of(sector_size)
        {
            return None;
        }
        let mut reader = Self {
            data,
            sector_size,
            sector_count: data.len().checked_div(sector_size)?.checked_sub(1)?,
            budget: data.len(),
            fat: Vec::new(),
            mini_fat: Vec::new(),
            mini_stream: Vec::new(),
            directory: Vec::new(),
            seen: Vec::new(),
        };
        reader.read_fat()?;
        reader.directory = reader.read_chain(read_u32_le_at(data, 48)?)?;
        reader.mini_fat = to_u32s(&reader.read_chain(read_u32_le_at(data, 60)?)?);
        let root = reader.raw_entry(0)?;
        if *root.get(66)? != TYPE_ROOT {
            return None;
        }
        let mini_size = index(read_u32_le_at(root, 120)?)?;
        let mut mini_stream = reader.read_chain(read_u32_le_at(root, 116)?)?;
        if mini_stream.len() < mini_size {
            return None;
        }
        mini_stream.truncate(mini_size);
        reader.mini_stream = mini_stream;
        reader.seen = vec![false; reader.directory.len().checked_div(ENTRY_SIZE)?];
        *reader.seen.first_mut()? = true;
        Some(reader)
    }

    fn sector(&self, sector: u32) -> Option<&'a [u8]> {
        let start = index(sector)?
            .checked_add(1)?
            .checked_mul(self.sector_size)?;
        self.data.get(start..start.checked_add(self.sector_size)?)
    }

    fn raw_entry(&self, entry: u32) -> Option<&[u8]> {
        let start = index(entry)?.checked_mul(ENTRY_SIZE)?;
        self.directory.get(start..start.checked_add(ENTRY_SIZE)?)
    }

    fn read_fat(&mut self) -> Option<()> {
        let mut sectors = to_u32s(self.data.get(76..HEADER_SIZE)?);
        let mut next = read_u32_le_at(self.data, 68)?;
        let mut steps = 0usize;
        while next != END_OF_CHAIN && next != FREE {
            steps = steps.checked_add(1)?;
            if steps > self.sector_count {
                return None;
            }
            let mut list = to_u32s(self.sector(next)?);
            next = list.pop()?;
            sectors.extend(list);
        }
        sectors.retain(|&sector| sector != FREE);
        if sectors.len() != index(read_u32_le_at(self.data, 44)?)?
            || sectors.len() > self.sector_count
        {
            return None;
        }
        for sector in sectors {
            let entries = to_u32s(self.sector(sector)?);
            self.fat.extend(entries);
        }
        Some(())
    }

    /// Reads all sectors of a chain.
    fn read_chain(&self, mut sector: u32) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut steps = 0usize;
        while sector != END_OF_CHAIN {
            steps = steps.checked_add(1)?;
            if steps > self.sector_count {
                return None;
            }
            out.extend_from_slice(self.sector(sector)?);
            sector = *self.fat.get(index(sector)?)?;
        }
        Some(out)
    }

    fn read_stream(&mut self, mut sector: u32, size: usize) -> Option<Vec<u8>> {
        self.budget = self.budget.checked_sub(size)?;
        if size == 0 {
            // Earlier versions of this crate wrote sector 0 for empty streams.
            return Some(Vec::new());
        }
        if size >= MINI_CUTOFF {
            let mut out = self.read_chain(sector)?;
            if out.len() != size.checked_next_multiple_of(self.sector_size)? {
                return None;
            }
            out.truncate(size);
            return Some(out);
        }
        let mut out = Vec::with_capacity(size);
        while out.len() < size {
            let count = MINI_SECTOR_SIZE.min(size.checked_sub(out.len())?);
            let start = index(sector)?.checked_mul(MINI_SECTOR_SIZE)?;
            out.extend_from_slice(self.mini_stream.get(start..start.checked_add(count)?)?);
            sector = *self.mini_fat.get(index(sector)?)?;
        }
        (sector == END_OF_CHAIN).then_some(out)
    }

    fn read_entry(&mut self, entry: u32, depth: usize) -> Option<CompoundEntry> {
        let raw = self.raw_entry(entry)?.to_vec();
        let object_type = *raw.get(66)?;
        let name = if entry == 0 {
            Vec::new()
        } else {
            read_name(&raw)?
        };
        let content = match object_type {
            TYPE_STREAM => {
                // The upper half of the size is undefined in version 3.
                if self.sector_size > SECTOR_SIZE && read_u32_le_at(&raw, 124)? != 0 {
                    return None;
                }
                let size = index(read_u32_le_at(&raw, 120)?)?;
                CompoundContent::Stream(self.read_stream(read_u32_le_at(&raw, 116)?, size)?)
            }
            TYPE_STORAGE | TYPE_ROOT if (object_type == TYPE_ROOT) == (entry == 0) => {
                if depth > MAX_DEPTH {
                    return None;
                }
                CompoundContent::Storage(self.read_children(read_u32_le_at(&raw, 76)?, depth)?)
            }
            _ => return None,
        };
        Some(CompoundEntry {
            name,
            class_id: raw.get(80..96)?.try_into().ok()?,
            state_bits: raw.get(96..100)?.try_into().ok()?,
            times: raw.get(100..116)?.try_into().ok()?,
            content,
        })
    }

    /// Walks through the binary tree of children in order.
    fn read_children(&mut self, mut node: u32, depth: usize) -> Option<Vec<CompoundEntry>> {
        let mut children = Vec::new();
        let mut path = Vec::new();
        loop {
            while node != FREE {
                let seen = self.seen.get_mut(index(node)?)?;
                if std::mem::replace(seen, true) {
                    return None;
                }
                path.push(node);
                node = read_u32_le_at(self.raw_entry(node)?, 68)?;
            }
            let Some(current) = path.pop() else {
                return Some(children);
            };
            children.push(self.read_entry(current, depth.checked_add(1)?)?);
            node = read_u32_le_at(self.raw_entry(current)?, 72)?;
        }
    }
}

fn read_name(raw: &[u8]) -> Option<Vec<u16>> {
    let size = usize::from(read_u16_le_at(raw, 64)?);
    let units = size.checked_div(2)?.checked_sub(1)?;
    if !size.is_multiple_of(2) || units == 0 || units > MAX_NAME_UNITS {
        return None;
    }
    let name: Vec<u16> = (0..units)
        .map(|i| read_u16_le_at(raw, i.saturating_mul(2)))
        .collect::<Option<_>>()?;
    is_valid_name(&name).then_some(name)
}

/// Checks the length and the characters that the format excludes.
pub(crate) fn is_valid_name(name: &[u16]) -> bool {
    // NUL ! / : \
    !name.is_empty()
        && name.len() <= MAX_NAME_UNITS
        && !name
            .iter()
            .any(|unit| matches!(unit, 0 | 0x21 | 0x2F | 0x3A | 0x5C))
}

fn index(value: u32) -> Option<usize> {
    usize::try_from(value).ok()
}

fn to_u32s(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .filter_map(|chunk| chunk.try_into().ok().map(u32::from_le_bytes))
        .collect()
}

/// Writes a file with sectors of 512 bytes. Children must be in directory order.
///
/// # Errors
/// Returns [`Error::ResourceLimit`] if the file would exceed 2 GiB.
pub(crate) fn write_compound_file(root: &CompoundEntry) -> Result<Vec<u8>> {
    Writer::default()
        .write(root)
        .ok_or_else(|| Error::ResourceLimit {
            reason: "embedded OLE2/CFB file exceeds 2 GiB".to_owned(),
        })
}

struct DirectoryEntry<'a> {
    source: Option<&'a CompoundEntry>,
    object_type: u8,
    is_red: bool,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u32,
}

#[derive(Default)]
struct Writer<'a> {
    sectors: Vec<u8>,
    fat: Vec<u32>,
    mini_stream: Vec<u8>,
    mini_fat: Vec<u32>,
    directory: Vec<DirectoryEntry<'a>>,
}

impl<'a> Writer<'a> {
    fn write(mut self, root: &'a CompoundEntry) -> Option<Vec<u8>> {
        self.add_entry(root, TYPE_ROOT)?;
        // The mini stream belongs to the root entry.
        let mini_stream = std::mem::take(&mut self.mini_stream);
        let mini_start = self.add_chain(&mini_stream)?;
        let root_entry = self.directory.first_mut()?;
        root_entry.start = mini_start;
        root_entry.size = u32::try_from(mini_stream.len()).ok()?;

        let mut mini_fat = std::mem::take(&mut self.mini_fat);
        mini_fat.resize(
            mini_fat
                .len()
                .checked_next_multiple_of(ENTRIES_PER_SECTOR)?,
            FREE,
        );
        let mini_fat_start = self.add_chain(&to_bytes(&mini_fat))?;
        let directory = self.encode_directory()?;
        let directory_start = self.add_chain(&directory)?;

        let used = u32::try_from(self.fat.len()).ok()?;
        let (fat_count, difat_count) = count_fat_sectors(self.fat.len())?;
        let fat_sectors: Vec<u32> = (used..).take(fat_count).collect();
        let difat_start = used.checked_add(u32::try_from(fat_count).ok()?)?;
        self.fat.extend(std::iter::repeat_n(FAT_SECTOR, fat_count));
        self.fat
            .extend(std::iter::repeat_n(DIFAT_SECTOR, difat_count));
        self.fat
            .resize(fat_count.checked_mul(ENTRIES_PER_SECTOR)?, FREE);

        let mut header = MAGIC.to_vec();
        header.extend_from_slice(&[0; 16]);
        for value in [0x3E, 3, 0xFFFE, 9, 6, 0, 0, 0, 0, 0u16] {
            header.extend_from_slice(&value.to_le_bytes());
        }
        let mut fields = vec![
            u32::try_from(fat_count).ok()?,
            directory_start,
            0,
            u32::try_from(MINI_CUTOFF).ok()?,
            mini_fat_start,
            u32::try_from(mini_fat.len().checked_div(ENTRIES_PER_SECTOR)?).ok()?,
            if difat_count == 0 {
                END_OF_CHAIN
            } else {
                difat_start
            },
            u32::try_from(difat_count).ok()?,
        ];
        fields.extend(fat_sectors.iter().take(HEADER_DIFAT));
        header.extend_from_slice(&to_bytes(&fields));
        header.resize(HEADER_SIZE, 0xFF);

        header.extend_from_slice(&self.sectors);
        header.extend_from_slice(&to_bytes(&self.fat));
        header.extend_from_slice(&encode_difat(&fat_sectors, difat_start));
        (header.len() <= MAX_FILE_SIZE).then_some(header)
    }

    /// Appends data in new sectors and returns the first one.
    fn add_chain(&mut self, data: &[u8]) -> Option<u32> {
        if data.len() > MAX_FILE_SIZE.checked_sub(self.sectors.len())? {
            return None;
        }
        add_to_chain(&mut self.sectors, &mut self.fat, SECTOR_SIZE, data)
    }

    /// Adds an entry with its descendants and returns its index.
    fn add_entry(&mut self, entry: &'a CompoundEntry, object_type: u8) -> Option<u32> {
        let position = self.directory.len();
        self.directory.push(DirectoryEntry {
            source: Some(entry),
            object_type,
            is_red: false,
            left: FREE,
            right: FREE,
            child: FREE,
            start: 0,
            size: 0,
        });
        match &entry.content {
            CompoundContent::Storage(children) => {
                let mut indices = Vec::with_capacity(children.len());
                for child in children {
                    let child_type = match child.content {
                        CompoundContent::Stream(_) => TYPE_STREAM,
                        CompoundContent::Storage(_) => TYPE_STORAGE,
                    };
                    indices.push(self.add_entry(child, child_type)?);
                }
                let height = children.len().checked_ilog2().unwrap_or(0);
                let child = self.link_tree(&indices, 0, height)?;
                self.directory.get_mut(position)?.child = child;
            }
            CompoundContent::Stream(data) => {
                let start = if data.len() < MINI_CUTOFF {
                    add_to_chain(
                        &mut self.mini_stream,
                        &mut self.mini_fat,
                        MINI_SECTOR_SIZE,
                        data,
                    )?
                } else {
                    self.add_chain(data)?
                };
                let target = self.directory.get_mut(position)?;
                target.start = start;
                target.size = u32::try_from(data.len()).ok()?;
            }
        }
        u32::try_from(position).ok()
    }

    /// Links siblings as a balanced tree and returns its root. Only the lowest
    /// level is red, which makes it a valid red-black tree.
    fn link_tree(&mut self, entries: &[u32], level: u32, height: u32) -> Option<u32> {
        if entries.is_empty() {
            return Some(FREE);
        }
        let (before, rest) = entries.split_at_checked(entries.len().checked_div(2)?)?;
        let (&middle, after) = rest.split_first()?;
        let below = level.checked_add(1)?;
        let left = self.link_tree(before, below, height)?;
        let right = self.link_tree(after, below, height)?;
        let entry = self.directory.get_mut(index(middle)?)?;
        entry.left = left;
        entry.right = right;
        entry.is_red = level > 0 && level == height;
        Some(middle)
    }

    fn encode_directory(&mut self) -> Option<Vec<u8>> {
        let per_sector = SECTOR_SIZE.checked_div(ENTRY_SIZE)?;
        let count = self.directory.len().checked_next_multiple_of(per_sector)?;
        self.directory.resize_with(count, || DirectoryEntry {
            source: None,
            object_type: 0,
            is_red: true,
            left: FREE,
            right: FREE,
            child: FREE,
            start: 0,
            size: 0,
        });
        let mut out = Vec::new();
        for entry in &self.directory {
            encode_entry(entry, &mut out)?;
        }
        Some(out)
    }
}

fn encode_entry(entry: &DirectoryEntry<'_>, out: &mut Vec<u8>) -> Option<()> {
    let root_name: Vec<u16> = "Root Entry".encode_utf16().collect();
    let name = match entry.source {
        Some(_) if entry.object_type == TYPE_ROOT => root_name.as_slice(),
        Some(source) => source.name.as_slice(),
        None => &[],
    };
    let name_size = if entry.source.is_some() {
        name.len().checked_add(1)?.checked_mul(2)?
    } else {
        0
    };
    let mut raw = Vec::with_capacity(ENTRY_SIZE);
    for unit in name {
        raw.extend_from_slice(&unit.to_le_bytes());
    }
    raw.resize(64, 0);
    raw.extend_from_slice(&u16::try_from(name_size).ok()?.to_le_bytes());
    raw.push(entry.object_type);
    raw.push(u8::from(!entry.is_red));
    raw.extend_from_slice(&to_bytes(&[entry.left, entry.right, entry.child]));
    if let Some(source) = entry.source {
        raw.extend_from_slice(&source.class_id);
        raw.extend_from_slice(&source.state_bits);
        raw.extend_from_slice(&source.times);
    }
    raw.resize(116, 0);
    raw.extend_from_slice(&to_bytes(&[entry.start, entry.size, 0]));
    debug_assert_eq!(raw.len(), ENTRY_SIZE);
    out.extend_from_slice(&raw);
    Some(())
}

/// Appends data to a sequence of sectors with its allocation table. Empty data
/// has no sector.
fn add_to_chain(
    sectors: &mut Vec<u8>,
    table: &mut Vec<u32>,
    sector_size: usize,
    data: &[u8],
) -> Option<u32> {
    if data.is_empty() {
        return Some(END_OF_CHAIN);
    }
    let first = u32::try_from(table.len()).ok()?;
    let count = u32::try_from(data.len().div_ceil(sector_size)).ok()?;
    let last = first.checked_add(count)?.checked_sub(1)?;
    sectors.extend_from_slice(data);
    sectors.resize(sectors.len().checked_next_multiple_of(sector_size)?, 0);
    table.extend(first.checked_add(1)?..=last);
    table.push(END_OF_CHAIN);
    Some(first)
}

/// Returns the numbers of FAT and DIFAT sectors. The FAT also covers these.
fn count_fat_sectors(used: usize) -> Option<(usize, usize)> {
    let mut fat = 0usize;
    let mut difat = 0usize;
    while fat.checked_mul(ENTRIES_PER_SECTOR)? < used.checked_add(fat)?.checked_add(difat)? {
        fat = fat.checked_add(1)?;
        difat = fat
            .saturating_sub(HEADER_DIFAT)
            .div_ceil(ENTRIES_PER_SECTOR.checked_sub(1)?);
    }
    Some((fat, difat))
}

/// Lists the FAT sectors that do not fit in the header.
fn encode_difat(fat_sectors: &[u32], first: u32) -> Vec<u8> {
    let rest = fat_sectors.get(HEADER_DIFAT..).unwrap_or(&[]);
    let mut chunks = rest
        .chunks(ENTRIES_PER_SECTOR.saturating_sub(1))
        .zip(first..)
        .peekable();
    let mut out = Vec::new();
    while let Some((chunk, sector)) = chunks.next() {
        let mut list = chunk.to_vec();
        list.resize(ENTRIES_PER_SECTOR.saturating_sub(1), FREE);
        list.push(if chunks.peek().is_some() {
            sector.saturating_add(1)
        } else {
            END_OF_CHAIN
        });
        out.extend_from_slice(&to_bytes(&list));
    }
    out
}

fn to_bytes(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(name: &str, size: usize) -> CompoundEntry {
        let data = (0..=250).cycle().take(size).collect();
        CompoundEntry::new(name.encode_utf16().collect(), CompoundContent::Stream(data))
    }

    fn storage(name: &str, mut children: Vec<CompoundEntry>) -> CompoundEntry {
        children.sort_by(|a, b| compare_names(&a.name, &b.name));
        CompoundEntry::new(
            name.encode_utf16().collect(),
            CompoundContent::Storage(children),
        )
    }

    #[test]
    fn roundtrips_all_sizes_names_and_attributes() {
        let mut inner = storage("Größe", vec![stream("a", 4095), stream("b", 4097)]);
        inner.class_id[3] = 1;
        inner.state_bits[1] = 2;
        inner.times[9] = 3;
        let mut children = vec![
            inner,
            storage("Empty", vec![]),
            stream("\u{5}Info", 3),
            stream("中", 65),
            // Needs more FAT sectors than the header can list.
            stream("large", 8 << 20),
        ];
        children.extend((0..300).map(|i| stream(&i.to_string(), i)));
        let root = storage("", children);
        let file = write_compound_file(&root).unwrap();
        assert_eq!(read_compound_file(&file).unwrap(), root);
    }

    #[test]
    fn empty_streams_have_no_sector() {
        let root = storage("", vec![stream("a", 5), stream("empty", 0)]);
        let file = write_compound_file(&root).unwrap();
        let entry = file
            .chunks_exact(ENTRY_SIZE)
            .find(|raw| raw.starts_with(b"e\0m\0p\0t\0y\0"))
            .unwrap();
        assert_eq!(read_u32_le_at(entry, 116), Some(END_OF_CHAIN));
    }

    #[test]
    fn orders_names_like_windows() {
        let mut names = ["aß", "aZ", "b", "aT", "Ä", "z", "ö"]
            .map(|name| name.encode_utf16().collect::<Vec<u16>>());
        names.sort_by(|a, b| compare_names(a, b));
        let names = names.map(|name| String::from_utf16_lossy(&name));
        assert_eq!(names, ["b", "z", "Ä", "ö", "aT", "aZ", "aß"]);
        assert_eq!(compare_names(&[0xE4, 0x61], &[0xC4, 0x41]), Ordering::Equal);
    }

    #[test]
    fn rejects_damaged_files() {
        let file = write_compound_file(&storage("", vec![stream("a", 5000)])).unwrap();
        for offset in [0, 26, 44, 48, 60, 68, 76] {
            let mut damaged = file.clone();
            damaged[offset] ^= 0x55;
            assert!(read_compound_file(&damaged).is_err(), "offset {offset}");
        }
        assert!(read_compound_file(&file[..file.len() - 512]).is_err());
        assert!(read_compound_file(&[]).is_err());
    }
}
