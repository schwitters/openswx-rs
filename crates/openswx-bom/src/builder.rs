//! Recursive BOM tree builder, aggregator, and validator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use openswx::{Component, Configuration, CutListItem, Document, DocumentType};

use crate::config::{AggregationMode, BomConfig, DrawingMode};
use crate::error::{BomError, Result};
use crate::model::{BomDiagnostic, BomNode, BomResult, DiagnosticSeverity};
use crate::resolver::{DocumentResolver, extract_filename};
use crate::validator::{check_drawing_view_consistency, validate_bom_tree};

const PART_IN_PART_GUID_PROP: &str = "5ADABB403F1A11E2A25F0800200C9A66";

struct BuildState<'a> {
    config: &'a BomConfig,
    resolver: &'a mut dyn DocumentResolver,
    visited: BTreeSet<String>,
}

/// Builds and validates a Bill of Materials starting from `entry_path` (`.SLDDRW`,
/// `.SLDASM`, or `.SLDPRT`).
///
/// # Errors
/// Returns [`BomError`] if the entry document cannot be resolved, has an ambiguous
/// drawing configuration, or lacks an enforced configuration.
pub fn build_bom(
    entry_path: &Path,
    config: &BomConfig,
    resolver: &mut dyn DocumentResolver,
) -> Result<BomResult> {
    build_bom_with_callback(entry_path, config, resolver, &mut |_| {})
}

/// Builds and validates a Bill of Materials, invoking `item_callback` bottom-up
/// on every constructed [`BomNode`] (children before parents) prior to validation.
///
/// # Errors
/// Returns [`BomError`] if the entry document cannot be resolved, has an ambiguous
/// drawing configuration, or lacks an enforced configuration.
pub fn build_bom_with_callback<F>(
    entry_path: &Path,
    config: &BomConfig,
    resolver: &mut dyn DocumentResolver,
    item_callback: &mut F,
) -> Result<BomResult>
where
    F: FnMut(&mut BomNode),
{
    let entry_str = entry_path.to_string_lossy().into_owned();
    let (resolved_path, entry_doc) = resolver
        .resolve(&entry_str, entry_path.parent())
        .ok_or_else(|| BomError::InvalidEntry {
            reason: format!("entry document not found: '{entry_str}'"),
        })?;

    let drawing_diags =
        check_drawing_view_consistency(&resolved_path, &entry_doc, config, resolver);

    let mut state = BuildState {
        config,
        resolver,
        visited: BTreeSet::new(),
    };
    let mut root = if entry_doc.doc_type == DocumentType::Drawing
        && config.drawing_mode == DrawingMode::MultiModel
    {
        build_multi_model_drawing(&resolved_path, &entry_doc, &mut state)?
    } else {
        let (root_path, root_doc, config_name) =
            resolve_root_model(&resolved_path, &entry_doc, state.config, state.resolver)?;
        build_node(&root_path, &root_doc, &config_name, None, &mut state, 0)?
    };

    apply_callback_bottom_up(&mut root, item_callback);
    validate_bom_tree(&mut root, config);
    let mut diagnostics = drawing_diags;
    collect_node_diagnostics(&root, &mut diagnostics);

    Ok(BomResult { root, diagnostics })
}

fn apply_callback_bottom_up<F: FnMut(&mut BomNode)>(node: &mut BomNode, cb: &mut F) {
    for child in &mut node.children {
        apply_callback_bottom_up(child, cb);
    }
    cb(node);
}

fn build_multi_model_drawing(
    drawing_path: &Path,
    drawing: &Document,
    state: &mut BuildState<'_>,
) -> Result<BomNode> {
    let fields = map_properties(&drawing.global_properties, state.config);
    let mut root = BomNode {
        name: file_stem_or_name(drawing_path),
        number: fields.get("number").cloned().unwrap_or_default(),
        kind: "DRW".to_owned(),
        doc_type: DocumentType::Drawing,
        configuration: String::new(),
        source_path: Some(drawing_path.display().to_string()),
        windows_path: None,
        quantity: 1,
        count: 1,
        dim1: None,
        dim2: None,
        material_number: None,
        is_cutlist_item: false,
        is_part_in_part: false,
        is_synthesized: false,
        is_missing: false,
        fields,
        diagnostics: Vec::new(),
        children: Vec::new(),
    };
    populate_drawing_children(drawing_path, drawing, &mut root, state)?;
    Ok(root)
}

fn populate_drawing_children(
    drawing_path: &Path,
    drawing: &Document,
    root: &mut BomNode,
    state: &mut BuildState<'_>,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    for sheet in &drawing.sheets {
        for view in &sheet.views {
            if view.referenced_document.is_empty() {
                continue;
            }
            let key = (
                view.referenced_document.to_ascii_lowercase(),
                view.referenced_configuration.to_ascii_lowercase(),
            );
            if !seen.insert(key) {
                continue;
            }
            if let Some((model_path, model_doc)) = state
                .resolver
                .resolve(&view.referenced_document, drawing_path.parent())
            {
                let cfg_name = if view.referenced_configuration.is_empty() {
                    default_config_name(&model_doc)
                } else {
                    view.referenced_configuration.clone()
                };
                let child = build_node(
                    &model_path,
                    &model_doc,
                    &cfg_name,
                    Some(view.referenced_document.clone()),
                    state,
                    1,
                )?;
                root.children.push(child);
            } else {
                root.children.push(missing_drawing_model_node(
                    &view.referenced_document,
                    &view.referenced_configuration,
                ));
            }
        }
    }
    Ok(())
}

fn missing_drawing_model_node(win_path: &str, cfg_name: &str) -> BomNode {
    let name = extract_filename(win_path).unwrap_or(win_path).to_owned();
    BomNode {
        name,
        number: String::new(),
        kind: "MISSING".to_owned(),
        doc_type: DocumentType::Part,
        configuration: cfg_name.to_owned(),
        source_path: None,
        windows_path: Some(win_path.to_owned()),
        quantity: 1,
        count: 1,
        dim1: None,
        dim2: None,
        material_number: None,
        is_cutlist_item: false,
        is_part_in_part: false,
        is_synthesized: false,
        is_missing: true,
        fields: BTreeMap::new(),
        diagnostics: vec![BomDiagnostic {
            severity: DiagnosticSeverity::Error,
            code: "missing_reference".to_owned(),
            message: format!("referenced drawing model '{win_path}' not found"),
        }],
        children: Vec::new(),
    }
}

fn resolve_root_model(
    entry_path: &Path,
    entry_doc: &Document,
    config: &BomConfig,
    resolver: &mut dyn DocumentResolver,
) -> Result<(PathBuf, Document, String)> {
    match entry_doc.doc_type {
        DocumentType::Drawing => resolve_drawing_root(entry_path, entry_doc, resolver),
        DocumentType::Assembly => {
            let cfg_name = config
                .configuration_name
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_config_name(entry_doc));
            Ok((entry_path.to_path_buf(), entry_doc.clone(), cfg_name))
        }
        DocumentType::Part => {
            let cfg_name = if let Some(explicit) = config
                .configuration_name
                .as_deref()
                .filter(|s| !s.is_empty())
            {
                explicit.to_owned()
            } else {
                resolve_part_config(entry_path, entry_doc, config)?
            };
            Ok((entry_path.to_path_buf(), entry_doc.clone(), cfg_name))
        }
    }
}

fn resolve_drawing_root(
    drawing_path: &Path,
    drawing: &Document,
    resolver: &mut dyn DocumentResolver,
) -> Result<(PathBuf, Document, String)> {
    let sheet = drawing
        .sheets
        .first()
        .ok_or_else(|| BomError::InvalidEntry {
            reason: format!("drawing '{}' contains no sheets", drawing_path.display()),
        })?;
    let mut unique_configs = BTreeSet::new();
    let mut first_ref: Option<(&str, &str)> = None;
    for view in &sheet.views {
        if view.referenced_document.is_empty() {
            continue;
        }
        let norm = normalize_derived_config(&view.referenced_configuration);
        if !norm.is_empty() {
            unique_configs.insert(norm);
        }
        if first_ref.is_none() {
            first_ref = Some((
                view.referenced_document.as_str(),
                view.referenced_configuration.as_str(),
            ));
        }
    }
    if unique_configs.len() > 1 {
        let joined = unique_configs.into_iter().collect::<Vec<_>>().join(", ");
        return Err(BomError::AmbiguousDrawingConfig {
            sheet: sheet.name.clone(),
            configs: joined,
        });
    }
    let (model_ref, cfg_name) = first_ref.ok_or_else(|| BomError::InvalidEntry {
        reason: format!("drawing sheet '{}' references no model", sheet.name),
    })?;
    let (model_path, model_doc) = resolver
        .resolve(model_ref, drawing_path.parent())
        .ok_or_else(|| BomError::InvalidEntry {
            reason: format!("referenced drawing model '{model_ref}' not found"),
        })?;
    let selected_cfg = if cfg_name.is_empty() {
        default_config_name(&model_doc)
    } else {
        cfg_name.to_owned()
    };
    Ok((model_path, model_doc, selected_cfg))
}

fn resolve_part_config(part_path: &Path, part: &Document, config: &BomConfig) -> Result<String> {
    let fields = map_properties(&part.global_properties, config);
    if let Some(kind) = fields.get("kind")
        && let Some(enf) = config
            .enforce_configuration_for_kind
            .iter()
            .find(|e| e.kind.eq_ignore_ascii_case(kind))
    {
        if find_configuration(part, &enf.config_name).is_some() {
            return Ok(enf.config_name.clone());
        }
        return Err(BomError::ConfigNotFound {
            config_name: enf.config_name.clone(),
            document: part_path.display().to_string(),
        });
    }
    Ok(default_config_name(part))
}

fn build_node(
    doc_path: &Path,
    doc: &Document,
    config_name: &str,
    windows_path: Option<String>,
    state: &mut BuildState<'_>,
    depth: usize,
) -> Result<BomNode> {
    let cfg = find_configuration(doc, config_name)
        .or_else(|| doc.configurations.first())
        .cloned()
        .unwrap_or_default();

    let mut merged_props = doc.global_properties.clone();
    for (k, v) in &cfg.properties {
        merged_props.insert(k.clone(), v.clone());
    }
    let fields = map_properties(&merged_props, state.config);
    let default_kind = default_kind_for(doc.doc_type);
    let kind = fields
        .get("kind")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| default_kind.to_owned());

    let mut node = BomNode {
        name: file_stem_or_name(doc_path),
        number: fields.get("number").cloned().unwrap_or_default(),
        kind,
        doc_type: doc.doc_type,
        configuration: cfg.name.clone(),
        source_path: Some(doc_path.display().to_string()),
        windows_path,
        quantity: 1,
        count: 1,
        dim1: parse_dim(fields.get("dim1")),
        dim2: parse_dim(fields.get("dim2")),
        material_number: fields
            .get("material_number")
            .filter(|s| !s.is_empty())
            .cloned(),
        is_cutlist_item: false,
        is_part_in_part: false,
        is_synthesized: false,
        is_missing: false,
        fields,
        diagnostics: Vec::new(),
        children: Vec::new(),
    };

    if apply_kind_pre_rules(&mut node, state.config) {
        return Ok(node);
    }

    if state.config.max_depth.is_none_or(|limit| depth < limit) {
        let visit_key = format!("{}::{}", doc_path.display(), cfg.name).to_ascii_lowercase();
        if state.visited.insert(visit_key.clone()) {
            populate_children(doc_path, &cfg, &mut node, state, depth)?;
            state.visited.remove(&visit_key);
        } else if state.config.structure_validations.detect_circular {
            record_circular_diagnostic(&mut node, doc_path, &cfg.name);
        }
    }

    if let Some(rule) = state.config.kind_rule(&node.kind)
        && let Some(mat_kind) = &rule.synthesize_material_child
    {
        attach_material_child(&mut node, mat_kind);
    }

    Ok(node)
}

fn populate_children(
    parent_path: &Path,
    cfg: &Configuration,
    parent_node: &mut BomNode,
    state: &mut BuildState<'_>,
    depth: usize,
) -> Result<()> {
    for comp in &cfg.components {
        if should_exclude_component(comp, state.config) {
            continue;
        }
        process_assembly_component(parent_path, comp, parent_node, state, depth)?;
    }
    if state.config.expand_cut_lists {
        for item in &cfg.cut_list {
            if state.config.filter.exclude_zero_count_cutlist && item.quantity <= 0 {
                continue;
            }
            process_cutlist_item(item, parent_node, state.config);
        }
    }
    Ok(())
}

fn process_assembly_component(
    parent_path: &Path,
    comp: &Component,
    parent_node: &mut BomNode,
    state: &mut BuildState<'_>,
    depth: usize,
) -> Result<()> {
    if comp.path.is_empty() {
        return Ok(());
    }
    let Some((child_path, child_doc)) = state.resolver.resolve(&comp.path, parent_path.parent())
    else {
        parent_node.children.push(missing_component_node(comp));
        return Ok(());
    };
    let child_cfg = if comp.configuration_name.is_empty() {
        default_config_name(&child_doc)
    } else {
        comp.configuration_name.clone()
    };
    let child_node = build_node(
        &child_path,
        &child_doc,
        &child_cfg,
        Some(comp.path.clone()),
        state,
        depth.saturating_add(1),
    )?;
    if state.config.is_excluded_kind(&child_node.kind) {
        return Ok(());
    }
    if let Some(existing) =
        find_matching_child(&mut parent_node.children, &child_node, state.config)
    {
        existing.quantity = existing.quantity.saturating_add(1);
    } else {
        parent_node.children.push(child_node);
    }
    Ok(())
}

fn find_matching_child<'a>(
    children: &'a mut [BomNode],
    candidate: &BomNode,
    config: &BomConfig,
) -> Option<&'a mut BomNode> {
    match config.aggregation_mode {
        AggregationMode::ByNumber => {
            if candidate.number.is_empty() {
                return None;
            }
            children
                .iter_mut()
                .find(|c| !c.is_cutlist_item && c.number == candidate.number)
        }
        AggregationMode::ByPathAndConfig => {
            let cand_key = candidate
                .source_path
                .as_deref()
                .or(candidate.windows_path.as_deref())
                .unwrap_or(&candidate.name);
            children.iter_mut().find(|c| {
                if c.is_cutlist_item {
                    return false;
                }
                let key = c
                    .source_path
                    .as_deref()
                    .or(c.windows_path.as_deref())
                    .unwrap_or(&c.name);
                key.eq_ignore_ascii_case(cand_key)
                    && c.configuration
                        .eq_ignore_ascii_case(&candidate.configuration)
            })
        }
    }
}

fn process_cutlist_item(item: &CutListItem, parent_node: &mut BomNode, config: &BomConfig) {
    let fields = map_properties(&item.properties, config);
    let kind = fields
        .get("kind")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "MT".to_owned());
    if config.is_excluded_kind(&kind) {
        return;
    }

    let is_part_in_part =
        item.properties.contains_key(PART_IN_PART_GUID_PROP) || kind.eq_ignore_ascii_case("FT");
    let item_count = u64::try_from(item.quantity.max(0)).unwrap_or(0);
    let (dim1, dim2, quantity, count) = if is_part_in_part {
        (Some(1.0), Some(0.0), item_count.max(1), 0)
    } else {
        (
            parse_dim(fields.get("dim1")),
            parse_dim(fields.get("dim2")),
            1,
            item_count,
        )
    };
    let number = fields.get("number").cloned().unwrap_or_default();

    if let Some(existing) = parent_node
        .children
        .iter_mut()
        .find(|c| c.is_cutlist_item && c.number == number && c.dim1 == dim1 && c.dim2 == dim2)
    {
        if is_part_in_part {
            existing.quantity = existing.quantity.saturating_add(quantity);
        } else {
            existing.count = existing.count.saturating_add(count);
        }
        return;
    }

    parent_node.children.push(BomNode {
        name: item.name.clone(),
        number,
        kind,
        doc_type: DocumentType::Part,
        configuration: String::new(),
        source_path: None,
        windows_path: None,
        quantity,
        count,
        dim1,
        dim2,
        material_number: fields
            .get("material_number")
            .filter(|s| !s.is_empty())
            .cloned(),
        is_cutlist_item: true,
        is_part_in_part,
        is_synthesized: false,
        is_missing: false,
        fields,
        diagnostics: Vec::new(),
        children: Vec::new(),
    });
}

fn attach_material_child(parent: &mut BomNode, mat_kind: &str) {
    let mat_dim1 = parent.dim1;
    let mat_dim2 = parent.dim2;
    parent.dim1 = Some(0.0);
    parent.dim2 = Some(0.0);
    let mat_number = parent.material_number.clone().unwrap_or_default();

    parent.children.push(BomNode {
        name: "Materialsatz".to_owned(),
        number: mat_number,
        kind: mat_kind.to_owned(),
        doc_type: DocumentType::Part,
        configuration: String::new(),
        source_path: None,
        windows_path: None,
        quantity: 1,
        count: 1,
        dim1: mat_dim1,
        dim2: mat_dim2,
        material_number: None,
        is_cutlist_item: true,
        is_part_in_part: false,
        is_synthesized: true,
        is_missing: false,
        fields: BTreeMap::new(),
        diagnostics: Vec::new(),
        children: Vec::new(),
    });
}

fn missing_component_node(comp: &Component) -> BomNode {
    let raw_name = extract_filename(&comp.path).unwrap_or(&comp.name);
    let name = strip_instance_suffix(raw_name).to_owned();
    let doc_type = if name.to_ascii_lowercase().ends_with(".sldasm") {
        DocumentType::Assembly
    } else {
        DocumentType::Part
    };
    BomNode {
        name,
        number: String::new(),
        kind: "MISSING".to_owned(),
        doc_type,
        configuration: comp.configuration_name.clone(),
        source_path: None,
        windows_path: Some(comp.path.clone()),
        quantity: 1,
        count: 1,
        dim1: None,
        dim2: None,
        material_number: None,
        is_cutlist_item: false,
        is_part_in_part: false,
        is_synthesized: false,
        is_missing: true,
        fields: BTreeMap::new(),
        diagnostics: vec![BomDiagnostic {
            severity: DiagnosticSeverity::Error,
            code: "missing_reference".to_owned(),
            message: format!("referenced document '{}' not found", comp.path),
        }],
        children: Vec::new(),
    }
}

fn should_exclude_component(comp: &Component, config: &BomConfig) -> bool {
    let f = &config.filter;
    (f.exclude_suppressed && comp.is_suppressed)
        || (f.exclude_hidden && comp.is_hidden)
        || (f.exclude_from_bom && comp.exclude_from_bom)
        || (f.exclude_virtual && comp.is_virtual)
}

fn record_circular_diagnostic(node: &mut BomNode, doc_path: &Path, cfg_name: &str) {
    node.diagnostics.push(BomDiagnostic {
        severity: DiagnosticSeverity::Error,
        code: "bom_is_circular".to_owned(),
        message: format!(
            "circular reference detected for '{}' (configuration '{cfg_name}')",
            doc_path.display()
        ),
    });
}

fn default_kind_for(doc_type: DocumentType) -> &'static str {
    match doc_type {
        DocumentType::Assembly => "BG",
        DocumentType::Part => "KT",
        DocumentType::Drawing => "DRW",
    }
}

fn apply_kind_pre_rules(node: &mut BomNode, config: &BomConfig) -> bool {
    let Some(rule) = config.kind_rule(&node.kind) else {
        return false;
    };
    if let Some(target) = &rule.convert_to {
        node.kind = target.clone();
    }
    rule.remove_children
}

fn collect_node_diagnostics(node: &BomNode, out: &mut Vec<BomDiagnostic>) {
    out.extend(node.diagnostics.iter().cloned());
    for child in &node.children {
        collect_node_diagnostics(child, out);
    }
}

fn map_properties(
    props: &BTreeMap<String, String>,
    config: &BomConfig,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for m in &config.mapping {
        if let Some(val) = props.get(&m.property) {
            out.insert(m.field.clone(), val.trim().to_owned());
        }
    }
    out
}

fn parse_dim(raw: Option<&String>) -> Option<f64> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    s.replace(',', ".").parse::<f64>().ok()
}

fn default_config_name(doc: &Document) -> String {
    doc.configurations
        .first()
        .map_or_else(String::new, |c| c.name.clone())
}

fn find_configuration<'a>(doc: &'a Document, name: &str) -> Option<&'a Configuration> {
    if name.is_empty() {
        return doc.configurations.first();
    }
    doc.configurations
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
}

fn normalize_derived_config(name: &str) -> String {
    match name.find('<') {
        Some(idx) => name.get(..idx).unwrap_or(name).trim().to_owned(),
        None => name.trim().to_owned(),
    }
}

fn strip_instance_suffix(name: &str) -> &str {
    let Some(dash) = name.rfind('-') else {
        return name;
    };
    if dash == 0 {
        return name;
    }
    let suffix = name.get(dash.saturating_add(1)..).unwrap_or("");
    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
        name.get(..dash).unwrap_or(name)
    } else {
        name
    }
}

fn file_stem_or_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_owned()
}
