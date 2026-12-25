//! Main entry point for parsing SolidWorks (2015+) document metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::container::{ParasolidExtraction, extract_parasolid_streams, inspect_container_bytes};
use crate::drawing::{CachedSheetStreams, read_cached_sheet};
use crate::error::{Error, Result};
use crate::internal::cmgrhdr_reader::{CMgrHdr2Entry, parse_cmgrhdr2};
use crate::internal::metadata_reader::{
    discover_virtual_components, extract_length_unit, extract_preview_bmp,
};
use crate::internal::modern_parser::{
    is_modern_swx, is_zip_opc, parse_modern_metadata_only, read_single_modern_stream,
};
use crate::internal::ole2_parser::{is_ole2, parse_ole2_format};
use crate::internal::oleps_reader::{parse_oleps_summary_info, parse_oleps_user_defined};
use crate::internal::property_writer::{TypedProperty, parse_typed_properties_xml};
use crate::internal::reference_reader::extract_utf16_cad_references;
use crate::internal::sheet_name_reader::parse_sheet_names;
use crate::internal::stream_store::{StreamMap, get_stream};
use crate::internal::third_party::{
    list_third_party_storage_stores_from_bytes, list_third_party_streams_from_bytes,
    read_third_party_storage_store_from_bytes, read_third_party_stream_from_bytes,
};
use crate::internal::xml_readers::{
    parse_bounding_box, parse_components, parse_config_names, parse_core_xml, parse_cutlist_xml,
    parse_keywords_xml, parse_mass_prop_string, parse_mass_properties, parse_property_xml,
    parse_sw_information,
};
use crate::svg_writer::{SvgOptions, write_sheet_svg};
use crate::types::{
    Component, Configuration, Document, DocumentType, LengthUnit, Sheet, VirtualComponent,
};

const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Parses a SolidWorks document file and exposes its extracted metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct SwxDocument {
    doc: Document,
}

impl SwxDocument {
    /// Opens and parses a SolidWorks file (`.SLDPRT`, `.SLDASM`, or `.SLDDRW`).
    ///
    /// Supports reading both modern 2015+ containers and legacy pre-2015 OLE2/CFB
    /// containers. (In-place editing via [`crate::SwxEditor`] is supported for
    /// modern 2015+ containers only.)
    ///
    /// # Errors
    /// Returns [`Error::Io`] if the file cannot be read, [`Error::UnsupportedFormat`]
    /// for ZIP/OPC (3DExperience) files, or [`Error::InvalidFormat`] if the file is
    /// empty, unrecognised, or contains no decoded streams.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let doc_type = infer_document_type(path);
        Self::from_bytes(&data, doc_type)
    }

    /// Parses a SolidWorks document (modern 2015+ or legacy OLE2/CFB) from raw file
    /// bytes with an explicit [`DocumentType`].
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] for ZIP/OPC (3DExperience) files,
    /// or [`Error::InvalidFormat`] if the buffer is empty, unrecognised, or has no streams.
    pub fn from_bytes(data: &[u8], doc_type: DocumentType) -> Result<Self> {
        if data.is_empty() {
            return Err(Error::InvalidFormat {
                reason: "input file is empty".to_owned(),
            });
        }
        let streams = parse_file_streams(data)?;
        if streams.is_empty() {
            return Err(Error::InvalidFormat {
                reason: "no streams found in SolidWorks file".to_owned(),
            });
        }

        let mut doc = Document {
            doc_type,
            version: extract_version(&streams),
            global_properties: extract_global_properties(&streams),
            preview_png: get_preview_png(&streams, "PreviewPNG"),
            preview_bmp: extract_preview_bmp(&streams),
            length_unit: extract_length_unit(&streams),
            ..Document::default()
        };

        if doc.doc_type == DocumentType::Drawing {
            doc.sheets = build_sheets(&streams);
            doc.replacement_references = extract_utf16_cad_references(get_stream(
                &streams,
                "SwDocMgrTempStorage/ReplaceRef",
            ));
            doc.header_references = extract_utf16_cad_references(get_stream(&streams, "Header2"));
        } else {
            doc.configurations = build_all_configurations(&streams, doc.version, doc.doc_type);
            if doc.doc_type == DocumentType::Assembly {
                let all_comps: Vec<Component> = doc
                    .configurations
                    .iter()
                    .flat_map(|c| c.components.iter().cloned())
                    .collect();
                doc.virtual_components = discover_virtual_components(&streams, &all_comps);
            }
        }

        Ok(Self { doc })
    }

    /// Returns the parsed [`Document`].
    #[must_use]
    pub const fn doc(&self) -> &Document {
        &self.doc
    }

    /// Consumes the wrapper and returns the owned [`Document`].
    #[must_use]
    pub fn into_doc(self) -> Document {
        self.doc
    }

    /// Returns the document type.
    #[must_use]
    pub const fn doc_type(&self) -> DocumentType {
        self.doc.doc_type
    }

    /// Returns the internal SolidWorks model version number (`0` if absent).
    #[must_use]
    pub const fn version(&self) -> i32 {
        self.doc.version
    }

    /// Returns file-level custom properties.
    #[must_use]
    pub const fn global_properties(&self) -> &BTreeMap<String, String> {
        &self.doc.global_properties
    }

    /// Returns parsed configurations (empty for drawings).
    #[must_use]
    pub fn configurations(&self) -> &[Configuration] {
        &self.doc.configurations
    }

    /// Returns parsed drawing sheets (empty for parts and assemblies).
    #[must_use]
    pub fn sheets(&self) -> &[Sheet] {
        &self.doc.sheets
    }

    /// Returns the document-level preview PNG bytes (empty if absent).
    #[must_use]
    pub fn preview_png(&self) -> &[u8] {
        &self.doc.preview_png
    }

    /// Returns the document-level preview BMP/DIB bytes (empty if absent).
    #[must_use]
    pub fn preview_bmp(&self) -> &[u8] {
        &self.doc.preview_bmp
    }

    /// Returns the document's configured linear length unit, when determinable.
    #[must_use]
    pub const fn length_unit(&self) -> Option<LengthUnit> {
        self.doc.length_unit
    }

    /// Returns embedded virtual components discovered in an assembly document.
    #[must_use]
    pub fn virtual_components(&self) -> &[VirtualComponent] {
        &self.doc.virtual_components
    }

    /// Looks up a file-level custom property by exact name.
    #[must_use]
    pub fn global_property(&self, name: &str) -> Option<&str> {
        self.doc.global_properties.get(name).map(String::as_str)
    }

    /// Looks up a configuration by name (ASCII case-insensitive, matching SolidWorks).
    #[must_use]
    pub fn configuration_by_name(&self, name: &str) -> Option<&Configuration> {
        self.doc
            .configurations
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// Looks up a configuration by its zero-based `Config-N` index.
    #[must_use]
    pub fn configuration_by_index(&self, index: i32) -> Option<&Configuration> {
        self.doc.configurations.iter().find(|c| c.index == index)
    }

    /// Looks up a configuration-specific custom property by configuration name
    /// (ASCII case-insensitive) and exact property name.
    #[must_use]
    pub fn configuration_property(&self, config_name: &str, prop_name: &str) -> Option<&str> {
        self.configuration_by_name(config_name)?
            .properties
            .get(prop_name)
            .map(String::as_str)
    }

    /// Looks up a drawing sheet by name (ASCII case-insensitive).
    #[must_use]
    pub fn sheet_by_name(&self, name: &str) -> Option<&Sheet> {
        self.doc
            .sheets
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Reads typed file-level custom properties (including formula expressions) on demand
    /// from a modern 2015+ SolidWorks file.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn read_typed_global_properties(path: impl AsRef<Path>) -> Result<Vec<TypedProperty>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::read_typed_global_properties_from_bytes(&data)
    }

    /// Reads typed file-level custom properties from raw modern 2015+ bytes.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] or [`Error::InvalidFormat`].
    pub fn read_typed_global_properties_from_bytes(data: &[u8]) -> Result<Vec<TypedProperty>> {
        read_typed_stream_from_bytes(data, "docProps/custom.xml")
    }

    /// Reads typed configuration-specific custom properties (including formula expressions)
    /// on demand from a modern 2015+ SolidWorks file.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::InvalidArgument`], [`Error::UnsupportedFormat`],
    /// or [`Error::InvalidFormat`].
    pub fn read_typed_configuration_properties(
        path: impl AsRef<Path>,
        config_index: i32,
    ) -> Result<Vec<TypedProperty>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::read_typed_configuration_properties_from_bytes(&data, config_index)
    }

    /// Reads typed configuration-specific custom properties from raw modern 2015+ bytes.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn read_typed_configuration_properties_from_bytes(
        data: &[u8],
        config_index: i32,
    ) -> Result<Vec<TypedProperty>> {
        if config_index < 0 {
            return Err(Error::InvalidArgument {
                reason: format!("configuration index must be non-negative, got {config_index}"),
            });
        }
        read_typed_stream_from_bytes(
            data,
            &format!("docProps/Config-{config_index}-Properties.xml"),
        )
    }

    /// Extracts embedded Parasolid (`PS\0\0`) streams from a SolidWorks part/assembly file.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn extract_parasolid_streams(path: impl AsRef<Path>) -> Result<ParasolidExtraction> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::extract_parasolid_streams_from_bytes(&data)
    }

    /// Extracts embedded Parasolid (`PS\0\0`) streams from raw SolidWorks file bytes.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] or [`Error::InvalidFormat`].
    pub fn extract_parasolid_streams_from_bytes(data: &[u8]) -> Result<ParasolidExtraction> {
        let inspection = inspect_container_bytes(data)?;
        Ok(extract_parasolid_streams(&inspection))
    }

    /// Composes a cached drawing sheet from `path` and renders it directly to SVG.
    ///
    /// Pass `sheet_name = None` to render the first/active sheet.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::UnsupportedFormat`], [`Error::InvalidFormat`],
    /// or [`Error::NotFound`] if the requested sheet cannot be rendered.
    pub fn export_drawing_sheet_svg(
        path: impl AsRef<Path>,
        sheet_name: Option<&str>,
        options: &SvgOptions,
    ) -> Result<String> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::export_drawing_sheet_svg_from_bytes(&data, sheet_name, options)
    }

    /// Composes a cached drawing sheet from raw `.SLDDRW` bytes and renders it to SVG.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`], [`Error::InvalidFormat`], or [`Error::NotFound`].
    pub fn export_drawing_sheet_svg_from_bytes(
        data: &[u8],
        sheet_name: Option<&str>,
        options: &SvgOptions,
    ) -> Result<String> {
        let inspection = inspect_container_bytes(data)?;
        let stream_slice = |name: &str| -> &[u8] {
            inspection
                .streams
                .iter()
                .find(|s| s.selected_as_primary && s.name == name)
                .map_or(&[], |s| s.decoded_data.as_slice())
        };
        let sketch_bitmap = inspection
            .streams
            .iter()
            .find(|s| s.selected_as_primary && s.name.starts_with("Contents/SketchBitmap"))
            .map_or(&[][..], |s| s.decoded_data.as_slice());
        let streams = CachedSheetStreams {
            keywords: stream_slice("swXmlContents/KeyWords"),
            definition: stream_slice("Contents/Definition"),
            vb_lists: stream_slice("Contents/VBLists"),
            tables: stream_slice("swXmlContents/Tables"),
            display_lists: stream_slice("Contents/DisplayLists"),
            sketch_bitmap,
            printing: stream_slice("Contents/Printing"),
        };
        let sheet = read_cached_sheet(&streams, sheet_name.unwrap_or(""))?;
        write_sheet_svg(&sheet, *options)
    }

    /// Lists simple 3rd-party stream names (`ThirdPty/<name>`) on demand without
    /// inflating unrelated streams. Supports both modern 2015+ and legacy OLE2 files.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn list_third_party_streams(path: impl AsRef<Path>) -> Result<Vec<String>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::list_third_party_streams_from_bytes(&data)
    }

    /// Lists simple 3rd-party stream names (`ThirdPty/<name>`) from raw file bytes.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] or [`Error::InvalidFormat`].
    pub fn list_third_party_streams_from_bytes(data: &[u8]) -> Result<Vec<String>> {
        list_third_party_streams_from_bytes(data)
    }

    /// Reads a single simple 3rd-party stream (`ThirdPty/<name>`, matching
    /// `ISwDMDocument.Get3rdPartyStorage`) on demand. Supports modern 2015+ and OLE2 files.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::InvalidArgument`], [`Error::UnsupportedFormat`],
    /// or [`Error::InvalidFormat`].
    pub fn read_third_party_stream(path: impl AsRef<Path>, name: &str) -> Result<Option<Vec<u8>>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::read_third_party_stream_from_bytes(&data, name)
    }

    /// Reads a single simple 3rd-party stream (`ThirdPty/<name>`) from raw file bytes.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn read_third_party_stream_from_bytes(data: &[u8], name: &str) -> Result<Option<Vec<u8>>> {
        read_third_party_stream_from_bytes(data, name)
    }

    /// Lists top-level 3rd-party storage store names (`Get3rdPartyStorageStore`) on demand.
    /// Supports both modern 2015+ and legacy OLE2 files.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn list_third_party_storage_stores(path: impl AsRef<Path>) -> Result<Vec<String>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::list_third_party_storage_stores_from_bytes(&data)
    }

    /// Lists top-level 3rd-party storage store names from raw file bytes.
    ///
    /// # Errors
    /// Returns [`Error::UnsupportedFormat`] or [`Error::InvalidFormat`].
    pub fn list_third_party_storage_stores_from_bytes(data: &[u8]) -> Result<Vec<String>> {
        list_third_party_storage_stores_from_bytes(data)
    }

    /// Reads all substreams belonging to 3rd-party storage `store_name`
    /// (`ISwDMDocument.Get3rdPartyStorageStore`) as relative paths (`"SubA"`, `"Nested/SubB"`).
    /// Supports both modern 2015+ and legacy OLE2 files.
    ///
    /// # Errors
    /// Returns [`Error::Io`], [`Error::InvalidArgument`], [`Error::UnsupportedFormat`],
    /// or [`Error::InvalidFormat`].
    pub fn read_third_party_storage_store(
        path: impl AsRef<Path>,
        store_name: &str,
    ) -> Result<Option<BTreeMap<String, Vec<u8>>>> {
        let path = path.as_ref();
        let data = std::fs::read(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::read_third_party_storage_store_from_bytes(&data, store_name)
    }

    /// Reads all substreams belonging to 3rd-party storage `store_name` from raw file bytes.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`], [`Error::UnsupportedFormat`], or [`Error::InvalidFormat`].
    pub fn read_third_party_storage_store_from_bytes(
        data: &[u8],
        store_name: &str,
    ) -> Result<Option<BTreeMap<String, Vec<u8>>>> {
        read_third_party_storage_store_from_bytes(data, store_name)
    }
}

fn read_typed_stream_from_bytes(data: &[u8], stream_name: &str) -> Result<Vec<TypedProperty>> {
    if data.is_empty() {
        return Err(Error::InvalidFormat {
            reason: "input file is empty".to_owned(),
        });
    }
    if is_zip_opc(data) {
        return Err(Error::UnsupportedFormat {
            reason: "ZIP/OPC (3DExperience) format is not yet supported".to_owned(),
        });
    }
    if is_ole2(data) {
        return Err(Error::UnsupportedFormat {
            reason: "typed OOXML property reads are only available for modern 2015+ containers"
                .to_owned(),
        });
    }
    if !is_modern_swx(data) {
        return Err(Error::InvalidFormat {
            reason: "unrecognised SolidWorks container format".to_owned(),
        });
    }
    match read_single_modern_stream(data, stream_name) {
        Some(bytes) => parse_typed_properties_xml(&bytes),
        None => Ok(Vec::new()),
    }
}

fn extract_global_properties(streams: &StreamMap) -> BTreeMap<String, String> {
    let mut props = BTreeMap::new();
    let custom_span = get_stream(streams, "docProps/custom.xml");
    if !custom_span.is_empty() {
        props = parse_property_xml(custom_span);
    }
    let core_span = get_stream(streams, "docProps/core.xml");
    if !core_span.is_empty() {
        for (k, v) in parse_core_xml(core_span) {
            props.entry(k).or_insert(v);
        }
    }
    let doc_summary = get_stream(streams, "DocumentSummaryInformation");
    if !doc_summary.is_empty() {
        for (k, v) in parse_oleps_user_defined(doc_summary) {
            props.entry(k).or_insert(v);
        }
    }
    let summary = get_stream(streams, "SummaryInformation");
    if !summary.is_empty() {
        for (k, v) in parse_oleps_summary_info(summary) {
            props.entry(k).or_insert(v);
        }
    }
    props
}

fn parse_file_streams(data: &[u8]) -> Result<StreamMap> {
    if is_ole2(data) {
        let mut streams = StreamMap::new();
        if !parse_ole2_format(data, &mut streams) {
            return Err(Error::InvalidFormat {
                reason: "failed to parse legacy OLE2/CFB SolidWorks container".to_owned(),
            });
        }
        return Ok(streams);
    }
    if is_zip_opc(data) {
        return Err(Error::UnsupportedFormat {
            reason: "ZIP/OPC (3DExperience) format is not yet supported".to_owned(),
        });
    }
    if !is_modern_swx(data) {
        return Err(Error::InvalidFormat {
            reason:
                "unrecognised file format (not OLE2, ZIP/OPC, or modern SolidWorks chunk format)"
                    .to_owned(),
        });
    }
    let mut streams = StreamMap::new();
    if !parse_modern_metadata_only(data, &mut streams) {
        return Err(Error::InvalidFormat {
            reason: "failed to parse modern SolidWorks format".to_owned(),
        });
    }
    Ok(streams)
}

fn infer_document_type(path: &Path) -> DocumentType {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_uppercase);
    match ext.as_deref() {
        Some("SLDASM") => DocumentType::Assembly,
        Some("SLDDRW") => DocumentType::Drawing,
        _ => DocumentType::Part,
    }
}

fn extract_version(streams: &StreamMap) -> i32 {
    let mut version = 0i32;
    for name in streams.keys() {
        let Some(rest) = name.strip_prefix("_MO_VERSION_") else {
            continue;
        };
        let Some(slash) = rest.find('/') else {
            continue;
        };
        let Some(digits) = rest.get(..slash) else {
            continue;
        };
        if let Ok(v) = digits.parse::<i32>()
            && v > version
        {
            version = v;
        }
    }
    version
}

fn extract_png(stream_data: &[u8]) -> Vec<u8> {
    let Some(pos) = stream_data
        .windows(PNG_MAGIC.len())
        .position(|w| w == PNG_MAGIC)
    else {
        return Vec::new();
    };
    stream_data.get(pos..).unwrap_or(&[]).to_vec()
}

fn get_preview_png(streams: &StreamMap, stream_name: &str) -> Vec<u8> {
    let span = get_stream(streams, stream_name);
    if span.is_empty() {
        return Vec::new();
    }
    extract_png(span)
}

/// Finds the configuration indices in `docProps/Config-N-*`, `Contents/Config-N*` and the
/// legacy `Config-N-Properties`. Other legacy `Config-N-*` streams can belong to deleted
/// configurations.
fn discover_config_indices(streams: &StreamMap) -> BTreeSet<i32> {
    streams
        .keys()
        .filter_map(|name| {
            if let Some(rest) = name.strip_prefix("Config-") {
                return rest.strip_suffix("-Properties")?.parse().ok();
            }
            let rest = name
                .strip_prefix("docProps/Config-")
                .or_else(|| name.strip_prefix("Contents/Config-"))?;
            rest.split('-').next()?.parse().ok()
        })
        .collect()
}

fn resolve_config_name(
    streams: &StreamMap,
    n: i32,
    compinstancetree_names: &BTreeMap<i32, String>,
    cmgrhdr2_entries: &BTreeMap<i32, CMgrHdr2Entry>,
) -> String {
    if let Some(entry) = cmgrhdr2_entries.get(&n)
        && !entry.name.is_empty()
    {
        return entry.name.clone();
    }
    if let Some(name) = compinstancetree_names.get(&n)
        && !name.is_empty()
    {
        return name.clone();
    }
    let cl_key = format!("docProps/Config-{n}-Cutlist-Properties.xml");
    let cl_span = get_stream(streams, &cl_key);
    if let Ok(sv) = std::str::from_utf8(cl_span)
        && let Some(pos) = sv.find("Name=\"")
        && let Some(after) = sv.get(pos.saturating_add(6)..)
        && let Some(end) = after.find('"')
        && end > 0
        && let Some(raw) = after.get(..end)
    {
        let unescaped = raw
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        if !unescaped.is_empty() {
            return unescaped;
        }
    }
    String::new()
}

fn load_configuration_properties(streams: &StreamMap, n: i32) -> BTreeMap<String, String> {
    let cfg_props_key = format!("docProps/Config-{n}-Properties.xml");
    let cfg_props_span = get_stream(streams, &cfg_props_key);
    if !cfg_props_span.is_empty() {
        return parse_property_xml(cfg_props_span);
    }
    let legacy_key = format!("Config-{n}-Properties");
    let legacy_span = get_stream(streams, &legacy_key);
    if !legacy_span.is_empty() {
        return parse_oleps_user_defined(legacy_span);
    }
    BTreeMap::new()
}

fn load_configuration_mass_properties(
    streams: &StreamMap,
    n: i32,
) -> Option<crate::types::MassProperties> {
    let sw_info_span = get_stream(streams, "docProps/ISolidWorksInformation.xml");
    if !sw_info_span.is_empty() {
        return parse_mass_properties(sw_info_span, n);
    }
    let legacy_info = get_stream(streams, "ISolidWorksInformation");
    if !legacy_info.is_empty() {
        let info_map = parse_oleps_user_defined(legacy_info);
        if let Some(raw) = info_map.get(&format!("SW-MassProp-Config-{n}")) {
            return parse_mass_prop_string(raw);
        }
    }
    None
}

fn build_configuration(
    streams: &StreamMap,
    n: i32,
    compinstancetree_names: &BTreeMap<i32, String>,
    cmgrhdr2_entries: &BTreeMap<i32, CMgrHdr2Entry>,
    doc_type: DocumentType,
) -> Configuration {
    let mut cfg = Configuration {
        index: n,
        name: resolve_config_name(streams, n, compinstancetree_names, cmgrhdr2_entries),
        derived_from_index: cmgrhdr2_entries.get(&n).and_then(|e| e.parent_index),
        properties: load_configuration_properties(streams, n),
        mass_properties: load_configuration_mass_properties(streams, n),
        ..Configuration::default()
    };

    cfg.preview_png = get_preview_png(streams, &format!("Config-{n}-PreviewPNG"));
    if cfg.preview_png.is_empty() {
        cfg.preview_png = get_preview_png(streams, "PreviewPNG");
    }

    let cl_key = format!("docProps/Config-{n}-Cutlist-Properties.xml");
    let cl_span = get_stream(streams, &cl_key);
    if !cl_span.is_empty() {
        cfg.cut_list = parse_cutlist_xml(cl_span);
    }

    if doc_type == DocumentType::Assembly {
        let cit_span = get_stream(streams, "swXmlContents/COMPINSTANCETREE");
        if !cit_span.is_empty() {
            cfg.components = parse_components(cit_span, n);
            cfg.bounding_box = parse_bounding_box(cit_span, n);
        }
    }

    if cfg.name.is_empty()
        && let Some(name) = cfg.properties.get("Configuration")
        && !name.is_empty()
    {
        cfg.name.clone_from(name);
    }

    let sw_info_span = get_stream(streams, "docProps/ISolidWorksInformation.xml");
    if cfg.name.is_empty() && n == 0 && !sw_info_span.is_empty() {
        let info = parse_sw_information(sw_info_span);
        if let Some(active) = info.get("SW-Configuration Name")
            && !active.is_empty()
        {
            cfg.name.clone_from(active);
        }
    }

    cfg
}

fn infer_single_unnamed_from_sw_info(streams: &StreamMap, configs: &mut [Configuration]) {
    let unnamed: Vec<usize> = configs
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.name.is_empty().then_some(i))
        .collect();
    if unnamed.len() != 1 {
        return;
    }
    let Some(&idx) = unnamed.first() else {
        return;
    };
    let sw_info_span = get_stream(streams, "docProps/ISolidWorksInformation.xml");
    if sw_info_span.is_empty() {
        return;
    }
    let info = parse_sw_information(sw_info_span);
    if let Some(active) = info.get("SW-Configuration Name")
        && !active.is_empty()
        && !configs.iter().any(|c| c.name == *active)
        && let Some(target) = configs.get_mut(idx)
    {
        target.name.clone_from(active);
    }
}

fn infer_unnamed_configs(streams: &StreamMap, configs: &mut [Configuration]) {
    infer_single_unnamed_from_sw_info(streams, configs);

    let known_names: BTreeSet<String> = configs
        .iter()
        .filter(|c| !c.name.is_empty())
        .map(|c| c.name.clone())
        .collect();

    let mut inferable_bases = Vec::new();
    for cfg in configs.iter() {
        if cfg.name.len() < 3 || !cfg.name.ends_with('>') {
            continue;
        }
        let Some(lt) = cfg.name.rfind('<') else {
            continue;
        };
        if lt == 0 {
            continue;
        }
        let has_space_before_lt = cfg.name.as_bytes().get(lt.saturating_sub(1)) == Some(&b' ');
        let Some(base) = cfg
            .name
            .get(lt.saturating_add(1)..cfg.name.len().saturating_sub(1))
        else {
            continue;
        };
        if !base.is_empty()
            && (has_space_before_lt || !base.contains(' '))
            && !known_names.contains(base)
        {
            inferable_bases.push(base.to_owned());
        }
    }

    let remaining_unnamed: Vec<usize> = configs
        .iter()
        .enumerate()
        .filter_map(|(i, c)| c.name.is_empty().then_some(i))
        .collect();
    if remaining_unnamed.len() == 1
        && inferable_bases.len() == 1
        && let (Some(&idx), Some(base)) = (remaining_unnamed.first(), inferable_bases.first())
        && let Some(target) = configs.get_mut(idx)
    {
        target.name.clone_from(base);
    }
}

fn build_all_configurations(
    streams: &StreamMap,
    version: i32,
    doc_type: DocumentType,
) -> Vec<Configuration> {
    let cmgr_span = {
        let s2 = get_stream(streams, "Contents/CMgrHdr2");
        if s2.is_empty() {
            get_stream(streams, "Contents/CMgrHdr")
        } else {
            s2
        }
    };
    let cmgrhdr2_entries = if cmgr_span.is_empty() {
        BTreeMap::new()
    } else {
        parse_cmgrhdr2(cmgr_span, version)
    };

    let cit_span = get_stream(streams, "swXmlContents/COMPINSTANCETREE");
    let compinstancetree_names = if cit_span.is_empty() {
        BTreeMap::new()
    } else {
        parse_config_names(cit_span)
    };

    let mut indices = discover_config_indices(streams);
    for &cid in cmgrhdr2_entries.keys() {
        indices.insert(cid);
    }
    if indices.is_empty() {
        indices.insert(0);
    }

    let mut configs: Vec<Configuration> = indices
        .into_iter()
        .map(|n| {
            build_configuration(
                streams,
                n,
                &compinstancetree_names,
                &cmgrhdr2_entries,
                doc_type,
            )
        })
        .collect();

    let mut seen_names = BTreeSet::new();
    configs.retain(|cfg| cfg.name.is_empty() || seen_names.insert(cfg.name.clone()));

    infer_unnamed_configs(streams, &mut configs);
    configs
}

fn extract_sheets_from_sw_info(streams: &StreamMap) -> Vec<Sheet> {
    let info = {
        let xml_span = get_stream(streams, "docProps/ISolidWorksInformation.xml");
        if !xml_span.is_empty() {
            parse_sw_information(xml_span)
        } else {
            let legacy_span = get_stream(streams, "ISolidWorksInformation");
            if !legacy_span.is_empty() {
                parse_oleps_user_defined(legacy_span)
            } else {
                return Vec::new();
            }
        }
    };

    let names: Vec<String> = if let Some(all_names) = info.get("SW-All Sheet Names") {
        all_names
            .split('@')
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    } else if let Some(single) = info
        .get("SW-Sheet Name")
        .or_else(|| info.get("SW-Blattname"))
        .filter(|s| !s.is_empty())
    {
        vec![single.clone()]
    } else {
        Vec::new()
    };

    names
        .into_iter()
        .enumerate()
        .map(|(i, name)| Sheet {
            name,
            preview_png: get_preview_png(streams, &format!("Images/Sheet_{i}")),
            views: Vec::new(),
        })
        .collect()
}

fn build_sheets(streams: &StreamMap) -> Vec<Sheet> {
    let kw_span = get_stream(streams, "swXmlContents/KeyWords");
    if !kw_span.is_empty() {
        let mut sheets = parse_keywords_xml(kw_span);
        if !sheets.is_empty() {
            let names_span = get_stream(streams, "SheetPreviews/SheetNames");
            if !names_span.is_empty() {
                let names = parse_sheet_names(names_span);
                let name_to_idx: BTreeMap<String, usize> =
                    names.into_iter().enumerate().map(|(i, n)| (n, i)).collect();
                for sheet in &mut sheets {
                    if let Some(&idx) = name_to_idx.get(&sheet.name) {
                        sheet.preview_png =
                            get_preview_png(streams, &format!("Images/Sheet_{idx}"));
                    }
                }
            }
            return sheets;
        }
    }

    let names_span = get_stream(streams, "SheetPreviews/SheetNames");
    if !names_span.is_empty() {
        let sheets: Vec<Sheet> = parse_sheet_names(names_span)
            .into_iter()
            .enumerate()
            .map(|(i, name)| Sheet {
                name,
                preview_png: get_preview_png(streams, &format!("Images/Sheet_{i}")),
                views: Vec::new(),
            })
            .collect();
        if !sheets.is_empty() {
            return sheets;
        }
    }

    extract_sheets_from_sw_info(streams)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::{Compression, Crc, write::DeflateEncoder};

    use super::*;
    use crate::internal::rol_codec::rol_byte;

    fn build_modern_swx(key: u8, streams: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = vec![0x01, 0x02, 0x03, 0x04, 0, 0, 0, key, 0, 0, 0, 0, 0];
        let inv_shift = (8u32.saturating_sub(u32::from(key & 7))) & 7;
        for (name, payload) in streams {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            let comp = enc.finish().unwrap();
            let mut crc = Crc::new();
            crc.update(payload);

            out.extend_from_slice(&[0x14, 0x00, 0x06, 0x00, 0x08, 0x00]);
            out.extend_from_slice(&1u32.to_le_bytes());
            out.extend_from_slice(&crc.sum().to_le_bytes());
            out.extend_from_slice(&u32::try_from(comp.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
            out.extend_from_slice(&u32::try_from(name.len()).unwrap().to_le_bytes());
            for &b in name.as_bytes() {
                out.push(rol_byte(b, inv_shift));
            }
            out.extend_from_slice(&comp);
        }
        out
    }

    #[test]
    fn parses_part_document_from_bytes() {
        let custom = br#"<properties xmlns:vt="http://example.com"><propertySection name="UserDefinedProperties"><property name="Author"><vt:lpstr>Alice</vt:lpstr></property></propertySection></properties>"#;
        let cfg0 = br#"<properties xmlns:vt="http://example.com"><propertySection name="UserDefinedProperties"><property name="Configuration"><vt:lpstr>Default</vt:lpstr></property></propertySection></properties>"#;
        let bytes = build_modern_swx(
            2,
            &[
                ("_MO_VERSION_12155/Header", b"x"),
                ("docProps/custom.xml", custom),
                ("docProps/Config-0-Properties.xml", cfg0),
            ],
        );

        let doc = SwxDocument::from_bytes(&bytes, DocumentType::Part).unwrap();
        assert_eq!(doc.version(), 12155);
        assert_eq!(
            doc.global_properties().get("Author").map(String::as_str),
            Some("Alice")
        );
        assert_eq!(doc.configurations().len(), 1);
        assert_eq!(doc.configurations()[0].name, "Default");
    }

    #[test]
    fn ignores_streams_of_deleted_configurations() {
        let streams: StreamMap = [
            "Config-0-PreviewPNG",
            "Config-1",
            "Config-2-Properties",
            "Contents/Config-3",
            "Contents/Config-4-Partition",
            "docProps/Config-5-Properties.xml",
            "docProps/Config-x-Properties.xml",
        ]
        .into_iter()
        .map(|name| (name.to_owned(), Vec::new()))
        .collect();
        assert_eq!(
            discover_config_indices(&streams),
            BTreeSet::from([2, 3, 4, 5])
        );
    }

    #[test]
    fn rejects_zip_opc_and_corrupt_ole2() {
        let ole2 = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
        assert!(matches!(
            SwxDocument::from_bytes(&ole2, DocumentType::Part),
            Err(Error::InvalidFormat { .. })
        ));
        let zip = [0x50, 0x4B, 0x03, 0x04, 0, 0, 0, 0];
        assert!(matches!(
            SwxDocument::from_bytes(&zip, DocumentType::Part),
            Err(Error::UnsupportedFormat { .. })
        ));
    }
}
