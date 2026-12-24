//! DocumentManager-style editor for modifying modern SolidWorks (2015+) files in place.
//!
//! [`SwxEditor`] loads a modern SolidWorks container, allows updating or removing
//! global and configuration-specific custom properties, replacing external document
//! references, or replacing arbitrary streams, and rewrites the file preserving
//! its original outer header and container signature tokens.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};
use crate::internal::cutlist_writer::{
    has_cutlist_item, remove_cutlist_property_xml, upsert_cutlist_property_xml,
};
use crate::internal::modern_writer::ModernEnvelope;
use crate::internal::property_writer::{
    parse_typed_properties_xml, remove_property_xml, upsert_property_xml, validate_xml_text,
};
use crate::internal::reference_writer::{
    replace_compinstancetree_path, replace_header2_path, replace_keywords_path,
    replace_sw_information_path, upsert_replace_ref_stream,
};
use crate::internal::third_party::{
    THIRD_PARTY_PREFIX, THIRD_PARTY_STORE_STREAM, decode_storage_store_blob,
    encode_storage_store_blob, extract_store_from_map, store_names_from_map,
    validate_third_party_name,
};

pub use crate::internal::property_writer::{PropertyValue, TypedProperty};
pub use crate::internal::reference_writer::ReferenceReplacementReport;

/// Target scope for unified property edits on [`SwxEditor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyScope<'a> {
    /// File-level custom properties (`docProps/custom.xml`).
    Global,
    /// Configuration-specific custom properties (`docProps/Config-<n>-Properties.xml`).
    Configuration(i32),
    /// Weldment cut-list item custom properties (`docProps/Config-<n>-Cutlist-Properties.xml`).
    ///
    /// Edits apply to all configurations with this item, see
    /// [`SwxEditor::set_cutlist_property`].
    CutList {
        /// Zero-based index of a configuration that contains the item.
        configuration: i32,
        /// Exact cut-list feature name.
        item_name: &'a str,
    },
}

/// Editable SolidWorks 2015+ document container.
#[derive(Debug, Clone)]
pub struct SwxEditor {
    envelope: ModernEnvelope,
}

impl SwxEditor {
    /// Opens a SolidWorks 2015+ file from disk for editing.
    ///
    /// Note: only modern 2015+ containers are editable. Legacy OLE2/CFB files are
    /// supported for reading via [`crate::SwxDocument::open`] only.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if reading fails, [`Error::UnsupportedFormat`] for
    /// non-modern containers (e.g. OLE2/CFB or ZIP/OPC), or [`Error::InvalidFormat`]
    /// if the container cannot be parsed.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_bytes(&data)
    }

    /// Loads a SolidWorks 2015+ container from raw bytes for editing.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] for non-modern containers or
    /// [`Error::InvalidFormat`] if the buffer is corrupt.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        Ok(Self {
            envelope: ModernEnvelope::from_bytes(data)?,
        })
    }

    /// Sets or inserts a property in the given [`PropertyScope`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`], [`Error::InvalidFormat`], or [`Error::NotFound`]
    /// according to the target scope.
    pub fn set_property(
        &mut self,
        scope: PropertyScope<'_>,
        name: &str,
        value: impl Into<PropertyValue>,
    ) -> Result<()> {
        match scope {
            PropertyScope::Global => self.set_global_property(name, value),
            PropertyScope::Configuration(idx) => self.set_configuration_property(idx, name, value),
            PropertyScope::CutList {
                configuration,
                item_name,
            } => self.set_cutlist_property(configuration, item_name, name, value),
        }
    }

    /// Removes a property from the given [`PropertyScope`], returning `Ok(true)` if removed.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`], [`Error::InvalidFormat`], or [`Error::NotFound`]
    /// according to the target scope.
    pub fn remove_property(&mut self, scope: PropertyScope<'_>, name: &str) -> Result<bool> {
        match scope {
            PropertyScope::Global => self.remove_global_property(name),
            PropertyScope::Configuration(idx) => self.remove_configuration_property(idx, name),
            PropertyScope::CutList {
                configuration,
                item_name,
            } => self.remove_cutlist_property(configuration, item_name, name),
        }
    }

    /// Reads typed file-level custom properties (including formula expressions) from `docProps/custom.xml`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidFormat`] if `docProps/custom.xml` is malformed.
    pub fn typed_global_properties(&self) -> Result<Vec<TypedProperty>> {
        match self.envelope.stream("docProps/custom.xml") {
            Some(bytes) => parse_typed_properties_xml(bytes),
            None => Ok(Vec::new()),
        }
    }

    /// Reads typed configuration-specific custom properties (including formula expressions)
    /// from `docProps/Config-<config_index>-Properties.xml`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `config_index < 0`, or [`Error::InvalidFormat`]
    /// if the configuration property stream is malformed.
    pub fn typed_configuration_properties(&self, config_index: i32) -> Result<Vec<TypedProperty>> {
        if config_index < 0 {
            return Err(Error::InvalidArgument {
                reason: format!("configuration index must be non-negative, got {config_index}"),
            });
        }
        let stream_name = format!("docProps/Config-{config_index}-Properties.xml");
        match self.envelope.stream(&stream_name) {
            Some(bytes) => parse_typed_properties_xml(bytes),
            None => Ok(Vec::new()),
        }
    }

    /// Sets or inserts a file-level custom property in `docProps/custom.xml`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `name` is empty.
    pub fn set_global_property(
        &mut self,
        name: &str,
        value: impl Into<PropertyValue>,
    ) -> Result<()> {
        let existing = self.envelope.stream("docProps/custom.xml");
        let updated = upsert_property_xml(existing, false, name, &value.into())?;
        self.envelope.set_stream("docProps/custom.xml", updated)
    }

    /// Removes a file-level custom property from `docProps/custom.xml`.
    ///
    /// Returns `Ok(true)` if the property existed and was removed, or `Ok(false)` if absent.
    ///
    /// # Errors
    /// Returns [`Error::InvalidFormat`] if `docProps/custom.xml` is unreadable, or
    /// [`Error::InvalidArgument`] if updating the stream fails.
    pub fn remove_global_property(&mut self, name: &str) -> Result<bool> {
        let Some(existing) = self.envelope.stream("docProps/custom.xml") else {
            return Ok(false);
        };
        let Some(updated) = remove_property_xml(existing, false, name)? else {
            return Ok(false);
        };
        self.envelope.set_stream("docProps/custom.xml", updated)?;
        Ok(true)
    }

    /// Sets or inserts a configuration-specific custom property in
    /// `docProps/Config-<config_index>-Properties.xml`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `config_index < 0` or `name` is empty.
    pub fn set_configuration_property(
        &mut self,
        config_index: i32,
        name: &str,
        value: impl Into<PropertyValue>,
    ) -> Result<()> {
        if config_index < 0 {
            return Err(Error::InvalidArgument {
                reason: format!("configuration index must be non-negative, got {config_index}"),
            });
        }
        let stream_name = format!("docProps/Config-{config_index}-Properties.xml");
        let existing = self.envelope.stream(&stream_name);
        let updated = upsert_property_xml(existing, true, name, &value.into())?;
        self.envelope.set_stream(&stream_name, updated)
    }

    /// Removes a configuration-specific custom property from
    /// `docProps/Config-<config_index>-Properties.xml`.
    ///
    /// Returns `Ok(true)` if the property existed and was removed, or `Ok(false)` if absent.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `config_index < 0`, or [`Error::InvalidFormat`]
    /// if the existing configuration property stream is unreadable.
    pub fn remove_configuration_property(&mut self, config_index: i32, name: &str) -> Result<bool> {
        if config_index < 0 {
            return Err(Error::InvalidArgument {
                reason: format!("configuration index must be non-negative, got {config_index}"),
            });
        }
        let stream_name = format!("docProps/Config-{config_index}-Properties.xml");
        let Some(existing) = self.envelope.stream(&stream_name) else {
            return Ok(false);
        };
        let Some(updated) = remove_property_xml(existing, true, name)? else {
            return Ok(false);
        };
        self.envelope.set_stream(&stream_name, updated)?;
        Ok(true)
    }

    /// Sets or adds custom property `prop_name` on weldment cut-list item `item_name`
    /// of configuration `config_index`.
    ///
    /// The edit also applies to all other configurations with this item: they share
    /// its properties in SolidWorks, which only reads the cut list of the active
    /// configuration. SolidWorks restores values that it determines itself, such as
    /// length, angles and quantity.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `config_index < 0` or a name is empty,
    /// [`Error::NotFound`] if the cut-list stream or item does not exist, or
    /// [`Error::InvalidFormat`] if the existing cut-list XML is malformed.
    pub fn set_cutlist_property(
        &mut self,
        config_index: i32,
        item_name: &str,
        prop_name: &str,
        value: impl Into<PropertyValue>,
    ) -> Result<()> {
        let value = value.into();
        self.edit_cutlists(config_index, item_name, |xml| {
            upsert_cutlist_property_xml(xml, item_name, prop_name, &value).map(Some)
        })?;
        Ok(())
    }

    /// Removes custom property `prop_name` from weldment cut-list item `item_name`
    /// of configuration `config_index` and all other configurations with this item.
    ///
    /// Properties known to the model stay in the XML with a mark, as SolidWorks
    /// would keep them otherwise.
    ///
    /// Returns `Ok(true)` if the property existed and was removed, or `Ok(false)` if absent.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `config_index < 0` or a name is empty,
    /// [`Error::NotFound`] if the cut-list stream or item does not exist, or
    /// [`Error::InvalidFormat`] if the existing cut-list XML is malformed.
    pub fn remove_cutlist_property(
        &mut self,
        config_index: i32,
        item_name: &str,
        prop_name: &str,
    ) -> Result<bool> {
        self.edit_cutlists(config_index, item_name, |xml| {
            remove_cutlist_property_xml(xml, item_name, prop_name)
        })
    }

    /// Applies `edit` to the cut list of `config_index` and to all others that contain
    /// `item_name`. Returns whether anything changed. No stream changes on errors.
    fn edit_cutlists(
        &mut self,
        config_index: i32,
        item_name: &str,
        edit: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    ) -> Result<bool> {
        if config_index < 0 {
            return Err(Error::InvalidArgument {
                reason: format!("configuration index must be non-negative, got {config_index}"),
            });
        }
        let stream_name = format!("docProps/Config-{config_index}-Cutlist-Properties.xml");
        let existing = self
            .envelope
            .stream(&stream_name)
            .ok_or_else(|| Error::NotFound {
                reason: format!("cut-list stream '{stream_name}' not found"),
            })?;
        let mut edits = vec![(stream_name.clone(), edit(existing)?)];
        for name in self.envelope.stream_names() {
            if name == stream_name
                || !name.starts_with("docProps/Config-")
                || !name.ends_with("-Cutlist-Properties.xml")
            {
                continue;
            }
            if let Some(xml) = self.envelope.stream(name)
                && has_cutlist_item(xml, item_name)?
            {
                edits.push((name.to_owned(), edit(xml)?));
            }
        }
        let mut changed = false;
        for (name, xml) in edits {
            if let Some(xml) = xml {
                self.envelope.set_stream(&name, xml)?;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn patch_binary_ref_stream(
        &mut self,
        stream_name: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<usize> {
        let Some(bytes) = self.envelope.stream(stream_name) else {
            return Ok(0);
        };
        let (patched, hits) = replace_header2_path(bytes, old_path, new_path);
        if hits > 0 {
            self.envelope.set_stream(stream_name, patched)?;
        }
        Ok(hits)
    }

    /// Replaces external document references matching `old_path` (ASCII case-insensitively)
    /// with `new_path` across XML, header, model-header, display-list, content-manager,
    /// and `ReplaceRef` streams.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `old_path` or `new_path` is empty.
    pub fn replace_external_reference(
        &mut self,
        old_path: &str,
        new_path: &str,
    ) -> Result<ReferenceReplacementReport> {
        if old_path.is_empty() || new_path.is_empty() {
            return Err(Error::InvalidArgument {
                reason: "reference paths must not be empty".to_owned(),
            });
        }
        validate_xml_text("old_path", old_path)?;
        validate_xml_text("new_path", new_path)?;
        let mut report = ReferenceReplacementReport::default();

        if let Some(bytes) = self.envelope.stream("swXmlContents/COMPINSTANCETREE") {
            let (patched, hits) = replace_compinstancetree_path(bytes, old_path, new_path);
            if hits > 0 {
                self.envelope
                    .set_stream("swXmlContents/COMPINSTANCETREE", patched)?;
                report.compinstancetree_hits = hits;
            }
        }
        if let Some(bytes) = self.envelope.stream("swXmlContents/KeyWords") {
            let (patched, hits) = replace_keywords_path(bytes, old_path, new_path);
            if hits > 0 {
                self.envelope
                    .set_stream("swXmlContents/KeyWords", patched)?;
                report.keywords_hits = hits;
            }
        }
        report.header2_hits = self.patch_binary_ref_stream("Header2", old_path, new_path)?;
        let model_headers: Vec<String> = self
            .envelope
            .stream_names()
            .into_iter()
            .filter(|n| n.starts_with("Contents/Config-") && n.ends_with("-ModelHeader"))
            .map(ToOwned::to_owned)
            .collect();
        for name in model_headers {
            let hits = self.patch_binary_ref_stream(&name, old_path, new_path)?;
            report.model_header_hits = report.model_header_hits.saturating_add(hits);
        }
        report.display_lists_hits =
            self.patch_binary_ref_stream("Contents/DisplayLists", old_path, new_path)?;
        report.doc_content_mgr_hits = self.patch_binary_ref_stream(
            "SwDocContentMgr/SwDocContentMgrInfo",
            old_path,
            new_path,
        )?;
        report.definition_hits =
            self.patch_binary_ref_stream("Contents/Definition", old_path, new_path)?;
        report.vblists_hits =
            self.patch_binary_ref_stream("Contents/VBLists", old_path, new_path)?;
        if let Some(bytes) = self.envelope.stream("docProps/ISolidWorksInformation.xml") {
            let (patched, hits) = replace_sw_information_path(bytes, old_path, new_path);
            if hits > 0 {
                self.envelope
                    .set_stream("docProps/ISolidWorksInformation.xml", patched)?;
                report.sw_info_hits = hits;
            }
        }
        self.upsert_replace_ref(old_path, new_path, &mut report)?;

        Ok(report)
    }

    fn upsert_replace_ref(
        &mut self,
        old_path: &str,
        new_path: &str,
        report: &mut ReferenceReplacementReport,
    ) -> Result<()> {
        let existing_rr = self.envelope.stream("SwDocMgrTempStorage/ReplaceRef");
        if existing_rr.is_some() || report.total() > 0 {
            let (patched, hits) = upsert_replace_ref_stream(existing_rr, old_path, new_path);
            if hits > 0 {
                if patched.len() == 4 && patched == [0, 0, 0, 0] {
                    self.envelope
                        .remove_stream("SwDocMgrTempStorage/ReplaceRef");
                } else {
                    self.envelope
                        .set_stream("SwDocMgrTempStorage/ReplaceRef", patched)?;
                }
                report.replace_ref_hits = hits;
            }
        }
        Ok(())
    }

    /// Returns the uncompressed bytes of stream `name`, if present.
    #[must_use]
    pub fn stream(&self, name: &str) -> Option<&[u8]> {
        self.envelope.stream(name)
    }

    /// Lists all stream names in container order.
    #[must_use]
    pub fn stream_names(&self) -> Vec<&str> {
        self.envelope.stream_names()
    }

    /// Replaces or inserts the raw uncompressed payload of stream `name`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `name` is not a valid printable ASCII stream name.
    pub fn set_stream(&mut self, name: &str, payload: Vec<u8>) -> Result<()> {
        self.envelope.set_stream(name, payload)
    }

    /// Removes stream `name`, returning `true` if it existed.
    pub fn remove_stream(&mut self, name: &str) -> bool {
        self.envelope.remove_stream(name)
    }

    /// Lists all simple 3rd-party stream names (`ThirdPty/<name>`).
    #[must_use]
    pub fn third_party_stream_names(&self) -> Vec<&str> {
        self.envelope
            .stream_names()
            .into_iter()
            .filter_map(|n| n.strip_prefix(THIRD_PARTY_PREFIX))
            .filter(|n| !n.is_empty())
            .collect()
    }

    /// Returns the raw bytes of simple 3rd-party stream `name` (`ThirdPty/<name>`),
    /// matching `ISwDMDocument.Get3rdPartyStorage`.
    #[must_use]
    pub fn third_party_stream(&self, name: &str) -> Option<&[u8]> {
        self.envelope.stream(&format!("{THIRD_PARTY_PREFIX}{name}"))
    }

    /// Creates or replaces simple 3rd-party stream `name` (`ThirdPty/<name>`),
    /// matching `ISwDMDocument.Get3rdPartyStorage(name, true)`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `name` is invalid.
    pub fn set_third_party_stream(&mut self, name: &str, payload: Vec<u8>) -> Result<()> {
        validate_third_party_name(name)?;
        self.envelope
            .set_stream(&format!("{THIRD_PARTY_PREFIX}{name}"), payload)
    }

    /// Removes simple 3rd-party stream `name` (`ThirdPty/<name>`), matching
    /// `ISwDMDocument.Delete3rdPartyStorage`. Returns `true` if it existed.
    pub fn remove_third_party_stream(&mut self, name: &str) -> bool {
        self.envelope
            .remove_stream(&format!("{THIRD_PARTY_PREFIX}{name}"))
    }

    /// Lists all top-level 3rd-party storage store names inside `ThirdPtyStore/ThirdPtySTGStore`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidFormat`] if an existing `ThirdPtySTGStore` stream is malformed.
    pub fn third_party_storage_store_names(&self) -> Result<Vec<String>> {
        let Some(blob) = self.envelope.stream(THIRD_PARTY_STORE_STREAM) else {
            return Ok(Vec::new());
        };
        let all = decode_storage_store_blob(blob)?;
        Ok(store_names_from_map(&all))
    }

    /// Reads all substreams belonging to 3rd-party storage `store_name`
    /// (`ISwDMDocument.Get3rdPartyStorageStore`) as relative paths (`"SubA"`, `"Nested/SubB"`).
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `store_name` is invalid, or
    /// [`Error::InvalidFormat`] if `ThirdPtySTGStore` is malformed.
    pub fn third_party_storage_store(
        &self,
        store_name: &str,
    ) -> Result<Option<BTreeMap<String, Vec<u8>>>> {
        validate_third_party_name(store_name)?;
        let Some(blob) = self.envelope.stream(THIRD_PARTY_STORE_STREAM) else {
            return Ok(None);
        };
        let all = decode_storage_store_blob(blob)?;
        Ok(extract_store_from_map(&all, store_name))
    }

    /// Creates or replaces 3rd-party storage `store_name` inside `ThirdPtyStore/ThirdPtySTGStore`,
    /// matching `ISwDMDocument.Get3rdPartyStorageStore(store_name, true)`.
    ///
    /// Keys in `entries` are relative paths inside `store_name` (e.g. `"SubA"`, `"Nested/SubB"`).
    /// Other stores inside `ThirdPtySTGStore` are preserved.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `store_name`, `entries` (empty), or any relative
    /// path is invalid, [`Error::InvalidFormat`] if an existing `ThirdPtySTGStore` is malformed,
    /// or [`Error::ResourceLimit`] if the embedded CFB exceeds limits.
    pub fn set_third_party_storage_store(
        &mut self,
        store_name: &str,
        entries: BTreeMap<String, Vec<u8>>,
    ) -> Result<()> {
        validate_third_party_name(store_name)?;
        if entries.is_empty() {
            return Err(Error::InvalidArgument {
                reason: "3rd-party storage store must contain at least one stream".to_owned(),
            });
        }
        let mut all = match self.envelope.stream(THIRD_PARTY_STORE_STREAM) {
            Some(blob) => decode_storage_store_blob(blob)?,
            None => BTreeMap::new(),
        };
        let prefix = format!("{store_name}/");
        all.retain(|k, _| !k.starts_with(&prefix));
        for (rel_path, data) in entries {
            all.insert(format!("{prefix}{rel_path}"), data);
        }
        let encoded = encode_storage_store_blob(&all)?;
        self.envelope.set_stream(THIRD_PARTY_STORE_STREAM, encoded)
    }

    /// Removes 3rd-party storage `store_name` from `ThirdPtyStore/ThirdPtySTGStore`,
    /// matching `ISwDMDocument.Delete3rdPartyStorageStore`.
    ///
    /// Returns `Ok(true)` if the store existed and was removed, or `Ok(false)` if absent.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] if `store_name` is invalid, or
    /// [`Error::InvalidFormat`] if `ThirdPtySTGStore` is malformed.
    pub fn remove_third_party_storage_store(&mut self, store_name: &str) -> Result<bool> {
        validate_third_party_name(store_name)?;
        let Some(blob) = self.envelope.stream(THIRD_PARTY_STORE_STREAM) else {
            return Ok(false);
        };
        let mut all = decode_storage_store_blob(blob)?;
        let prefix = format!("{store_name}/");
        let before = all.len();
        all.retain(|k, _| !k.starts_with(&prefix));
        if all.len() == before {
            return Ok(false);
        }
        if all.is_empty() {
            self.envelope.remove_stream(THIRD_PARTY_STORE_STREAM);
        } else {
            let encoded = encode_storage_store_blob(&all)?;
            self.envelope
                .set_stream(THIRD_PARTY_STORE_STREAM, encoded)?;
        }
        Ok(true)
    }

    /// Serializes the edited container back into a valid SolidWorks 2015+ byte stream.
    ///
    /// # Errors
    /// Returns [`Error::ResourceLimit`] or [`Error::Decompression`] if serialization fails.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.envelope.to_bytes()
    }

    /// Writes the edited container to `path` on disk atomically.
    ///
    /// Writes to a sibling temporary file in the destination directory, calls
    /// `sync_all`, preserves existing file permissions when possible, and replaces
    /// `path` without truncating the original file on write failure.
    ///
    /// # Errors
    /// Returns [`Error::Io`] if writing, syncing, or replacing fails, or
    /// serialization errors from [`Self::to_bytes`].
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let bytes = self.to_bytes()?;
        atomic_write_file(path.as_ref(), &bytes)
    }
}

fn next_temp_path(target: &Path, suffix: &str) -> PathBuf {
    // Relaxed ordering suffices: only uniqueness across concurrent saves is required.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("openswx");
    dir.join(format!(".{file_name}.{pid}.{seq}.{suffix}"))
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp_path = next_temp_path(path, "tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|source| Error::Io {
            path: tmp_path.clone(),
            source,
        })?;

    if let Err(source) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        // Best-effort cleanup of the incomplete temporary file before returning the I/O error.
        drop(std::fs::remove_file(&tmp_path));
        return Err(Error::Io {
            path: tmp_path,
            source,
        });
    }
    drop(file);

    if let Ok(meta) = std::fs::metadata(path) {
        let perms = meta.permissions();
        if !perms.readonly() {
            // Best-effort preservation of writable mode bits; ignore unsupported FS errors.
            drop(std::fs::set_permissions(&tmp_path, perms));
        }
    }

    if let Err(source) = replace_file_safely(&tmp_path, path) {
        // Best-effort cleanup of the staged temporary file on replacement failure.
        drop(std::fs::remove_file(&tmp_path));
        return Err(Error::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file_safely(tmp_path: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(tmp_path, target)
}

#[cfg(windows)]
fn replace_file_safely(tmp_path: &Path, target: &Path) -> std::io::Result<()> {
    if !target.exists() {
        return std::fs::rename(tmp_path, target);
    }
    let backup_path = next_temp_path(target, "bak");
    std::fs::rename(target, &backup_path)?;
    match std::fs::rename(tmp_path, target) {
        Ok(()) => {
            // Best-effort removal of the backup file after successful replacement.
            drop(std::fs::remove_file(&backup_path));
            Ok(())
        }
        Err(err) => {
            // Best-effort rollback so the original file is restored on rename failure.
            drop(std::fs::rename(&backup_path, target));
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::SwxDocument;
    use crate::types::DocumentType;

    #[test]
    fn cutlist_edits_apply_to_all_configurations_with_the_item() {
        let name = |n: i32| format!("docProps/Config-{n}-Cutlist-Properties.xml");
        let cut_list = |item: &str| {
            format!(
                r#"<Configuration><Feature Name="{item}"><CustomProperty Name="No" Description="1" Type="Text">1</CustomProperty></Feature></Configuration>"#
            )
            .into_bytes()
        };
        let mut env = ModernEnvelope::new_synthetic();
        for (n, item) in [(0, "Tube"), (1, "Plate"), (2, "Tube")] {
            env.set_stream(&name(n), cut_list(item)).unwrap();
        }
        let mut editor = SwxEditor { envelope: env };
        editor.set_cutlist_property(2, "Tube", "No", "8").unwrap();
        assert_eq!(editor.stream(&name(0)), editor.stream(&name(2)));
        assert!(
            String::from_utf8_lossy(editor.stream(&name(0)).unwrap())
                .contains(">8</CustomProperty>")
        );
        assert_eq!(editor.stream(&name(1)), Some(cut_list("Plate").as_slice()));
        assert!(matches!(
            editor.set_cutlist_property(1, "Tube", "No", "9"),
            Err(Error::NotFound { .. })
        ));

        // An error in one configuration leaves the others unchanged.
        let before = editor.stream(&name(0)).unwrap().to_vec();
        let plate = editor.stream(&name(1)).unwrap().to_vec();
        editor
            .set_stream(&name(1), b"<Configuration>".to_vec())
            .unwrap();
        assert!(editor.remove_cutlist_property(2, "Tube", "No").is_err());
        assert_eq!(editor.stream(&name(0)), Some(before.as_slice()));

        editor.set_stream(&name(1), plate).unwrap();
        assert!(editor.remove_cutlist_property(2, "Tube", "No").unwrap());
        assert!(!editor.remove_cutlist_property(0, "Tube", "No").unwrap());
    }

    #[test]
    fn editor_updates_properties_and_references_end_to_end() {
        let mut env = ModernEnvelope::new_synthetic();
        env.set_stream("_MO_VERSION_15000/Header", b"v15".to_vec())
            .unwrap();
        env.set_stream(
            "swXmlContents/COMPINSTANCETREE",
            br#"<swSolidWorks>
  <swHeader>
    <swFile id="0" swPath="C:\Assy\Top.SLDASM"/>
    <swFile id="1" swPath="C:\Parts\Bolt.SLDPRT"/>
  </swHeader>
  <swModelList>
    <swModel id="m0" swFileRef="0" swConfigurationId="0" swConfigurationName="Default">
      <swReference swName="Bolt-1" swModelRef="m1" swSuppressed="NO" swHidden="NO" swExcludeFromBOM="NO"/>
    </swModel>
    <swModel id="m1" swFileRef="1" swConfigurationId="0" swConfigurationName="Default"/>
  </swModelList>
</swSolidWorks>"#
                .to_vec(),
        )
        .unwrap();

        let original_bytes = env.to_bytes().unwrap();
        let mut editor = SwxEditor::from_bytes(&original_bytes).unwrap();
        editor.set_global_property("Author", "Alice").unwrap();
        editor
            .set_configuration_property(0, "PartNumber", "PN-100")
            .unwrap();
        let report = editor
            .replace_external_reference(r"C:\Parts\Bolt.SLDPRT", r"D:\Vault\Bolt_RevB.SLDPRT")
            .unwrap();
        assert_eq!(report.compinstancetree_hits, 1);
        assert_eq!(report.replace_ref_hits, 1);
        assert_eq!(report.total(), 2);

        let saved = editor.to_bytes().unwrap();
        let doc = SwxDocument::from_bytes(&saved, DocumentType::Assembly).unwrap();
        assert_eq!(
            doc.global_properties().get("Author").map(String::as_str),
            Some("Alice")
        );
        assert_eq!(doc.configurations().len(), 1);
        assert_eq!(
            doc.configurations()[0]
                .properties
                .get("PartNumber")
                .map(String::as_str),
            Some("PN-100")
        );
        assert_eq!(
            doc.configurations()[0].components[0].path,
            r"D:\Vault\Bolt_RevB.SLDPRT"
        );
    }
}
