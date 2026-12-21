//! SolidWorks DocumentManager-compatible 3rd-party stream and storage helpers.
//!
//! SolidWorks stores add-in 3rd-party data in two locations:
//! - `Get3rdPartyStorage(name)` -> raw bytes in `ThirdPty/<name>`
//! - `Get3rdPartyStorageStore(store)` -> embedded OLE2/CFB image prefixed with a
//!   4-byte little-endian byte length in `ThirdPtyStore/ThirdPtySTGStore`
//!   (or direct substreams under `ThirdPtyStore/<store>/...` in legacy OLE2 files).

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Error, Result};
use crate::internal::byte_reader::read_u32_le_at;
use crate::internal::modern_parser::{
    is_modern_swx, is_zip_opc, list_modern_stream_names, read_single_modern_stream,
};
use crate::internal::ole2_parser::{is_ole2, parse_ole2_format};
use crate::internal::ole2_writer::build_ole2_cfb;
use crate::internal::stream_store::StreamMap;

pub(crate) const THIRD_PARTY_PREFIX: &str = "ThirdPty/";
pub(crate) const THIRD_PARTY_STORE_STREAM: &str = "ThirdPtyStore/ThirdPtySTGStore";
const LEGACY_STORE_PREFIX: &str = "ThirdPtyStore/";

/// Validates a single 3rd-party stream or top-level storage store name.
pub(crate) fn validate_third_party_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(Error::InvalidArgument {
            reason: "3rd-party stream/store name must not be empty or relative".to_owned(),
        });
    }
    if name
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '!') || u32::from(c) < 0x20 || u32::from(c) > 0x7E)
    {
        return Err(Error::InvalidArgument {
            reason: format!("invalid 3rd-party stream/store name '{name}'"),
        });
    }
    Ok(())
}

/// Decodes `ThirdPtyStore/ThirdPtySTGStore` into a map of `"<store>/<subpath>" -> bytes`.
pub(crate) fn decode_storage_store_blob(blob: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    if blob.is_empty() {
        return Ok(BTreeMap::new());
    }
    let cfb_slice = if is_ole2(blob) {
        blob
    } else if blob.len() >= 4 {
        let len = usize::try_from(read_u32_le_at(blob, 0).unwrap_or(0)).unwrap_or(0);
        let tail = blob.get(4..).unwrap_or(&[]);
        let bounded = if len > 0 && len <= tail.len() {
            tail.get(..len).unwrap_or(tail)
        } else {
            tail
        };
        if !is_ole2(bounded) {
            return Err(Error::InvalidFormat {
                reason: "ThirdPtySTGStore does not contain a valid OLE2/CFB image".to_owned(),
            });
        }
        bounded
    } else {
        return Err(Error::InvalidFormat {
            reason: "ThirdPtySTGStore stream is truncated".to_owned(),
        });
    };

    let mut streams = StreamMap::new();
    if !parse_ole2_format(cfb_slice, &mut streams) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse embedded OLE2/CFB in ThirdPtySTGStore".to_owned(),
        });
    }
    Ok(streams.into_iter().collect())
}

/// Encodes `"<store>/<subpath>" -> bytes` into `[u32 LE length] + OLE2/CFB`.
pub(crate) fn encode_storage_store_blob(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let cfb = build_ole2_cfb(entries)?;
    let len_u32 = u32::try_from(cfb.len()).map_err(|_| Error::ResourceLimit {
        reason: "ThirdPtySTGStore exceeds 4 GiB".to_owned(),
    })?;
    let mut out = Vec::with_capacity(4usize.saturating_add(cfb.len()));
    out.extend_from_slice(&len_u32.to_le_bytes());
    out.extend_from_slice(&cfb);
    Ok(out)
}

/// Extracts all top-level store names from a decoded `ThirdPtySTGStore` map.
pub(crate) fn store_names_from_map(all_entries: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let mut names = BTreeSet::new();
    for path in all_entries.keys() {
        if let Some((store, _)) = path.split_once('/')
            && !store.is_empty()
        {
            names.insert(store.to_owned());
        }
    }
    names.into_iter().collect()
}

/// Extracts relative substreams for `store_name` from a decoded `ThirdPtySTGStore` map.
pub(crate) fn extract_store_from_map(
    all_entries: &BTreeMap<String, Vec<u8>>,
    store_name: &str,
) -> Option<BTreeMap<String, Vec<u8>>> {
    let prefix = format!("{store_name}/");
    let mut sub = BTreeMap::new();
    for (k, v) in all_entries {
        if let Some(rel) = k.strip_prefix(&prefix) {
            sub.insert(rel.to_owned(), v.clone());
        }
    }
    if sub.is_empty() { None } else { Some(sub) }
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

fn load_all_storage_stores_from_bytes(data: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let is_modern = check_supported_container(data)?;
    if is_modern {
        let Some(blob) = read_single_modern_stream(data, THIRD_PARTY_STORE_STREAM) else {
            return Ok(BTreeMap::new());
        };
        return decode_storage_store_blob(&blob);
    }

    let mut streams = StreamMap::new();
    if !parse_ole2_format(data, &mut streams) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
        });
    }
    let mut combined = BTreeMap::new();
    if let Some(blob) = streams.get(THIRD_PARTY_STORE_STREAM) {
        combined = decode_storage_store_blob(blob)?;
    }
    for (k, v) in streams {
        if let Some(rest) = k.strip_prefix(LEGACY_STORE_PREFIX)
            && rest.contains('/')
            && !rest.starts_with("ThirdPtySTGStore/")
        {
            combined.entry(rest.to_owned()).or_insert(v);
        }
    }
    Ok(combined)
}

/// Lists all 3rd-party storage store names (`Get3rdPartyStorageStore`) in a modern or OLE2 file.
pub(crate) fn list_third_party_storage_stores_from_bytes(data: &[u8]) -> Result<Vec<String>> {
    let all = load_all_storage_stores_from_bytes(data)?;
    Ok(store_names_from_map(&all))
}

/// Reads all substreams belonging to `store_name` from `ThirdPtyStore/ThirdPtySTGStore`.
pub(crate) fn read_third_party_storage_store_from_bytes(
    data: &[u8],
    store_name: &str,
) -> Result<Option<BTreeMap<String, Vec<u8>>>> {
    validate_third_party_name(store_name)?;
    let all = load_all_storage_stores_from_bytes(data)?;
    Ok(extract_store_from_map(&all, store_name))
}
