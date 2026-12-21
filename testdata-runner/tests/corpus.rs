//! Integration tests exercising `openswx` against the local `../testdata` corpus.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use openswx::container::{ContainerKind, extract_parasolid_streams, inspect_container};
use openswx::drawing::{CachedSheetStreams, read_cached_sheet};
use openswx::{SvgOptions, SwxDocument, SwxEditor, write_sheet_svg};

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

#[test]
fn real_modern_parts_extract_parasolid_streams() {
    let root = testdata_root();
    let mut files = Vec::new();
    collect_cad_files(&root, &mut files);

    let mut checked_parts = 0usize;
    let mut with_parasolid = 0usize;

    for path in files.iter().filter(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("sldprt"))
    }) {
        let Ok(insp) = inspect_container(path) else {
            continue;
        };
        if insp.kind != ContainerKind::Modern {
            continue;
        }
        checked_parts = checked_parts.saturating_add(1);
        let extraction = extract_parasolid_streams(&insp);
        if !extraction.payloads.is_empty() {
            with_parasolid = with_parasolid.saturating_add(1);
            for payload in &extraction.payloads {
                assert!(
                    payload.payload.data.starts_with(b"PS\0\0"),
                    "expected PS\\0\\0 header in {}",
                    path.display()
                );
            }
        }
    }

    assert!(checked_parts > 0, "no modern .SLDPRT files in testdata");
    assert!(
        with_parasolid > 0,
        "expected at least one modern .SLDPRT with embedded Parasolid streams"
    );
}

#[test]
fn real_legacy_ole2_files_read_properties_and_configs() {
    let root = testdata_root();
    let mut files = Vec::new();
    collect_cad_files(&root, &mut files);

    let mut ole2_count = 0usize;
    let mut ole2_with_props = 0usize;

    for path in &files {
        let Ok(insp) = inspect_container(path) else {
            continue;
        };
        if insp.kind != ContainerKind::Ole2 {
            continue;
        }
        ole2_count = ole2_count.saturating_add(1);
        let doc = SwxDocument::open(path).expect("OLE2 file should open");
        let has_props = !doc.global_properties().is_empty()
            || doc.configurations().iter().any(|c| !c.properties.is_empty());
        if has_props {
            ole2_with_props = ole2_with_props.saturating_add(1);
        }
    }

    assert!(ole2_count > 0, "no legacy OLE2 files in testdata");
    assert!(
        ole2_with_props > 0,
        "expected legacy OLE2 files to yield properties via OLEPS"
    );
}

#[test]
fn real_drawings_parse_sheets_and_export_svg() {
    let root = testdata_root();
    let mut files = Vec::new();
    collect_cad_files(&root, &mut files);

    let mut modern_drawings = 0usize;
    let mut svg_exported = 0usize;

    for path in files.iter().filter(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("slddrw"))
    }) {
        let Ok(insp) = inspect_container(path) else {
            continue;
        };
        if insp.kind != ContainerKind::Modern {
            continue;
        }
        modern_drawings = modern_drawings.saturating_add(1);
        let doc = SwxDocument::open(path).expect("drawing should open");
        assert!(
            !doc.sheets().is_empty(),
            "expected at least one sheet in {}",
            path.display()
        );
        let stream_bytes = |name: &str| -> &[u8] {
            insp.streams
                .iter()
                .find(|s| s.selected_as_primary && s.name == name)
                .map_or(&[], |s| s.decoded_data.as_slice())
        };
        let cached = CachedSheetStreams {
            keywords: stream_bytes("swXmlContents/KeyWords"),
            definition: stream_bytes("Contents/Definition"),
            vb_lists: stream_bytes("Contents/VBLists"),
            tables: stream_bytes("swXmlContents/Tables"),
            display_lists: stream_bytes("Contents/DisplayLists"),
            sketch_bitmap: stream_bytes("Contents/SketchBitmap0"),
            printing: stream_bytes("Contents/Printing"),
        };
        if let Ok(sheet_geom) = read_cached_sheet(&cached, "")
            && let Ok(svg) = write_sheet_svg(&sheet_geom, SvgOptions::default())
            && svg.contains("<svg")
        {
            svg_exported = svg_exported.saturating_add(1);
        }
    }

    assert!(modern_drawings > 0, "no modern .SLDDRW files in testdata");
    assert!(
        svg_exported > 0,
        "expected at least one modern .SLDDRW to export SVG"
    );
}
