//! Implementation of `openswx` CLI subcommands.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use openswx::{Document, PropertyValue, SwxDocument, SwxEditor};
use openswx_bom::{BomConfig, FileSystemResolver, build_bom, format_bom_tree};
use serde::Serialize;

/// Supported value types for `openswx props set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PropertyTypeArg {
    Text,
    Int,
    Float,
    Bool,
    Date,
}

#[derive(Debug, Serialize)]
struct DocumentDump<'a> {
    #[serde(flatten)]
    document: &'a Document,
    preview_png_bytes: usize,
    preview_bmp_bytes: usize,
}

#[derive(Debug, Serialize)]
struct ReferencesDump {
    components: Vec<String>,
    drawing_views: Vec<String>,
    replacement_references: Vec<String>,
    header_references: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ConfigSummary {
    index: i32,
    name: String,
    derived_from_index: Option<i32>,
    property_count: usize,
    cutlist_count: usize,
    component_count: usize,
    has_mass_properties: bool,
}

/// Opens `file` and returns its complete metadata serialized as JSON.
pub(crate) fn run_dump(file: &Path, compact: bool) -> Result<String, String> {
    let swx = SwxDocument::open(file).map_err(|e| e.to_string())?;
    let doc = swx.doc();
    let payload = DocumentDump {
        document: doc,
        preview_png_bytes: doc.preview_png.len(),
        preview_bmp_bytes: doc.preview_bmp.len(),
    };
    if compact {
        serde_json::to_string(&payload).map_err(|e| e.to_string())
    } else {
        serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
    }
}

/// Lists global or configuration-specific custom properties.
pub(crate) fn run_props_list(
    file: &Path,
    config_index: Option<i32>,
    json: bool,
) -> Result<String, String> {
    let swx = SwxDocument::open(file).map_err(|e| e.to_string())?;
    let props = select_properties(swx.doc(), config_index)?;
    if json {
        return serde_json::to_string_pretty(props).map_err(|e| e.to_string());
    }
    let lines: Vec<String> = props.iter().map(|(k, v)| format!("{k} = {v}")).collect();
    Ok(lines.join("\n"))
}

/// Sets or updates a custom property and writes the updated file.
pub(crate) fn run_props_set(
    file: &Path,
    name: &str,
    raw_value: &str,
    config_index: Option<i32>,
    prop_type: PropertyTypeArg,
    output: Option<&Path>,
) -> Result<String, String> {
    let value = parse_property_value(raw_value, prop_type)?;
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    match config_index {
        Some(idx) => editor
            .set_configuration_property(idx, name, value)
            .map_err(|e| e.to_string())?,
        None => editor
            .set_global_property(name, value)
            .map_err(|e| e.to_string())?,
    }
    let target = output.unwrap_or(file);
    editor.save(target).map_err(|e| e.to_string())?;
    Ok(format!("Updated property '{name}' in {}", target.display()))
}

/// Removes a custom property and writes the updated file if it existed.
pub(crate) fn run_props_remove(
    file: &Path,
    name: &str,
    config_index: Option<i32>,
    output: Option<&Path>,
) -> Result<String, String> {
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    let removed = match config_index {
        Some(idx) => editor
            .remove_configuration_property(idx, name)
            .map_err(|e| e.to_string())?,
        None => editor
            .remove_global_property(name)
            .map_err(|e| e.to_string())?,
    };
    if !removed {
        return Err(format!("property '{name}' not found"));
    }
    let target = output.unwrap_or(file);
    editor.save(target).map_err(|e| e.to_string())?;
    Ok(format!(
        "Removed property '{name}' from {}",
        target.display()
    ))
}

/// Lists external document references found in `file`.
pub(crate) fn run_refs_list(file: &Path, json: bool) -> Result<String, String> {
    let swx = SwxDocument::open(file).map_err(|e| e.to_string())?;
    let dump = collect_references(swx.doc());
    if json {
        return serde_json::to_string_pretty(&dump).map_err(|e| e.to_string());
    }
    // ReplaceRef also has former paths. The current ones are in Header2.
    let mut all = BTreeSet::new();
    for path in dump
        .components
        .iter()
        .chain(&dump.drawing_views)
        .chain(&dump.header_references)
    {
        all.insert(path.as_str());
    }
    Ok(all.into_iter().collect::<Vec<_>>().join("\n"))
}

/// Replaces external document references matching `old_path` with `new_path`.
pub(crate) fn run_refs_replace(
    file: &Path,
    old_path: &str,
    new_path: &str,
    output: Option<&Path>,
    json: bool,
) -> Result<String, String> {
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    let report = editor
        .replace_external_reference(old_path, new_path)
        .map_err(|e| e.to_string())?;
    if report.total() == 0 {
        return Err(format!("reference '{old_path}' not found"));
    }
    let target = output.unwrap_or(file);
    editor.save(target).map_err(|e| e.to_string())?;
    if json {
        return serde_json::to_string_pretty(&report).map_err(|e| e.to_string());
    }
    Ok(format!(
        "Replaced {} occurrence(s) (COMPINSTANCETREE: {}, KeyWords: {}, ReplaceRef: {}, Header2: {}, ModelHeader: {}, DisplayLists: {}, DocContentMgr: {}, Definition: {}, VBLists: {}, SwInfo: {}) in {}",
        report.total(),
        report.compinstancetree_hits,
        report.keywords_hits,
        report.replace_ref_hits,
        report.header2_hits,
        report.model_header_hits,
        report.display_lists_hits,
        report.doc_content_mgr_hits,
        report.definition_hits,
        report.vblists_hits,
        report.sw_info_hits,
        target.display()
    ))
}

/// Lists weldment cut-list items for `config_index`.
pub(crate) fn run_cutlist_list(
    file: &Path,
    config_index: i32,
    json: bool,
) -> Result<String, String> {
    let swx = SwxDocument::open(file).map_err(|e| e.to_string())?;
    let cfg = swx
        .doc()
        .configurations
        .iter()
        .find(|c| c.index == config_index)
        .ok_or_else(|| format!("configuration index {config_index} not found"))?;
    if json {
        return serde_json::to_string_pretty(&cfg.cut_list).map_err(|e| e.to_string());
    }
    let mut lines = Vec::new();
    for item in &cfg.cut_list {
        lines.push(format!("{} (qty={})", item.name, item.quantity));
        for (k, v) in &item.properties {
            lines.push(format!("  {k} = {v}"));
        }
    }
    Ok(lines.join("\n"))
}

/// Sets or adds a custom property on a weldment cut-list item.
pub(crate) fn run_cutlist_set(
    file: &Path,
    config_index: i32,
    item_name: &str,
    prop_name: &str,
    raw_value: &str,
    prop_type: PropertyTypeArg,
    output: Option<&Path>,
) -> Result<String, String> {
    let value = parse_property_value(raw_value, prop_type)?;
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    editor
        .set_cutlist_property(config_index, item_name, prop_name, value)
        .map_err(|e| e.to_string())?;
    let target = output.unwrap_or(file);
    editor.save(target).map_err(|e| e.to_string())?;
    Ok(format!(
        "Updated cut-list property '{prop_name}' on '{item_name}' in {}",
        target.display()
    ))
}

/// Removes a custom property from a weldment cut-list item.
pub(crate) fn run_cutlist_remove(
    file: &Path,
    config_index: i32,
    item_name: &str,
    prop_name: &str,
    output: Option<&Path>,
) -> Result<String, String> {
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    let removed = editor
        .remove_cutlist_property(config_index, item_name, prop_name)
        .map_err(|e| e.to_string())?;
    if !removed {
        return Err(format!(
            "cut-list property '{prop_name}' not found on '{item_name}'"
        ));
    }
    let target = output.unwrap_or(file);
    editor.save(target).map_err(|e| e.to_string())?;
    Ok(format!(
        "Removed cut-list property '{prop_name}' from '{item_name}' in {}",
        target.display()
    ))
}

/// Lists configurations in a SolidWorks part or assembly.
pub(crate) fn run_configs_list(file: &Path, json: bool) -> Result<String, String> {
    let swx = SwxDocument::open(file).map_err(|e| e.to_string())?;
    let summaries: Vec<ConfigSummary> = swx
        .configurations()
        .iter()
        .map(|c| ConfigSummary {
            index: c.index,
            name: c.name.clone(),
            derived_from_index: c.derived_from_index,
            property_count: c.properties.len(),
            cutlist_count: c.cut_list.len(),
            component_count: c.components.len(),
            has_mass_properties: c.mass_properties.is_some(),
        })
        .collect();
    if json {
        return serde_json::to_string_pretty(&summaries).map_err(|e| e.to_string());
    }
    let lines: Vec<String> = summaries
        .iter()
        .map(|s| {
            let parent = s
                .derived_from_index
                .map_or_else(String::new, |p| format!(", derived_from={p}"));
            format!(
                "[{}] {} (props={}, cutlist={}, components={}{parent})",
                s.index, s.name, s.property_count, s.cutlist_count, s.component_count
            )
        })
        .collect();
    Ok(lines.join("\n"))
}

/// Generates a Bill of Materials (BOM) tree starting at `file`.
pub(crate) fn run_bom(
    file: &Path,
    rules_path: Option<&Path>,
    search_dirs: &[PathBuf],
    max_depth: Option<usize>,
    config_name: Option<&str>,
    no_cutlists: bool,
    json: bool,
) -> Result<String, String> {
    let mut config = match rules_path {
        Some(path) => BomConfig::from_toml_file(path).map_err(|e| e.to_string())?,
        None => BomConfig::default_erp(),
    };
    if max_depth.is_some() {
        config.max_depth = max_depth;
    }
    if let Some(name) = config_name {
        config.configuration_name = Some(name.to_owned());
    }
    if no_cutlists {
        config.expand_cut_lists = false;
    }
    let mut resolver = FileSystemResolver::with_substitutions(
        search_dirs.to_vec(),
        config.path_substitutions.clone(),
    );
    let result = build_bom(file, &config, &mut resolver).map_err(|e| e.to_string())?;
    if json {
        return serde_json::to_string_pretty(&result).map_err(|e| e.to_string());
    }
    let mut out = format_bom_tree(&result.root);
    if !result.diagnostics.is_empty() {
        out.push_str("\n\nDiagnostics:");
        for diag in &result.diagnostics {
            out.push_str(&format!(
                "\n  [{:?}] {}: {}",
                diag.severity, diag.code, diag.message
            ));
        }
    }
    Ok(out)
}

#[derive(Debug, Serialize)]
struct ThirdPartyListDump {
    streams: Vec<String>,
    stores: BTreeMap<String, Vec<String>>,
}

/// Lists 3rd-party streams and storage stores from a modern or legacy OLE2 file.
pub fn run_thirdparty_list(file: &Path, json: bool) -> Result<String, String> {
    let streams = SwxDocument::list_third_party_streams(file).map_err(|e| e.to_string())?;
    let store_names =
        SwxDocument::list_third_party_storage_stores(file).map_err(|e| e.to_string())?;
    let mut stores = BTreeMap::new();
    for sname in store_names {
        let entries = SwxDocument::read_third_party_storage_store(file, &sname)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        stores.insert(sname, entries.into_keys().collect());
    }
    if json {
        return serde_json::to_string_pretty(&ThirdPartyListDump { streams, stores })
            .map_err(|e| e.to_string());
    }
    let mut lines = Vec::new();
    for s in streams {
        lines.push(format!("stream: {s}"));
    }
    for (store, keys) in stores {
        for key in keys {
            lines.push(format!("store: {store}/{key}"));
        }
    }
    Ok(lines.join("\n"))
}

/// Reads a 3rd-party stream or a substream inside a storage store.
pub fn run_thirdparty_get(
    file: &Path,
    name: &str,
    store: Option<&str>,
    output: Option<&Path>,
) -> Result<String, String> {
    let bytes = if let Some(store_name) = store {
        let Some(entries) = SwxDocument::read_third_party_storage_store(file, store_name)
            .map_err(|e| e.to_string())?
        else {
            return Err(format!("3rd-party storage store '{store_name}' not found"));
        };
        entries
            .get(name)
            .cloned()
            .ok_or_else(|| format!("substream '{name}' not found in store '{store_name}'"))?
    } else {
        SwxDocument::read_third_party_stream(file, name)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("3rd-party stream '{name}' not found"))?
    };

    if let Some(out_path) = output {
        std::fs::write(out_path, &bytes)
            .map_err(|e| format!("failed to write '{}': {e}", out_path.display()))?;
        return Ok(format!(
            "Wrote {} bytes to {}",
            bytes.len(),
            out_path.display()
        ));
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => Ok(text.to_owned()),
        Err(_) => Ok(format!(
            "<binary payload: {} bytes; pass --output <file> to export>",
            bytes.len()
        )),
    }
}

/// Creates or updates a 3rd-party stream or a substream inside a storage store.
pub fn run_thirdparty_set(
    file: &Path,
    name: &str,
    store: Option<&str>,
    input: Option<&Path>,
    text: Option<&str>,
    output: Option<&Path>,
) -> Result<String, String> {
    let payload = match (input, text) {
        (Some(in_path), None) => std::fs::read(in_path)
            .map_err(|e| format!("failed to read '{}': {e}", in_path.display()))?,
        (None, Some(t)) => t.as_bytes().to_vec(),
        _ => return Err("specify either --input <file> or --text <utf8>".to_owned()),
    };
    let len = payload.len();
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    let target = output.unwrap_or(file);
    if let Some(store_name) = store {
        let mut entries = editor
            .third_party_storage_store(store_name)
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        entries.insert(name.to_owned(), payload);
        editor
            .set_third_party_storage_store(store_name, entries)
            .map_err(|e| e.to_string())?;
        editor.save(target).map_err(|e| e.to_string())?;
        Ok(format!(
            "Updated 3rd-party store '{store_name}/{name}' ({len} bytes) in {}",
            target.display()
        ))
    } else {
        editor
            .set_third_party_stream(name, payload)
            .map_err(|e| e.to_string())?;
        editor.save(target).map_err(|e| e.to_string())?;
        Ok(format!(
            "Updated 3rd-party stream '{name}' ({len} bytes) in {}",
            target.display()
        ))
    }
}

/// Removes a 3rd-party stream, an entire storage store, or a single substream inside a store.
pub fn run_thirdparty_remove(
    file: &Path,
    name: Option<&str>,
    store: Option<&str>,
    output: Option<&Path>,
) -> Result<String, String> {
    let mut editor = SwxEditor::open(file).map_err(|e| e.to_string())?;
    let target = output.unwrap_or(file);
    match (store, name) {
        (Some(store_name), None) => {
            if !editor
                .remove_third_party_storage_store(store_name)
                .map_err(|e| e.to_string())?
            {
                return Err(format!("3rd-party storage store '{store_name}' not found"));
            }
            editor.save(target).map_err(|e| e.to_string())?;
            Ok(format!(
                "Removed 3rd-party storage store '{store_name}' from {}",
                target.display()
            ))
        }
        (Some(store_name), Some(sub_name)) => {
            let mut entries = editor
                .third_party_storage_store(store_name)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("3rd-party storage store '{store_name}' not found"))?;
            if entries.remove(sub_name).is_none() {
                return Err(format!(
                    "substream '{sub_name}' not found in store '{store_name}'"
                ));
            }
            if entries.is_empty() {
                // The store was just loaded above, so removing it here cannot return `false`.
                let _ = editor
                    .remove_third_party_storage_store(store_name)
                    .map_err(|e| e.to_string())?;
            } else {
                editor
                    .set_third_party_storage_store(store_name, entries)
                    .map_err(|e| e.to_string())?;
            }
            editor.save(target).map_err(|e| e.to_string())?;
            Ok(format!(
                "Removed substream '{store_name}/{sub_name}' from {}",
                target.display()
            ))
        }
        (None, Some(stream_name)) => {
            if !editor.remove_third_party_stream(stream_name) {
                return Err(format!("3rd-party stream '{stream_name}' not found"));
            }
            editor.save(target).map_err(|e| e.to_string())?;
            Ok(format!(
                "Removed 3rd-party stream '{stream_name}' from {}",
                target.display()
            ))
        }
        (None, None) => Err("specify a stream name or --store <store_name>".to_owned()),
    }
}

fn select_properties(
    doc: &Document,
    config_index: Option<i32>,
) -> Result<&BTreeMap<String, String>, String> {
    let Some(idx) = config_index else {
        return Ok(&doc.global_properties);
    };
    doc.configurations
        .iter()
        .find(|c| c.index == idx)
        .map(|c| &c.properties)
        .ok_or_else(|| format!("configuration index {idx} not found"))
}

fn parse_property_value(raw: &str, prop_type: PropertyTypeArg) -> Result<PropertyValue, String> {
    match prop_type {
        PropertyTypeArg::Text => Ok(PropertyValue::Text(raw.to_owned())),
        PropertyTypeArg::Int => raw
            .parse::<i64>()
            .map(PropertyValue::Integer)
            .map_err(|e| format!("invalid integer value '{raw}': {e}")),
        PropertyTypeArg::Float => raw
            .parse::<f64>()
            .map(PropertyValue::Float)
            .map_err(|e| format!("invalid float value '{raw}': {e}")),
        PropertyTypeArg::Bool => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Ok(PropertyValue::Bool(true)),
            "false" | "0" | "no" => Ok(PropertyValue::Bool(false)),
            _ => Err(format!(
                "invalid boolean value '{raw}' (expected true/false/yes/no/1/0)"
            )),
        },
        PropertyTypeArg::Date => Ok(PropertyValue::Date(raw.to_owned())),
    }
}

fn collect_references(doc: &Document) -> ReferencesDump {
    let mut comp_set = BTreeSet::new();
    for cfg in &doc.configurations {
        for comp in &cfg.components {
            if !comp.path.is_empty() {
                comp_set.insert(comp.path.clone());
            }
        }
    }
    let mut view_set = BTreeSet::new();
    for sheet in &doc.sheets {
        for view in &sheet.views {
            if !view.referenced_document.is_empty() {
                view_set.insert(view.referenced_document.clone());
            }
        }
    }
    ReferencesDump {
        components: comp_set.into_iter().collect(),
        drawing_views: view_set.into_iter().collect(),
        replacement_references: doc.replacement_references.clone(),
        header_references: doc.header_references.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_typed_property_values() {
        assert_eq!(
            parse_property_value("42", PropertyTypeArg::Int).unwrap(),
            PropertyValue::Integer(42)
        );
        assert_eq!(
            parse_property_value("3.5", PropertyTypeArg::Float).unwrap(),
            PropertyValue::Float(3.5)
        );
        assert_eq!(
            parse_property_value("yes", PropertyTypeArg::Bool).unwrap(),
            PropertyValue::Bool(true)
        );
        assert!(parse_property_value("abc", PropertyTypeArg::Int).is_err());
    }
}
