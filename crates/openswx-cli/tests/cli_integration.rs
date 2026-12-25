//! End-to-end integration tests invoking the compiled `openswx` CLI binary.

#![forbid(unsafe_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};

const MARKER_PREFIX: [u8; 6] = [0x14, 0x00, 0x06, 0x00, 0x08, 0x00];

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("openswx_cli_test_{label}_{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn build_synthetic_swx(streams: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = vec![0x53, 0x57, 0x58, 0x31, 0x00, 0x00, 0x00, 0x04];
    let mut central = Vec::new();
    for (idx, (name, payload)) in streams.iter().enumerate() {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload).expect("deflate");
        let comp = enc.finish().expect("finish");
        let mut crc = Crc::new();
        crc.update(payload);
        let enc_name: Vec<u8> = name.bytes().map(|b| b.rotate_left(4)).collect();
        let rel = u32::try_from(out.len().saturating_sub(8)).expect("rel");
        let type_id = 0x20u32.saturating_add(u32::try_from(idx).expect("idx"));

        let mut fields = [0u8; 26];
        fields[0..6].copy_from_slice(&MARKER_PREFIX);
        fields[6..10].copy_from_slice(&type_id.to_le_bytes());
        fields[10..14].copy_from_slice(&crc.sum().to_le_bytes());
        fields[14..18].copy_from_slice(&u32::try_from(comp.len()).expect("c").to_le_bytes());
        fields[18..22].copy_from_slice(&u32::try_from(payload.len()).expect("u").to_le_bytes());
        fields[22..24].copy_from_slice(&u16::try_from(enc_name.len()).expect("n").to_le_bytes());

        out.extend_from_slice(&[1, 2, 3, 4]);
        out.extend_from_slice(&fields);
        out.extend_from_slice(&enc_name);
        out.extend_from_slice(&comp);

        central.extend_from_slice(&[5, 6, 7, 8, 0, 0]);
        central.extend_from_slice(&fields);
        central.extend_from_slice(&[0u8; 10]);
        central.extend_from_slice(&rel.to_le_bytes());
        central.extend_from_slice(&enc_name);
    }
    let cd_off = u32::try_from(out.len().saturating_sub(8)).expect("cd_off");
    let cd_sz = u32::try_from(central.len()).expect("cd_sz");
    let count = u16::try_from(streams.len()).expect("count");
    out.extend_from_slice(&central);
    out.extend_from_slice(&[9, 10, 11, 12, 0, 0, 0, 0]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_sz.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn openswx_bin() -> &'static str {
    env!("CARGO_BIN_EXE_openswx")
}

fn create_test_assembly(assy_path: &Path) {
    let part = r"C:\Parts\Pin.SLDPRT";
    let mut header2 = vec![0xFF, 0xFE, 0xFF, u8::try_from(part.len()).expect("len")];
    header2.extend(part.encode_utf16().flat_map(u16::to_le_bytes));
    let bytes = build_synthetic_swx(&[
        ("_MO_VERSION_15000/Header", b"v15"),
        ("Header2", &header2),
        (
            "swXmlContents/COMPINSTANCETREE",
            br#"<swSolidWorks>
              <swHeader>
                <swFile id="0" swPath="C:\Assy\Top.SLDASM"/>
                <swFile id="1" swPath="C:\Parts\Pin.SLDPRT"/>
              </swHeader>
              <swModelList>
                <swModel id="m0" swFileRef="0" swConfigurationId="0" swConfigurationName="Default">
                  <swReference swName="Pin-1" swModelRef="m1" swSuppressed="NO" swHidden="NO" swExcludeFromBOM="NO"/>
                </swModel>
                <swModel id="m1" swFileRef="1" swConfigurationId="0" swConfigurationName="Default"/>
              </swModelList>
            </swSolidWorks>"#,
        ),
    ]);
    std::fs::write(assy_path, bytes).expect("write fixture");
}

#[test]
fn cli_dump_props_and_refs_end_to_end() {
    let tmp = TempDirGuard::new("e2e");
    let assy_path = tmp.path().join("Top.SLDASM");
    let out_path = tmp.path().join("Top_Edited.SLDASM");
    create_test_assembly(&assy_path);

    let status = Command::new(openswx_bin())
        .args(["props", "set"])
        .arg(&assy_path)
        .args(["PartNumber", "PN-999", "-o"])
        .arg(&out_path)
        .status()
        .expect("run props set");
    assert!(status.success());

    let status = Command::new(openswx_bin())
        .args(["props", "set"])
        .arg(&out_path)
        .args(["Weight", "7.25", "--config", "0", "--type", "float"])
        .status()
        .expect("run cfg props set");
    assert!(status.success());

    let output = Command::new(openswx_bin())
        .args(["refs", "replace"])
        .arg(&out_path)
        .args([r"C:\Parts\Pin.SLDPRT", r"D:\Vault\Pin_V2.SLDPRT", "--json"])
        .output()
        .expect("run refs replace");
    assert!(output.status.success());
    let rep_json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse replace json");
    assert_eq!(rep_json["compinstancetree_hits"], 1);

    let dump = Command::new(openswx_bin())
        .args(["dump"])
        .arg(&out_path)
        .output()
        .expect("run dump");
    assert!(dump.status.success());
    let json: serde_json::Value = serde_json::from_slice(&dump.stdout).expect("parse dump json");
    assert_eq!(json["version"], 15000);
    assert_eq!(json["global_properties"]["PartNumber"], "PN-999");
    assert_eq!(json["configurations"][0]["properties"]["Weight"], "7.25");
    assert_eq!(
        json["configurations"][0]["components"][0]["path"],
        r"D:\Vault\Pin_V2.SLDPRT"
    );

    let cfgs = Command::new(openswx_bin())
        .args(["configs", "list"])
        .arg(&out_path)
        .args(["--json"])
        .output()
        .expect("run configs list");
    assert!(cfgs.status.success());
    let cfgs_json: serde_json::Value =
        serde_json::from_slice(&cfgs.stdout).expect("parse configs json");
    assert_eq!(cfgs_json[0]["index"], 0);
    assert_eq!(cfgs_json[0]["name"], "Default");
    assert_eq!(cfgs_json[0]["component_count"], 1);
}

#[test]
fn cli_refs_replace_fails_for_unknown_reference() {
    let tmp = TempDirGuard::new("unknown_ref");
    let assy_path = tmp.path().join("Top.SLDASM");
    create_test_assembly(&assy_path);
    let unknown_path = tmp.path().join("Unknown.SLDASM");
    let status = Command::new(openswx_bin())
        .args(["refs", "replace"])
        .arg(&assy_path)
        .args([r"C:\Parts\Nut.SLDPRT", r"D:\Vault\Nut.SLDPRT", "-o"])
        .arg(&unknown_path)
        .status()
        .expect("run refs replace");
    assert!(!status.success());
    assert!(!unknown_path.exists());
}

#[test]
fn cli_props_list_and_remove_errors_when_absent() {
    let tmp = TempDirGuard::new("rm");
    let part_path = tmp.path().join("Part.SLDPRT");
    std::fs::write(
        &part_path,
        build_synthetic_swx(&[("_MO_VERSION_15000/Header", b"v15")]),
    )
    .expect("write");

    let status = Command::new(openswx_bin())
        .args(["props", "set"])
        .arg(&part_path)
        .args(["PartNumber", "PN-123"])
        .status()
        .expect("set");
    assert!(status.success());

    let list = Command::new(openswx_bin())
        .args(["props", "list"])
        .arg(&part_path)
        .args(["--json"])
        .output()
        .expect("list");
    assert!(list.status.success());
    let props_json: serde_json::Value =
        serde_json::from_slice(&list.stdout).expect("parse props json");
    assert_eq!(props_json["PartNumber"], "PN-123");

    let rm = Command::new(openswx_bin())
        .args(["props", "remove"])
        .arg(&part_path)
        .arg("PartNumber")
        .status()
        .expect("remove");
    assert!(rm.success());

    let rm_again = Command::new(openswx_bin())
        .args(["props", "remove"])
        .arg(&part_path)
        .arg("PartNumber")
        .status()
        .expect("remove missing");
    assert!(!rm_again.success());
}
