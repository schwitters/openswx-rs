//! SolidWorks DocumentManager-compatible 3rd-party stream and storage helpers.
//!
//! SolidWorks stores add-in 3rd-party data in two locations:
//! - `Get3rdPartyStorage(name)` -> raw bytes in `ThirdPty/<name>`
//! - `Get3rdPartyStorageStore(store)` -> embedded OLE2/CFB image prefixed with a
//!   4-byte little-endian byte length in `ThirdPtyStore/ThirdPtySTGStore`
//!   (or direct substreams under `ThirdPtyStore/<store>/...` in legacy OLE2 files).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Error, Result};
use crate::internal::byte_reader::read_u32_le_at;
use crate::internal::compound_file::{
    CompoundContent, CompoundEntry, compare_names, is_valid_name, read_compound_file,
    write_compound_file,
};
use crate::internal::modern_parser::{
    is_modern_swx, is_zip_opc, list_modern_stream_names, read_single_modern_stream,
};
use crate::internal::ole2_parser::{is_ole2, parse_ole2_format};
use crate::internal::stream_store::StreamMap;

pub(crate) const THIRD_PARTY_PREFIX: &str = "ThirdPty/";
pub(crate) const THIRD_PARTY_STORE_STREAM: &str = "ThirdPtyStore/ThirdPtySTGStore";
const LEGACY_STORE_PREFIX: &str = "ThirdPtyStore/";

/// Contents of a store: paths such as `Nested/SubB` with the bytes of the stream.
/// A key that ends with `/` stands for an empty storage.
pub(crate) type StoreEntries = BTreeMap<String, Vec<u8>>;

/// Validates the name of a single 3rd-party stream.
pub(crate) fn validate_third_party_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(Error::InvalidArgument {
            reason: "3rd-party stream name must not be empty or relative".to_owned(),
        });
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '!') || u32::from(c) < 0x20 || u32::from(c) > 0x7E)
    {
        return Err(Error::InvalidArgument {
            reason: format!("invalid 3rd-party stream name '{name}'"),
        });
    }
    Ok(())
}

/// Decodes `ThirdPtyStore/ThirdPtySTGStore`: a 4-byte length and an OLE2/CFB file
/// whose storages are the stores.
pub(crate) fn decode_stores(blob: Option<&[u8]>) -> Result<CompoundEntry> {
    let blob = blob.unwrap_or(&[]);
    if blob.is_empty() {
        return Ok(CompoundEntry::new(
            Vec::new(),
            CompoundContent::Storage(Vec::new()),
        ));
    }
    if is_ole2(blob) {
        return read_compound_file(blob);
    }
    let size = read_u32_le_at(blob, 0).and_then(|size| usize::try_from(size).ok());
    match blob.get(4..) {
        Some(file) if size == Some(file.len()) => read_compound_file(file),
        _ => Err(Error::InvalidFormat {
            reason: "ThirdPtySTGStore stream is truncated".to_owned(),
        }),
    }
}

/// Encodes the stores as `[u32 LE length] + OLE2/CFB`.
pub(crate) fn encode_stores(root: &CompoundEntry) -> Result<Vec<u8>> {
    let file = write_compound_file(root)?;
    let size = u32::try_from(file.len()).map_err(|_| Error::ResourceLimit {
        reason: "ThirdPtySTGStore exceeds 4 GiB".to_owned(),
    })?;
    let mut out = size.to_le_bytes().to_vec();
    out.extend_from_slice(&file);
    Ok(out)
}

/// Converts all stores to maps of relative paths.
pub(crate) fn stores_to_map(root: &CompoundEntry) -> Result<BTreeMap<String, StoreEntries>> {
    let mut stores = BTreeMap::new();
    for store in root.children() {
        if matches!(store.content, CompoundContent::Storage(_)) {
            let mut entries = StoreEntries::new();
            collect_paths(store, "", &mut entries)?;
            stores.insert(store.name_text(), entries);
        }
    }
    Ok(stores)
}

fn collect_paths(storage: &CompoundEntry, prefix: &str, out: &mut StoreEntries) -> Result<()> {
    for child in storage.children() {
        let path = format!("{prefix}{}", child.name_text());
        let duplicate = match &child.content {
            CompoundContent::Stream(data) => out.insert(path, data.clone()).is_some(),
            CompoundContent::Storage(children) if children.is_empty() => {
                out.insert(format!("{path}/"), Vec::new()).is_some()
            }
            CompoundContent::Storage(_) => {
                collect_paths(child, &format!("{path}/"), out)?;
                false
            }
        };
        if duplicate {
            return Err(Error::InvalidFormat {
                reason: "ThirdPtySTGStore contains duplicate names".to_owned(),
            });
        }
    }
    Ok(())
}

/// Finds a store by name. Like Windows, this ignores case.
pub(crate) fn find_store<'a>(
    stores: &'a BTreeMap<String, StoreEntries>,
    name: &str,
) -> Option<&'a StoreEntries> {
    let name: Vec<u16> = name.encode_utf16().collect();
    stores
        .iter()
        .find(|(key, _)| {
            compare_names(&key.encode_utf16().collect::<Vec<u16>>(), &name) == Ordering::Equal
        })
        .map(|(_, entries)| entries)
}

/// Creates a store or replaces its contents. Other stores are kept as they are.
pub(crate) fn set_store(root: &mut CompoundEntry, name: &str, entries: StoreEntries) -> Result<()> {
    let mut children = Vec::new();
    for (path, data) in entries {
        add_path(&mut children, &path, data)?;
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    let stores = children_mut(root)?;
    match find_child(stores, &units) {
        Ok(position) => match stores.get_mut(position).map(|store| &mut store.content) {
            Some(CompoundContent::Storage(existing)) => *existing = children,
            _ => return Err(invalid_name(name)),
        },
        Err(position) => {
            let units = new_name(name)?;
            stores.insert(
                position,
                CompoundEntry::new(units, CompoundContent::Storage(children)),
            );
        }
    }
    Ok(())
}

/// Removes a store. Returns `false` if it does not exist.
pub(crate) fn remove_store(root: &mut CompoundEntry, name: &str) -> Result<bool> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let stores = children_mut(root)?;
    if let Ok(position) = find_child(stores, &units)
        && stores
            .get(position)
            .is_some_and(|store| matches!(store.content, CompoundContent::Storage(_)))
    {
        stores.remove(position);
        return Ok(true);
    }
    Ok(false)
}

/// Adds the entry for one path of a store.
fn add_path(children: &mut Vec<CompoundEntry>, path: &str, data: Vec<u8>) -> Result<()> {
    let Some((first, rest)) = path.split_once('/') else {
        let name = new_name(path)?;
        let Err(position) = find_child(children, &name) else {
            return Err(invalid_name(path));
        };
        children.insert(
            position,
            CompoundEntry::new(name, CompoundContent::Stream(data)),
        );
        return Ok(());
    };
    let name = new_name(first)?;
    let position = match find_child(children, &name) {
        Ok(position) => position,
        Err(position) => {
            children.insert(
                position,
                CompoundEntry::new(name.clone(), CompoundContent::Storage(Vec::new())),
            );
            position
        }
    };
    let storage = children
        .get_mut(position)
        .filter(|storage| storage.name == name)
        .ok_or_else(|| invalid_name(path))?;
    if rest.is_empty() {
        return if data.is_empty() {
            Ok(())
        } else {
            Err(invalid_name(path))
        };
    }
    add_path(children_mut(storage)?, rest, data)
}

/// Returns the position of the child, or the one where it has to be inserted.
fn find_child(children: &[CompoundEntry], name: &[u16]) -> std::result::Result<usize, usize> {
    // Damaged files may be unsorted, so a binary search could miss an entry.
    if let Some(position) = children
        .iter()
        .position(|child| compare_names(&child.name, name) == Ordering::Equal)
    {
        return Ok(position);
    }
    Err(children
        .iter()
        .position(|child| compare_names(&child.name, name) == Ordering::Greater)
        .unwrap_or(children.len()))
}

fn children_mut(entry: &mut CompoundEntry) -> Result<&mut Vec<CompoundEntry>> {
    match &mut entry.content {
        CompoundContent::Storage(children) => Ok(children),
        CompoundContent::Stream(_) => Err(invalid_name(&String::from_utf16_lossy(&entry.name))),
    }
}

/// Checks the name of a new storage or stream. The sort order is only known for
/// ASCII and Latin-1 characters.
fn new_name(name: &str) -> Result<Vec<u16>> {
    let units: Vec<u16> = name.encode_utf16().collect();
    if is_valid_name(&units) && units.iter().all(|&unit| unit < 0xFF) {
        Ok(units)
    } else {
        Err(invalid_name(name))
    }
}

fn invalid_name(name: &str) -> Error {
    Error::InvalidArgument {
        reason: format!("invalid or duplicate name in 3rd-party storage store: '{name}'"),
    }
}

fn check_supported_container(data: &[u8]) -> Result<bool> {
    if data.is_empty() {
        return Err(Error::InvalidFormat {
            reason: "input file is empty".to_owned(),
        });
    }
    if is_ole2(data) {
        return Ok(false);
    }
    if is_zip_opc(data) {
        return Err(Error::UnsupportedFormat {
            reason: "ZIP/OPC (3DExperience) format is not yet supported".to_owned(),
        });
    }
    if !is_modern_swx(data) {
        return Err(Error::InvalidFormat {
            reason: "unrecognised SolidWorks container format".to_owned(),
        });
    }
    Ok(true)
}

/// Lists all simple 3rd-party stream names (`ThirdPty/<name>`) in a modern or OLE2 file.
pub(crate) fn list_third_party_streams_from_bytes(data: &[u8]) -> Result<Vec<String>> {
    let is_modern = check_supported_container(data)?;
    let mut names = BTreeSet::new();
    if is_modern {
        let all = list_modern_stream_names(data).ok_or_else(|| Error::InvalidFormat {
            reason: "failed to list streams in modern SolidWorks container".to_owned(),
        })?;
        for full in all {
            if let Some(rest) = full.strip_prefix(THIRD_PARTY_PREFIX)
                && !rest.is_empty()
            {
                names.insert(rest.to_owned());
            }
        }
    } else {
        let mut streams = StreamMap::new();
        if !parse_ole2_format(data, &mut streams) {
            return Err(Error::InvalidFormat {
                reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
            });
        }
        for full in streams.keys() {
            if let Some(rest) = full.strip_prefix(THIRD_PARTY_PREFIX)
                && !rest.is_empty()
            {
                names.insert(rest.to_owned());
            }
        }
    }
    Ok(names.into_iter().collect())
}

/// Reads a single simple 3rd-party stream (`ThirdPty/<name>`) on demand.
pub(crate) fn read_third_party_stream_from_bytes(
    data: &[u8],
    name: &str,
) -> Result<Option<Vec<u8>>> {
    validate_third_party_name(name)?;
    let is_modern = check_supported_container(data)?;
    let full_name = format!("{THIRD_PARTY_PREFIX}{name}");
    if is_modern {
        Ok(read_single_modern_stream(data, &full_name))
    } else {
        let mut streams = StreamMap::new();
        if !parse_ole2_format(data, &mut streams) {
            return Err(Error::InvalidFormat {
                reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
            });
        }
        Ok(streams.remove(&full_name))
    }
}

fn load_all_storage_stores_from_bytes(data: &[u8]) -> Result<BTreeMap<String, StoreEntries>> {
    if check_supported_container(data)? {
        let blob = read_single_modern_stream(data, THIRD_PARTY_STORE_STREAM);
        return stores_to_map(&decode_stores(blob.as_deref())?);
    }

    let mut streams = StreamMap::new();
    if !parse_ole2_format(data, &mut streams) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
        });
    }
    let blob = streams.get(THIRD_PARTY_STORE_STREAM).map(Vec::as_slice);
    let mut stores = stores_to_map(&decode_stores(blob)?)?;
    for (k, v) in streams {
        if let Some((store, path)) = k
            .strip_prefix(LEGACY_STORE_PREFIX)
            .and_then(|rest| rest.split_once('/'))
            && store != "ThirdPtySTGStore"
        {
            stores
                .entry(store.to_owned())
                .or_default()
                .entry(path.to_owned())
                .or_insert(v);
        }
    }
    Ok(stores)
}

/// Lists all 3rd-party storage store names (`Get3rdPartyStorageStore`) in a modern or OLE2 file.
pub(crate) fn list_third_party_storage_stores_from_bytes(data: &[u8]) -> Result<Vec<String>> {
    Ok(load_all_storage_stores_from_bytes(data)?
        .into_keys()
        .collect())
}

/// Reads all substreams belonging to `store_name` from `ThirdPtyStore/ThirdPtySTGStore`.
pub(crate) fn read_third_party_storage_store_from_bytes(
    data: &[u8],
    store_name: &str,
) -> Result<Option<StoreEntries>> {
    let stores = load_all_storage_stores_from_bytes(data)?;
    Ok(find_store(&stores, store_name).cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(paths: &[&str]) -> StoreEntries {
        paths
            .iter()
            .map(|p| ((*p).to_owned(), Vec::new()))
            .collect()
    }

    #[test]
    fn edits_keep_foreign_stores_unchanged() {
        let foreign = [
            "\u{5}SummaryInformation",
            "data__ZLB",
            "data__Zip",
            "Empty/",
            "Sub/Größe",
        ];
        let mut root = decode_stores(None).unwrap();
        set_store(&mut root, "Größe", entries(&foreign)).unwrap();
        set_store(&mut root, "Mine", entries(&["a"])).unwrap();
        let mut root = decode_stores(Some(&encode_stores(&root).unwrap())).unwrap();
        set_store(&mut root, "MINE", entries(&["b"])).unwrap();
        let map = stores_to_map(&root).unwrap();
        assert_eq!(map.keys().collect::<Vec<_>>(), ["Größe", "Mine"]);
        assert_eq!(find_store(&map, "gRÖßE"), Some(&entries(&foreign)));
        assert_eq!(find_store(&map, "Mine"), Some(&entries(&["b"])));

        assert!(remove_store(&mut root, "mine").unwrap());
        assert!(!remove_store(&mut root, "mine").unwrap());
        assert_eq!(stores_to_map(&root).unwrap().len(), 1);
    }

    #[test]
    fn rejects_invalid_and_duplicate_names() {
        let mut root = decode_stores(None).unwrap();
        let too_long = "x".repeat(32);
        for name in ["", "a/b", "a\\b", "a:b", "a!b", "a\0", "ÿ", "中", &too_long] {
            assert!(set_store(&mut root, name, entries(&[])).is_err(), "{name}");
        }
        for paths in [
            &["a", "A"][..],
            &["a", "a/b"],
            &["a/b", "A/c"],
            &["/a"],
            &["a//b"],
            &[""],
        ] {
            assert!(
                set_store(&mut root, "Store", entries(paths)).is_err(),
                "{paths:?}"
            );
        }
        assert!(root.children().is_empty());
    }

    #[test]
    fn rejects_damaged_stores() {
        let mut root = decode_stores(None).unwrap();
        set_store(&mut root, "Store", entries(&["a"])).unwrap();
        let blob = encode_stores(&root).unwrap();
        assert!(decode_stores(blob.get(..blob.len() - 1)).is_err());
        assert!(decode_stores(Some(&[1, 2])).is_err());
    }
}
