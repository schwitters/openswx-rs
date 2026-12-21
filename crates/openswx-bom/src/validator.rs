//! Structure-, drawing-, kind-matrix-, and field-level BOM validation engine.

use std::path::Path;

use openswx::{Document, DocumentType};

use crate::config::{BomConfig, KindRule, ValidationRuleConfig};
use crate::model::{BomDiagnostic, BomNode, DiagnosticSeverity};
use crate::resolver::DocumentResolver;

/// Runs all configured structure, kind-matrix, and field validations on `root`.
pub(crate) fn validate_bom_tree(root: &mut BomNode, config: &BomConfig) {
    validate_structure(root, config);
    validate_node_recursive(root, config);
}

/// Checks every view across all sheets of `drawing` against `resolver` when
/// `structure_validations.check_drawing_views` is enabled.
pub(crate) fn check_drawing_view_consistency(
    drawing_path: &Path,
    drawing: &Document,
    config: &BomConfig,
    resolver: &mut dyn DocumentResolver,
) -> Vec<BomDiagnostic> {
    if !config.structure_validations.check_drawing_views
        || drawing.doc_type != DocumentType::Drawing
    {
        return Vec::new();
    }
    let mut diags = Vec::new();
    for sheet in &drawing.sheets {
        for view in &sheet.views {
            if view.referenced_document.is_empty() {
                continue;
            }
            match resolver.resolve(&view.referenced_document, drawing_path.parent()) {
                Ok(None) => diags.push(BomDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: "broken_view_reference".to_owned(),
                    message: format!(
                        "sheet '{}' view '{}': referenced model '{}' not found",
                        sheet.name, view.name, view.referenced_document
                    ),
                }),
                Err(err) => diags.push(BomDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    code: "broken_view_reference".to_owned(),
                    message: format!("sheet '{}' view '{}': {err}", sheet.name, view.name),
                }),
                Ok(Some(resolved)) => {
                    if !view.referenced_configuration.is_empty()
                        && !resolved
                            .document
                            .configurations
                            .iter()
                            .any(|c| c.name.eq_ignore_ascii_case(&view.referenced_configuration))
                    {
                        diags.push(BomDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            code: "broken_view_configuration".to_owned(),
                            message: format!(
                                "sheet '{}' view '{}': configuration '{}' not found in '{}'",
                                sheet.name,
                                view.name,
                                view.referenced_configuration,
                                view.referenced_document
                            ),
                        });
                    }
                }
            }
        }
    }
    diags
}

fn validate_structure(root: &mut BomNode, config: &BomConfig) {
    let sv = &config.structure_validations;
    if sv.require_root_number && root.number.trim().is_empty() {
        root.diagnostics.push(BomDiagnostic {
            severity: DiagnosticSeverity::Error,
            code: "bom_has_no_number".to_owned(),
            message: format!("root BOM node '{}' has no part number", root.name),
        });
    }
    if !sv.allow_empty && root.children.is_empty() {
        root.diagnostics.push(BomDiagnostic {
            severity: DiagnosticSeverity::Error,
            code: "bom_contains_no_items".to_owned(),
            message: format!("root BOM '{}' contains no items", root.name),
        });
    }
}

fn validate_node_recursive(node: &mut BomNode, config: &BomConfig) {
    if !node.is_missing {
        if let Some(kind_rule) = config.kind_rule(&node.kind) {
            validate_kind_matrix(node, kind_rule);
        }
        for rule in &config.validations {
            if rule_applies_to_kind(rule, &node.kind) {
                check_field_rule(node, rule, config);
            }
        }
    }
    for child in &mut node.children {
        validate_node_recursive(child, config);
    }
}

fn validate_kind_matrix(node: &mut BomNode, rule: &KindRule) {
    validate_kind_quantities(node, rule);
    for req in &rule.required_fields {
        if !node_has_field(node, req) {
            push_err(
                node,
                &format!("bomitem_{req}_not_set"),
                format!(
                    "node '{}': field '{req}' is required for kind '{}'",
                    node.name, node.kind
                ),
            );
        }
    }
    for forb in &rule.forbidden_fields {
        if node_has_field(node, forb) {
            push_err(
                node,
                &format!("bomitem_{forb}_not_allowed"),
                format!(
                    "node '{}': field '{forb}' is not allowed for kind '{}'",
                    node.name, node.kind
                ),
            );
        }
    }
}

fn validate_kind_quantities(node: &mut BomNode, rule: &KindRule) {
    if rule.disallowed_as_external && !node.is_synthesized {
        push_err(
            node,
            "kind_disallowed_external",
            format!(
                "node '{}': kind '{}' is not allowed as an external item",
                node.name, node.kind
            ),
        );
    }
    if rule.require_quantity && node.quantity == 0 {
        push_err(
            node,
            "bomitem_amount_not_set",
            format!(
                "node '{}': quantity is required for kind '{}'",
                node.name, node.kind
            ),
        );
    }
    if rule.forbid_quantity && node.quantity > 0 {
        push_err(
            node,
            "bomitem_amount_not_allowed",
            format!(
                "node '{}': quantity is not allowed for kind '{}'",
                node.name, node.kind
            ),
        );
    }
    if rule.require_count && node.count == 0 {
        push_err(
            node,
            "bomitem_count_not_set",
            format!(
                "node '{}': count is required for kind '{}'",
                node.name, node.kind
            ),
        );
    }
    if rule.forbid_count && node.count > 0 {
        push_err(
            node,
            "bomitem_count_not_allowed",
            format!(
                "node '{}': count is not allowed for kind '{}'",
                node.name, node.kind
            ),
        );
    }
}

fn node_has_field(node: &BomNode, field: &str) -> bool {
    match field {
        "number" => !node.number.trim().is_empty(),
        "kind" => !node.kind.trim().is_empty(),
        "material_number" => node
            .material_number
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        "dim1" => node.dim1.is_some_and(|v| v != 0.0),
        "dim2" => node.dim2.is_some_and(|v| v != 0.0),
        other => node.fields.get(other).is_some_and(|s| !s.trim().is_empty()),
    }
}

fn rule_applies_to_kind(rule: &ValidationRuleConfig, kind: &str) -> bool {
    if !rule.for_kinds.is_empty() && !rule.for_kinds.iter().any(|k| k.eq_ignore_ascii_case(kind)) {
        return false;
    }
    !rule
        .not_for_kinds
        .iter()
        .any(|k| k.eq_ignore_ascii_case(kind))
}

fn check_field_rule(node: &mut BomNode, rule: &ValidationRuleConfig, config: &BomConfig) {
    let trimmed = match rule.field.as_str() {
        "kind" => node.kind.trim().to_owned(),
        "number" => node.number.trim().to_owned(),
        "material_number" => node
            .material_number
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_owned(),
        other => node
            .fields
            .get(other)
            .map_or("", String::as_str)
            .trim()
            .to_owned(),
    };

    if rule.not_empty && trimmed.is_empty() {
        push_rule_diag(
            node,
            rule,
            format!("node '{}': field '{}' is empty", node.name, rule.field),
        );
    }
    if rule.is_known_kind && !trimmed.is_empty() && config.kind_rule(&trimmed).is_none() {
        push_rule_diag(
            node,
            rule,
            format!("node '{}': unknown kind '{trimmed}'", node.name),
        );
    }
    if rule.digits_only
        && !trimmed.is_empty()
        && !trimmed.bytes().all(|b| b.is_ascii_digit() || b == b'-')
    {
        push_rule_diag(
            node,
            rule,
            format!(
                "node '{}': field '{}' value '{trimmed}' is not numeric",
                node.name, rule.field
            ),
        );
    }
    check_field_constraints(node, rule, &trimmed);
}

fn check_field_constraints(node: &mut BomNode, rule: &ValidationRuleConfig, trimmed: &str) {
    if !rule.allowed_values.is_empty()
        && !trimmed.is_empty()
        && !rule
            .allowed_values
            .iter()
            .any(|v| v.eq_ignore_ascii_case(trimmed))
    {
        push_rule_diag(
            node,
            rule,
            format!(
                "node '{}': field '{}' value '{trimmed}' is not allowed",
                node.name, rule.field
            ),
        );
    }
    let char_len = trimmed.chars().count();
    if let Some(min) = rule.min_len
        && !trimmed.is_empty()
        && char_len < min
    {
        push_rule_diag(
            node,
            rule,
            format!(
                "node '{}': field '{}' shorter than {min} chars",
                node.name, rule.field
            ),
        );
    }
    if let Some(max) = rule.max_len
        && char_len > max
    {
        push_rule_diag(
            node,
            rule,
            format!(
                "node '{}': field '{}' exceeds {max} chars",
                node.name, rule.field
            ),
        );
    }
}

fn push_err(node: &mut BomNode, code: &str, message: String) {
    node.diagnostics.push(BomDiagnostic {
        severity: DiagnosticSeverity::Error,
        code: code.to_owned(),
        message,
    });
}

fn push_rule_diag(node: &mut BomNode, rule: &ValidationRuleConfig, default_msg: String) {
    let message = rule.message.clone().unwrap_or(default_msg);
    node.diagnostics.push(BomDiagnostic {
        severity: rule.severity,
        code: rule.name.clone(),
        message,
    });
}
