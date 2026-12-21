//! Standalone corpus runner exercising `openswx` against real SolidWorks files.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use openswx::container::{ContainerKind, inspect_container};
use openswx::{DocumentType, SwxDocument, SwxEditor};

#[derive(Default)]
struct CorpusStats {
    total_files: usize,
    modern_containers: usize,
    ole2_containers: usize,
    inspect_failures: usize,
    parse_ok: usize,
    parse_failures: usize,
    json_ok: usize,
    edit_roundtrip_ok: usize,
    edit_roundtrip_failures: usize,
    by_type: BTreeMap<&'static str, usize>,
    failures: Vec<(PathBuf, String)>,
}

fn is_supported_cad_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "sldprt" | "sldasm" | "slddrw"
    )
}

fn collect_cad_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_cad_files(&path, out);
        } else if is_supported_cad_file(&path) {
            out.push(path);
        }
    }
}

fn test_modern_roundtrip(path: &Path, doc_type: DocumentType) -> Result<(), String> {
    let mut editor = SwxEditor::open(path).map_err(|e| format!("editor open: {e}"))?;
    editor
        .set_global_property("OPENSWX_TEST_PROP", "roundtrip_ok")
        .map_err(|e| format!("set_global_property: {e}"))?;
    let bytes = editor.to_bytes().map_err(|e| format!("to_bytes: {e}"))?;
    let reopened =
        SwxDocument::from_bytes(&bytes, doc_type).map_err(|e| format!("reopen: {e}"))?;
    let val = reopened
        .global_properties()
        .get("OPENSWX_TEST_PROP")
        .map(String::as_str);
    if val != Some("roundtrip_ok") {
        return Err(format!("roundtrip property mismatch: {val:?}"));
    }
    Ok(())
}

fn process_file(path: &Path, stats: &mut CorpusStats) {
    stats.total_files = stats.total_files.saturating_add(1);
    let kind = match inspect_container(path) {
        Ok(insp) => {
            match insp.kind {
                ContainerKind::Modern => {
                    stats.modern_containers = stats.modern_containers.saturating_add(1);
                }
                ContainerKind::Ole2 => {
                    stats.ole2_containers = stats.ole2_containers.saturating_add(1);
                }
            }
            Some(insp.kind)
        }
        Err(err) => {
            stats.inspect_failures = stats.inspect_failures.saturating_add(1);
            stats
                .failures
                .push((path.to_path_buf(), format!("inspect: {err}")));
            None
        }
    };

    match SwxDocument::open(path) {
        Ok(swx) => {
            stats.parse_ok = stats.parse_ok.saturating_add(1);
            let label = match swx.doc_type() {
                DocumentType::Part => "Part",
                DocumentType::Assembly => "Assembly",
                DocumentType::Drawing => "Drawing",
            };
            *stats.by_type.entry(label).or_insert(0) += 1;

            if serde_json::to_string(swx.doc()).is_ok() {
                stats.json_ok = stats.json_ok.saturating_add(1);
            }

            if kind == Some(ContainerKind::Modern) {
                match test_modern_roundtrip(path, swx.doc_type()) {
                    Ok(()) => {
                        stats.edit_roundtrip_ok = stats.edit_roundtrip_ok.saturating_add(1);
                    }
                    Err(err) => {
                        stats.edit_roundtrip_failures =
                            stats.edit_roundtrip_failures.saturating_add(1);
                        stats.failures.push((path.to_path_buf(), err));
                    }
                }
            }
        }
        Err(err) => {
            stats.parse_failures = stats.parse_failures.saturating_add(1);
            stats
                .failures
                .push((path.to_path_buf(), format!("parse: {err}")));
        }
    }
}

fn print_report(root: &Path, stats: &CorpusStats) {
    println!("=== openswx Corpus Test Report ===");
    println!("Root:              {}", root.display());
    println!("Total CAD files:   {}", stats.total_files);
    println!("  Modern (2015+):  {}", stats.modern_containers);
    println!("  Legacy (OLE2):   {}", stats.ole2_containers);
    println!("  Inspect failed:  {}", stats.inspect_failures);
    println!("Parsed OK:         {}", stats.parse_ok);
    println!("Parse failed:      {}", stats.parse_failures);
    println!("JSON dump OK:      {}", stats.json_ok);
    println!("Edit roundtrip OK: {}", stats.edit_roundtrip_ok);
    println!("Edit failed:       {}", stats.edit_roundtrip_failures);
    for (kind, count) in &stats.by_type {
        println!("  Type {kind:10}: {count}");
    }
    if !stats.failures.is_empty() {
        println!("\nFailures ({}):", stats.failures.len());
        for (path, err) in stats.failures.iter().take(40) {
            let rel = path.strip_prefix(root).unwrap_or(path);
            println!("  - {}: {err}", rel.display());
        }
    }
}

fn main() -> ExitCode {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("OPENSWX_TESTDATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("../testdata"));

    if !root.exists() {
        eprintln!("error: testdata directory not found: {}", root.display());
        return ExitCode::FAILURE;
    }

    let mut files = Vec::new();
    collect_cad_files(&root, &mut files);

    let mut stats = CorpusStats::default();
    for file in &files {
        process_file(file, &mut stats);
    }

    print_report(&root, &stats);
    ExitCode::SUCCESS
}
