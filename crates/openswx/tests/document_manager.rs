//! Integration tests covering the public `openswx` DocumentManager API:
//! reading, editing, reference replacement, OLE2/OLEPS, Parasolid extraction,
//! extended metadata, and error handling.

#![forbid(unsafe_code)]

use std::io::Write;

use flate2::write::{DeflateEncoder, ZlibEncoder};
use flate2::{Compression, Crc};
use openswx::container::{ContainerKind, extract_parasolid_streams, inspect_container_bytes};
use openswx::{
    DocumentType, Error, LengthUnit, PropertyScope, PropertyValue, SwxDocument, SwxEditor,
};

const MARKER_PREFIX: [u8; 6] = [0x14, 0x00, 0x06, 0x00, 0x08, 0x00];
const PARASOLID_MAGIC: [u8; 16] = [
    0x23, 0x1D, 0xD5, 0x71, 0xDA, 0x81, 0x48, 0xA2, 0xA8, 0x58, 0x98, 0xB2, 0x1B, 0x89, 0xEF, 0x99,
];

fn build_modern_container(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![0x53, 0x57, 0x58, 0x31, 0x00, 0x00, 0x00, 0x04];
    let mut central = Vec::new();
    let local_sig = [0x11u8, 0x22, 0x33, 0x44];
    let central_sig = [0x55u8, 0x66, 0x77, 0x88, 0x00, 0x00];
    let eocd_sig = [0x99u8, 0xAA, 0xBB, 0xCC];

    for (idx, (name, payload)) in streams.iter().enumerate() {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload).expect("deflate write");
        let comp = enc.finish().expect("deflate finish");
        let mut crc = Crc::new();
        crc.update(payload);

        let encoded_name: Vec<u8> = name.bytes().map(|b| b.rotate_left(4)).collect();
        let rel_offset = u32::try_from(out.len().saturating_sub(8)).expect("offset");
        let type_id = 0x20u32.saturating_add(u32::try_from(idx).expect("idx"));

        let mut fields = [0u8; 26];
        fields[0..6].copy_from_slice(&MARKER_PREFIX);
        fields[6..10].copy_from_slice(&type_id.to_le_bytes());
        fields[10..14].copy_from_slice(&crc.sum().to_le_bytes());
        fields[14..18].copy_from_slice(&u32::try_from(comp.len()).expect("comp").to_le_bytes());
        fields[18..22]
            .copy_from_slice(&u32::try_from(payload.len()).expect("uncomp").to_le_bytes());
        fields[22..24].copy_from_slice(
            &u16::try_from(encoded_name.len())
                .expect("nlen")
                .to_le_bytes(),
        );

        out.extend_from_slice(&local_sig);
        out.extend_from_slice(&fields);
        out.extend_from_slice(&encoded_name);
        out.extend_from_slice(&comp);

        central.extend_from_slice(&central_sig);
        central.extend_from_slice(&fields);
        central.extend_from_slice(&[0u8; 10]);
        central.extend_from_slice(&rel_offset.to_le_bytes());
        central.extend_from_slice(&encoded_name);
    }

    let central_offset = u32::try_from(out.len().saturating_sub(8)).expect("cd off");
    let central_size = u32::try_from(central.len()).expect("cd sz");
    let count = u16::try_from(streams.len()).expect("count");
    out.extend_from_slice(&central);
    out.extend_from_slice(&eocd_sig);
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn encode_utf16_le(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn build_sample_part_with_properties() -> Vec<u8> {
    let base = build_modern_container(&[
        ("_MO_VERSION_16000/Header", b"v16"),
        (
            "docProps/ISolidWorksInformation.xml",
            br#"<properties xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
              <propertySection name="UserDefinedProperties">
                <property name="SW-MassProp-Config-0">
                  <vt:lpstr>0.01, 0.02, 0.03, 0.005, 0.12, 39.25, 1.0, 2.0, 3.0, 0.1, 0.2, 0.3, 0, 0</vt:lpstr>
                </property>
                <property name="SW_UnitsLinear"><vt:i4>0</vt:i4></property>
              </propertySection>
            </properties>"#,
        ),
    ]);

    let mut editor = SwxEditor::from_bytes(&base).expect("editor open");
    editor
        .set_global_property("Description", "Bracket <A&B> \"1\"")
        .expect("set text");
    editor
        .set_global_property("Revision", PropertyValue::Integer(3))
        .expect("set int");
    editor
        .set_global_property("MassOverride", PropertyValue::Float(42.5))
        .expect("set float");
    editor
        .set_global_property("Approved", PropertyValue::Bool(true))
        .expect("set bool");
    editor
        .set_global_property("ReleaseDate", PropertyValue::Date("2026-01-15".to_owned()))
        .expect("set date");
    editor
        .set_configuration_property(0, "Configuration", "Default")
        .expect("set cfg0 name");
    editor
        .set_configuration_property(0, "Description", "Config-0 Override")
        .expect("set cfg0 override");
    editor
        .set_configuration_property(1, "Configuration", "Machined")
        .expect("set cfg1 name");
    editor.to_bytes().expect("to_bytes")
}

#[test]
fn custom_properties_crud_global_and_per_configuration() {
    let saved = build_sample_part_with_properties();
    let doc = SwxDocument::from_bytes(&saved, DocumentType::Part).expect("parse saved");

    assert_eq!(doc.version(), 16000);
    assert_eq!(doc.length_unit(), Some(LengthUnit::Millimetres));
    assert_eq!(
        doc.global_properties()
            .get("Description")
            .map(String::as_str),
        Some("Bracket <A&B> \"1\"")
    );
    assert_eq!(
        doc.global_properties().get("Revision").map(String::as_str),
        Some("3")
    );
    assert_eq!(
        doc.global_properties().get("Approved").map(String::as_str),
        Some("Yes")
    );
    assert_eq!(doc.configurations().len(), 2);
    assert_eq!(doc.configurations()[0].name, "Default");
    assert_eq!(
        doc.configurations()[0]
            .properties
            .get("Description")
            .map(String::as_str),
        Some("Config-0 Override")
    );
    assert_eq!(doc.configurations()[1].name, "Machined");
    assert_eq!(
        doc.configurations()[1]
            .properties
            .get("Description")
            .map(String::as_str),
        None
    );
    let mp = doc.configurations()[0].mass_properties.expect("mass props");
    assert!((mp.mass - 39.25).abs() < 1e-9);
}

#[test]
fn custom_properties_remove_and_argument_validation() {
    let saved = build_sample_part_with_properties();
    let mut editor = SwxEditor::from_bytes(&saved).expect("reopen editor");
    assert!(matches!(
        editor.set_global_property("", "x"),
        Err(Error::InvalidArgument { .. })
    ));
    assert!(matches!(
        editor.set_configuration_property(-1, "Key", "x"),
        Err(Error::InvalidArgument { .. })
    ));
    assert!(editor.remove_global_property("Revision").expect("remove"));
    assert!(
        !editor
            .remove_global_property("DoesNotExist")
            .expect("remove missing")
    );
    assert!(
        editor
            .remove_configuration_property(0, "Description")
            .expect("remove cfg prop")
    );

    let saved2 = editor.to_bytes().expect("to_bytes 2");
    let doc2 = SwxDocument::from_bytes(&saved2, DocumentType::Part).expect("parse saved 2");
    assert!(!doc2.global_properties().contains_key("Revision"));
    assert_eq!(
        doc2.global_properties()
            .get("Description")
            .map(String::as_str),
        Some("Bracket <A&B> \"1\"")
    );
    assert_eq!(
        doc2.configurations()[0]
            .properties
            .get("Description")
            .map(String::as_str),
        None
    );
}

#[test]
fn replaces_drawing_references_across_keywords_replaceref_and_header2() {
    let old_path = r"C:\Work\PartA.SLDPRT";
    let new_path = r"D:\Archive\2026\PartA_RevC.SLDPRT";

    let keywords = format!(
        "\x01\x02<Keywords><Sheet Type=\"Sheet\" Name=\"Sheet1\"><View Name=\"View1\" Description=\"Default\">{old_path}</View></Sheet></Keywords>"
    );

    let mut replace_ref = Vec::new();
    replace_ref.extend_from_slice(&[0xFF, 0xFE, 0xFF, u8::try_from(old_path.len()).expect("len")]);
    replace_ref.extend_from_slice(&encode_utf16_le(old_path));
    replace_ref.extend_from_slice(&[0, 0]);

    let mut header2 = Vec::new();
    header2.extend_from_slice(&u32::try_from(old_path.len()).expect("len").to_le_bytes());
    header2.extend_from_slice(&encode_utf16_le(old_path));
    header2.extend_from_slice(&[0, 0]);

    let container = build_modern_container(&[
        ("swXmlContents/KeyWords", keywords.as_bytes()),
        ("SwDocMgrTempStorage/ReplaceRef", &replace_ref),
        ("Header2", &header2),
    ]);

    let mut editor = SwxEditor::from_bytes(&container).expect("editor");
    let report = editor
        .replace_external_reference(r"c:\work\parta.sldprt", new_path)
        .expect("replace");
    assert_eq!(report.keywords_hits, 1);
    assert_eq!(report.replace_ref_hits, 1);
    assert_eq!(report.header2_hits, 1);
    assert_eq!(report.total(), 3);

    let updated = editor.to_bytes().expect("to_bytes");
    let doc = SwxDocument::from_bytes(&updated, DocumentType::Drawing).expect("parse drawing");
    assert_eq!(doc.sheets().len(), 1);
    assert_eq!(doc.sheets()[0].views[0].referenced_document, new_path);
    assert_eq!(doc.doc().replacement_references, vec![new_path.to_owned()]);
    assert_eq!(doc.doc().header_references, vec![new_path.to_owned()]);
}

#[test]
fn extracts_embedded_parasolid_streams_from_modern_container() {
    let ps_payload = b"PS\0\0**PART1;MC=test;END;";
    let mut zenc = ZlibEncoder::new(Vec::new(), Compression::default());
    zenc.write_all(ps_payload).expect("zlib write");
    let zbytes = zenc.finish().expect("zlib finish");

    let mut wrapped = Vec::new();
    wrapped.extend_from_slice(&PARASOLID_MAGIC);
    wrapped.extend_from_slice(&u32::try_from(ps_payload.len()).expect("usz").to_le_bytes());
    wrapped.extend_from_slice(&u32::try_from(zbytes.len()).expect("csz").to_le_bytes());
    wrapped.extend_from_slice(&zbytes);

    let container = build_modern_container(&[
        ("Contents/Config-0-Partition", &wrapped),
        ("docProps/custom.xml", b"<properties/>"),
    ]);

    let inspection = inspect_container_bytes(&container).expect("inspect");
    assert_eq!(inspection.kind, ContainerKind::Modern);
    let extraction = extract_parasolid_streams(&inspection);
    assert_eq!(extraction.payloads.len(), 1);
    assert_eq!(extraction.payloads[0].configuration_index, Some(0));
    assert!(!extraction.payloads[0].ghost_partition);
    assert_eq!(extraction.payloads[0].payload.data, ps_payload);
}

#[test]
fn parses_cutlist_virtual_components_bbox_and_bmp_preview() {
    let cutlist = br#"<CutList>
      <Feature Name="Weldment Tube 40x40">
        <CustomProperty Name="QUANTITY">4</CustomProperty>
        <CustomProperty Name="LENGTH">1250</CustomProperty>
      </Feature>
    </CutList>"#;
    let comp_tree = br#"<swSolidWorks>
      <swHeader>
        <swFile id="0" swPath="C:\Assy\Main.SLDASM"/>
        <swFile id="1" swPath="Part1^Main.SLDPRT"/>
      </swHeader>
      <swModelList>
        <swModel id="m0" swFileRef="0" swConfigurationId="0" swConfigurationName="Default">
          <swReference swName="Part1^Main-1" swModelRef="m1" swIsVirtual="YES" swSuppressed="NO" swHidden="NO" swExcludeFromBOM="NO"/>
        </swModel>
        <swModel id="m1" swFileRef="1" swConfigurationId="0" swConfigurationName="Default"/>
      </swModelList>
    </swSolidWorks>"#;

    let mut bbox = Vec::new();
    bbox.extend_from_slice(b"moBBoxCenterData_c\0\0\0\0");
    for v in [0.5f64, -0.25, 1.0, 2.5] {
        bbox.extend_from_slice(&v.to_le_bytes());
    }
    let mut dib = vec![0u8; 40];
    dib[4..8].copy_from_slice(&40u32.to_le_bytes());
    dib[18..20].copy_from_slice(&24u16.to_le_bytes());

    let container = build_modern_container(&[
        ("swXmlContents/COMPINSTANCETREE", comp_tree),
        ("docProps/Config-0-Cutlist-Properties.xml", cutlist),
        ("Contents/Config-0-Header", &bbox),
        ("Preview", &dib),
    ]);

    let doc = SwxDocument::from_bytes(&container, DocumentType::Assembly).expect("parse assembly");
    assert_eq!(doc.preview_bmp().len(), 40);
    let env = doc.bounding_envelope().expect("bbox");
    assert_eq!(env.center, [0.5, -0.25, 1.0]);
    assert_eq!(env.radius, 2.5);
    assert_eq!(doc.configurations()[0].cut_list.len(), 1);
    assert_eq!(doc.configurations()[0].cut_list[0].quantity, 4);
    assert!(doc.configurations()[0].components[0].is_virtual);
    assert_eq!(doc.virtual_components().len(), 1);
}

#[test]
fn rejects_empty_invalid_and_zip_opc_inputs() {
    assert!(matches!(
        SwxDocument::from_bytes(&[], DocumentType::Part),
        Err(Error::InvalidFormat { .. })
    ));
    assert!(matches!(
        SwxDocument::from_bytes(b"not a solidworks file at all", DocumentType::Part),
        Err(Error::InvalidFormat { .. })
    ));
    assert!(matches!(
        inspect_container_bytes(b"PK\x03\x04dummy zip"),
        Err(Error::UnsupportedFormat { .. })
    ));
}

#[test]
fn third_party_streams_and_storage_stores_crud_roundtrip() {
    let base = build_modern_container(&[("docProps/custom.xml", b"<Properties/>")]);
    let mut editor = SwxEditor::from_bytes(&base).expect("open editor");

    editor
        .set_third_party_stream("AddInData", b"hello-addin".to_vec())
        .expect("set simple stream");
    editor
        .set_third_party_stream("SecondStream", vec![1, 2, 3, 4])
        .expect("set second stream");

    let mut store_a = std::collections::BTreeMap::new();
    store_a.insert("SubA".to_owned(), b"PayloadA".to_vec());
    store_a.insert("Nested/SubB".to_owned(), b"PayloadB".to_vec());
    store_a.insert("Large".to_owned(), vec![0xABu8; 5000]);
    editor
        .set_third_party_storage_store("StoreA", store_a.clone())
        .expect("set StoreA");

    let mut store_b = std::collections::BTreeMap::new();
    store_b.insert("Only".to_owned(), b"KeepMe".to_vec());
    editor
        .set_third_party_storage_store("StoreB", store_b.clone())
        .expect("set StoreB");

    let saved = editor.to_bytes().expect("serialize");

    assert_eq!(
        SwxDocument::list_third_party_streams_from_bytes(&saved).expect("list streams"),
        vec!["AddInData".to_owned(), "SecondStream".to_owned()]
    );
    assert_eq!(
        SwxDocument::read_third_party_stream_from_bytes(&saved, "AddInData").expect("read stream"),
        Some(b"hello-addin".to_vec())
    );
    assert_eq!(
        SwxDocument::list_third_party_storage_stores_from_bytes(&saved).expect("list stores"),
        vec!["StoreA".to_owned(), "StoreB".to_owned()]
    );
    assert_eq!(
        SwxDocument::read_third_party_storage_store_from_bytes(&saved, "StoreA")
            .expect("read StoreA"),
        Some(store_a)
    );

    let mut editor2 = SwxEditor::from_bytes(&saved).expect("reopen editor");
    assert!(editor2.remove_third_party_stream("SecondStream"));
    assert!(!editor2.remove_third_party_stream("DoesNotExist"));
    assert!(
        editor2
            .remove_third_party_storage_store("StoreA")
            .expect("remove StoreA")
    );
    let saved2 = editor2.to_bytes().expect("serialize 2");

    assert_eq!(
        SwxDocument::list_third_party_streams_from_bytes(&saved2).expect("list streams 2"),
        vec!["AddInData".to_owned()]
    );
    assert_eq!(
        SwxDocument::list_third_party_storage_stores_from_bytes(&saved2).expect("list stores 2"),
        vec!["StoreB".to_owned()]
    );
    assert_eq!(
        SwxDocument::read_third_party_storage_store_from_bytes(&saved2, "StoreB")
            .expect("read StoreB"),
        Some(store_b)
    );
}

#[test]
fn unreadable_property_streams_fail_without_discarding_bytes() {
    let cases: [(&str, &[u8]); 3] = [
        ("invalid_utf8", &[0xFF, 0xFE, 0x00, 0x80]),
        (
            "truncated_xml",
            b"<Properties><propertySection name=\"UserDefinedProperties\">",
        ),
        ("wrong_root", b"<NotProperties><item/></NotProperties>"),
    ];
    for (label, bad_bytes) in cases {
        let container = build_modern_container(&[
            ("docProps/custom.xml", bad_bytes),
            ("docProps/Config-0-Properties.xml", bad_bytes),
        ]);
        let mut editor = SwxEditor::from_bytes(&container).expect("open editor");
        assert!(
            matches!(
                editor.set_global_property("NewKey", "Val"),
                Err(Error::InvalidFormat { .. })
            ),
            "global upsert should fail for {label}"
        );
        assert!(
            matches!(
                editor.remove_global_property("NewKey"),
                Err(Error::InvalidFormat { .. })
            ),
            "global remove should fail for {label}"
        );
        assert!(
            matches!(
                editor.set_configuration_property(0, "NewKey", "Val"),
                Err(Error::InvalidFormat { .. })
            ),
            "config upsert should fail for {label}"
        );
        assert!(
            matches!(
                editor.remove_configuration_property(0, "NewKey"),
                Err(Error::InvalidFormat { .. })
            ),
            "config remove should fail for {label}"
        );
        assert_eq!(
            editor.stream("docProps/custom.xml"),
            Some(bad_bytes),
            "global stream must stay unchanged for {label}"
        );
        assert_eq!(
            editor.stream("docProps/Config-0-Properties.xml"),
            Some(bad_bytes),
            "config stream must stay unchanged for {label}"
        );
    }
}

#[test]
fn rejects_invalid_xml_control_chars_and_preserves_existing_properties() {
    let base = build_modern_container(&[("docProps/custom.xml", b"<Properties/>")]);
    let mut editor = SwxEditor::from_bytes(&base).expect("open editor");
    editor
        .set_global_property("Safe", "Ümlaut € <A&B> \"1\" '2'")
        .expect("valid unicode and xml punctuation");

    assert!(matches!(
        editor.set_global_property("Bad\u{0001}Name", "ok"),
        Err(Error::InvalidArgument { .. })
    ));
    assert!(matches!(
        editor.set_global_property("Other", "val\u{0001}bad"),
        Err(Error::InvalidArgument { .. })
    ));
    assert!(matches!(
        editor.set_configuration_property(0, "CfgBad", "x\u{0000}y"),
        Err(Error::InvalidArgument { .. })
    ));

    let saved = editor.to_bytes().expect("serialize");
    let doc = SwxDocument::from_bytes(&saved, DocumentType::Part).expect("parse");
    assert_eq!(
        doc.global_properties().get("Safe").map(String::as_str),
        Some("Ümlaut € <A&B> \"1\" '2'")
    );
    assert!(!doc.global_properties().contains_key("Other"));
}

#[test]
fn atomic_save_replaces_existing_file_and_cleans_up_temp_files() {
    let dir = std::env::temp_dir().join(format!("openswx_atomic_save_{}", std::process::id()));
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let target = dir.join("Part.SLDPRT");

    let initial = build_sample_part_with_properties();
    std::fs::write(&target, &initial).expect("write initial");

    let mut editor = SwxEditor::open(&target).expect("open target");
    editor
        .set_global_property("Author", "AtomicSave")
        .expect("set prop");
    editor.save(&target).expect("atomic save");

    let doc = SwxDocument::open(&target).expect("reopen saved");
    assert_eq!(
        doc.global_properties().get("Author").map(String::as_str),
        Some("AtomicSave")
    );

    // Ensure no leftover temporary files remain in the target directory.
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .expect("read dir")
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
        .collect();
    assert_eq!(entries, vec!["Part.SLDPRT".to_owned()]);

    // Saving into a nonexistent directory fails cleanly without touching the original file.
    let missing_dir_target = dir.join("does_not_exist").join("Out.SLDPRT");
    assert!(matches!(
        editor.save(&missing_dir_target),
        Err(Error::Io { .. })
    ));

    drop(std::fs::remove_dir_all(&dir));
}

#[test]
fn typed_property_reads_property_scope_navigation_and_parasolid_convenience() {
    let custom_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<Properties xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <propertySection name="UserDefinedProperties">
    <property name="Mass" pid="2"><vt:r8>12.5</vt:r8></property>
    <property name="" pid="16777218"><vt:lpstr>"SW-Mass@@Default@Part.SLDPRT"</vt:lpstr></property>
    <property name="Approved" pid="3"><vt:bool>Yes</vt:bool></property>
  </propertySection>
</Properties>"#;
    let base = build_modern_container(&[
        ("docProps/custom.xml", custom_xml),
        ("docProps/Config-0-Properties.xml", b"<ConfigProperties/>"),
    ]);

    let mut editor = SwxEditor::from_bytes(&base).expect("editor");
    editor
        .set_property(PropertyScope::Global, "Revision", PropertyValue::Integer(7))
        .expect("set global via scope");
    editor
        .set_property(PropertyScope::Configuration(0), "Configuration", "Default")
        .expect("set cfg name via scope");
    editor
        .set_property(PropertyScope::Configuration(0), "Finish", "Anodized")
        .expect("set cfg prop via scope");

    let saved = editor.to_bytes().expect("to_bytes");

    // Typed property reads preserve both types and linked formula expressions.
    let typed = SwxDocument::read_typed_global_properties_from_bytes(&saved).expect("typed props");
    let mass = typed.iter().find(|p| p.name == "Mass").expect("Mass");
    assert_eq!(mass.value, PropertyValue::Float(12.5));
    assert_eq!(
        mass.expression.as_deref(),
        Some("\"SW-Mass@@Default@Part.SLDPRT\"")
    );
    let rev = typed
        .iter()
        .find(|p| p.name == "Revision")
        .expect("Revision");
    assert_eq!(rev.value, PropertyValue::Integer(7));
    let approved = typed
        .iter()
        .find(|p| p.name == "Approved")
        .expect("Approved");
    assert_eq!(approved.value, PropertyValue::Bool(true));

    // Direct SwxDocument navigation helpers.
    let doc = SwxDocument::from_bytes(&saved, DocumentType::Part).expect("open doc");
    assert_eq!(doc.global_property("Revision"), Some("7"));
    assert_eq!(
        doc.configuration_by_name("default").map(|c| c.index),
        Some(0)
    );
    assert_eq!(
        doc.configuration_by_index(0).map(|c| c.name.as_str()),
        Some("Default")
    );
    assert_eq!(
        doc.configuration_property("DEFAULT", "Finish"),
        Some("Anodized")
    );
    assert!(doc.configuration_by_name("Missing").is_none());

    // High-level Parasolid convenience helper works directly on bytes.
    let ps = SwxDocument::extract_parasolid_streams_from_bytes(&saved).expect("ps");
    assert!(ps.payloads.is_empty());
}
