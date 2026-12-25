//! BOM output data model and human-readable tree formatter.

use std::collections::BTreeMap;

use openswx::DocumentType;
use serde::{Deserialize, Serialize};

/// Diagnostic severity attached to a BOM node or overall BOM result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    /// Informational or non-blocking warning.
    Warning,
    /// Validation or missing-reference error.
    Error,
}

/// Diagnostic message produced during BOM generation or validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BomDiagnostic {
    /// Severity level.
    pub severity: DiagnosticSeverity,
    /// Machine-readable rule or error code.
    pub code: String,
    /// Human-readable description.
    pub message: String,
}

/// One aggregated node in the generated Bill of Materials tree.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BomNode {
    /// Display name (file stem, cut-list item name, or `"Materialsatz"`).
    pub name: String,
    /// Mapped part number (empty if absent).
    pub number: String,
    /// Resolved kind tag (e.g. `"BG"`, `"FT"`, `"KT"`, `"SC"`, `"MT"`, `"MS"`).
    pub kind: String,
    /// Source SolidWorks document type.
    pub doc_type: DocumentType,
    /// Selected SolidWorks configuration name.
    pub configuration: String,
    /// Resolved host path of the source document, when available.
    pub source_path: Option<String>,
    /// Original Windows path as stored inside SolidWorks, when available.
    pub windows_path: Option<String>,
    /// Aggregated piece quantity (for assemblies and part-in-part items).
    pub quantity: u64,
    /// Aggregated cut-list / material count.
    pub count: u64,
    /// First dimension (`Dim1`), when numeric.
    pub dim1: Option<f64>,
    /// Second dimension (`Dim2`), when numeric.
    pub dim2: Option<f64>,
    /// Material number (`MaterialNr`), when present.
    pub material_number: Option<String>,
    /// Whether this node originated from a weldment cut-list item.
    pub is_cutlist_item: bool,
    /// Whether this cut-list item was detected as an embedded part-in-part.
    pub is_part_in_part: bool,
    /// Whether this node was synthesized by a BOM rule (e.g. `FT -> MS`).
    pub is_synthesized: bool,
    /// Whether the referenced document could not be resolved on disk.
    pub is_missing: bool,
    /// Whether the component instances are suppressed.
    pub is_suppressed: bool,
    /// Whether the component instances are marked "exclude from BOM".
    pub exclude_from_bom: bool,
    /// All mapped canonical fields (`description`, `revision`, `status`, etc.).
    pub fields: BTreeMap<String, String>,
    /// Diagnostics attached specifically to this node.
    pub diagnostics: Vec<BomDiagnostic>,
    /// Child BOM items.
    pub children: Vec<BomNode>,
}

/// Complete BOM build output including root node and aggregated diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BomResult {
    /// Root BOM node.
    pub root: BomNode,
    /// All diagnostics collected across the tree.
    pub diagnostics: Vec<BomDiagnostic>,
}

/// Formats a [`BomNode`] tree as a compact, human-readable ASCII tree.
#[must_use]
pub fn format_bom_tree(root: &BomNode) -> String {
    let mut lines = Vec::new();
    render_node(root, "", true, true, &mut lines);
    lines.join("\n")
}

fn render_node(
    node: &BomNode,
    prefix: &str,
    is_last: bool,
    is_root: bool,
    lines: &mut Vec<String>,
) {
    let connector = if is_root {
        ""
    } else if is_last {
        "`-- "
    } else {
        "|-- "
    };
    let num = if node.number.is_empty() {
        "<no-number>"
    } else {
        node.number.as_str()
    };
    let mut details = format!("[{}] {} ({})", node.kind, num, node.name);
    if node.is_cutlist_item && !node.is_part_in_part {
        details.push_str(&format!(" count={}", node.count));
    } else {
        details.push_str(&format!(" qty={}", node.quantity));
    }
    if let Some(d1) = node.dim1
        && d1 != 0.0
    {
        details.push_str(&format!(" dim1={d1}"));
    }
    if let Some(d2) = node.dim2
        && d2 != 0.0
    {
        details.push_str(&format!(" dim2={d2}"));
    }
    if node.is_missing {
        details.push_str(" [MISSING]");
    }
    if node.is_suppressed {
        details.push_str(" [SUPPRESSED]");
    }
    if node.exclude_from_bom {
        details.push_str(" [EXCLUDED]");
    }
    lines.push(format!("{prefix}{connector}{details}"));

    let child_prefix = if is_root {
        String::new()
    } else if is_last {
        format!("{prefix}    ")
    } else {
        format!("{prefix}|   ")
    };
    let last_idx = node.children.len().saturating_sub(1);
    for (idx, child) in node.children.iter().enumerate() {
        render_node(child, &child_prefix, idx == last_idx, false, lines);
    }
}
