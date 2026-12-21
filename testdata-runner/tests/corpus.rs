//! Integration tests exercising `openswx` against the local `../testdata` corpus.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use openswx::{ContainerKind, SwxDocument, SwxEditor, inspect_container};

fn testdata_root() -> PathBuf {
    std::env::var_os("OPENSWX_TESTDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testdata"))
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
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(
                ext.to_ascii_lowercase().as_str(),
                "sldprt" | "sldasm" | "slddrw"
            )
        {
            out.push(path);
        }
    }
}

fn is_expected_invalid_fixture(path: &Path) -> bool {
    let s = path.to_string_lossy().to_ascii_lowercase();
    s.contains("crash_invalidfile") || s.contains("brokendi")
}

#[test]
fn corpus_never_panics_and_parses_valid_files() {
    let root = testdata_root();
    assert!(
        root.exists(),
        "testdata directory missing at {}",
        root.display()
    );

    let mut files = Vec::new();
    collect_cad_files(&root, &mut files);
    assert!(!files.is_empty(), "no .sldprt/.sldasm/.slddrw files found");

    let mut parsed_ok = 0usize;
    let mut unexpected_failures = Vec::new();

    for path in &files {
        let insp = inspect_container(path);
        let doc = SwxDocument::open(path);

        match (insp, doc) {
            (Ok(insp), Ok(swx)) => {
                parsed_ok = parsed_ok.saturating_add(1);
                let json = serde_json::to_string(swx.doc()).expect("JSON serialization failed");
                assert!(!json.is_empty());

                if insp.kind == ContainerKind::Modern {
                    let mut editor = SwxEditor::open(path).expect("SwxEditor::open failed");
                    editor
                        .set_global_property("OPENSWX_TEST_PROP", "ok")
                        .expect("set_global_property failed");
                    let bytes = editor.to_bytes().expect("to_bytes failed");
                    let reopened = SwxDocument::from_bytes(&bytes, swx.doc_type())
                        .expect("reopen after edit failed");
                    assert_eq!(
                        reopened
                            .global_properties()
                            .get("OPENSWX_TEST_PROP")
                            .map(String::as_str),
                        Some("ok")
                    );
                }
            }
            (_, Err(err)) if !is_expected_invalid_fixture(path) => {
                unexpected_failures.push(format!("{}: {err}", path.display()));
            }
            (Err(err), _) if !is_expected_invalid_fixture(path) => {
                unexpected_failures.push(format!("{}: inspect failed: {err}", path.display()));
            }
            _ => {}
        }
    }

    assert!(parsed_ok > 0, "expected at least one parsed SolidWorks file");
    assert!(
        unexpected_failures.is_empty(),
        "unexpected failures ({}):\n{}",
        unexpected_failures.len(),
        unexpected_failures.join("\n")
    );
}
