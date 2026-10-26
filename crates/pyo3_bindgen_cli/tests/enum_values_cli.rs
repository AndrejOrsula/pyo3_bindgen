#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

const EXTENSION: &str = "pyo3_bindgen.enum_values";
const OWNER_SOURCE: &str = r#"import enum

if hasattr(enum, "KEEP"):
    class Bits(enum.IntFlag, boundary=enum.KEEP):
        READ = 1
        READ_ALIAS = 1
        WRITE = 2
        BOTH = 3
else:
    class Bits(enum.IntFlag):
        READ = 1
        READ_ALIAS = 1
        WRITE = 2
        BOTH = 3

class Open(enum.Enum):
    LOW = -2
    LOW_ALIAS = -2
    ZERO = 0

    @classmethod
    def _missing_(cls, value):
        if type(value) is int:
            item = object.__new__(cls)
            item._name_ = None
            item._value_ = value
            return item

class Label(str, enum.Enum):
    START = "start"
    START_ALIAS = "start"
"#;
const API_SOURCE: &str = "from __future__ import annotations
from enum_values_owner import Bits as PublicBits

def echo_set(values: set[PublicBits]) -> set[PublicBits]:
    return values
";

#[derive(Deserialize)]
struct CaptureEnvelope {
    extensions: Extensions,
}

#[derive(Deserialize)]
struct Extensions {
    #[serde(rename = "pyo3_bindgen.enum_values")]
    enum_values: Option<EnumValues>,
}

#[derive(Deserialize)]
struct EnumValues {
    enums: Vec<EnumValueRecord>,
}

#[derive(Deserialize)]
struct EnumValueRecord {
    path: String,
    family: String,
    storage: String,
    #[serde(default)]
    class_kind: Option<String>,
    #[serde(default)]
    boundary: Option<String>,
    members: Vec<EnumValueMember>,
}

#[derive(Deserialize)]
struct EnumValueMember {
    name: String,
    value: String,
    alias_of: Option<String>,
}

fn directory() -> TempDir {
    let directory = TempDir::create("enum-values-cli");
    fs::write(directory.join("enum_values_owner.py"), OWNER_SOURCE).unwrap();
    fs::write(directory.join("enum_values_api.py"), API_SOURCE).unwrap();
    directory
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env("PYTHONPATH", directory.path());
    command
}

fn capture(directory: &TempDir, options: &[&str]) -> Vec<u8> {
    command(directory)
        .args([
            "capture",
            "--module-name",
            "enum_values_owner",
            "enum_values_api",
        ])
        .arg("--allow-partial")
        .args(options)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone()
}

#[test]
fn enum_value_capture_flags_are_private_opt_ins_and_keep_default_bytes_stable() {
    let directory = directory();
    let help = command(&directory)
        .args(["capture", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8(help).unwrap();
    assert!(help.contains("--flag-enum-values"));
    assert!(help.contains("--open-enum-values"));
    assert!(help.contains("--enum-alias-identity"));

    let default = capture(&directory, &[]);
    assert_eq!(default, capture(&directory, &[]));
    fs::write(directory.join("default-capture.json"), &default).unwrap();
    let default: CaptureEnvelope = serde_json::from_slice(&default).unwrap();
    assert!(default.extensions.enum_values.is_none());

    let first = command(&directory)
        .args([
            "--ir",
            "default-capture.json",
            "--lenient-ir",
            "--report",
            "first-report.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 })
        .get_output()
        .stdout
        .clone();
    let second = command(&directory)
        .args([
            "--ir",
            "default-capture.json",
            "--lenient-ir",
            "--report",
            "second-report.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 })
        .get_output()
        .stdout
        .clone();
    assert_eq!(first, second);
    let first_report: Value =
        serde_json::from_slice(&fs::read(directory.join("first-report.json")).unwrap()).unwrap();
    let second_report: Value =
        serde_json::from_slice(&fs::read(directory.join("second-report.json")).unwrap()).unwrap();
    assert_eq!(first_report["operation_id"], second_report["operation_id"]);
    let analyzed = command(&directory)
        .args([
            "--ir",
            "default-capture.json",
            "--lenient-ir",
            "--analysis",
            "default-analysis.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 })
        .get_output()
        .stdout
        .clone();
    assert_eq!(first, analyzed);
    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("default-analysis.json")).unwrap())
            .unwrap();
    assert!(analysis["options"].get("type_families").is_none());

    let enabled = capture(
        &directory,
        &[
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
        ],
    );
    let enabled: CaptureEnvelope = serde_json::from_slice(&enabled).unwrap();
    let metadata = enabled
        .extensions
        .enum_values
        .expect("opt-in capture retains enum values");
    let bits = metadata
        .enums
        .iter()
        .find(|entry| entry.path == "enum_values_owner.Bits")
        .expect("flag values retained");
    assert_eq!(bits.family, "flag_bits");
    assert_eq!(bits.storage, "u64");
    assert_eq!(bits.class_kind.as_deref(), Some("IntFlag"));
    assert!(matches!(bits.boundary.as_deref(), Some("legacy" | "keep")));
    assert!(bits.members.iter().any(|member| {
        member.name == "READ_ALIAS"
            && member.value == "1"
            && member.alias_of.as_deref() == Some("READ")
    }));
    let open = metadata
        .enums
        .iter()
        .find(|entry| entry.path == "enum_values_owner.Open")
        .expect("open integer values retained");
    assert_eq!(open.family, "open_integer");
    assert_eq!(open.storage, "i64");
    assert!(open.members.iter().any(|member| {
        member.name == "LOW_ALIAS"
            && member.value == "-2"
            && member.alias_of.as_deref() == Some("LOW")
    }));
    assert_eq!(metadata.enums.len(), 2);
}

#[test]
fn enum_value_replay_opts_in_independently_and_publishes_mapping_and_alias_analysis() {
    let directory = directory();
    let captured = capture(
        &directory,
        &[
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
        ],
    );
    fs::write(directory.join("capture.json"), captured).unwrap();

    let result = command(&directory)
        .args([
            "--ir",
            "capture.json",
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
            "--analysis",
            "analysis.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = String::from_utf8(result.get_output().stdout.clone()).unwrap();
    assert!(rust.contains("pub struct Bits"), "{rust}");
    assert!(rust.contains("pub struct Open"), "{rust}");
    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("analysis.json")).unwrap()).unwrap();
    assert_eq!(analysis["options"]["type_families"]["flag_enum_values"], 1);
    assert_eq!(analysis["options"]["type_families"]["open_enum_values"], 1);
    assert_eq!(
        analysis["options"]["type_families"]["enum_alias_identity"],
        1
    );
    assert!(analysis["enum_mappings"].as_array().is_some_and(|items| {
        items.iter().any(|item| item["family"] == "flag_bits")
            && items.iter().any(|item| item["family"] == "open_integer")
    }));
    assert!(analysis["positions"].as_array().is_some_and(|positions| {
        positions.iter().any(|position| {
            position["mappings"].as_array().is_some_and(|mappings| {
                mappings.iter().any(|mapping| {
                    mapping["enum_references"]
                        .as_array()
                        .is_some_and(|references| {
                            references.iter().any(|reference| {
                                reference["bound_symbol"] == "enum_values_api.PublicBits"
                                    && reference["symbol"] == "enum_values_owner.Bits"
                            })
                        })
                })
            })
        })
    }));

    let selected = command(&directory)
        .args([
            "--ir",
            "capture.json",
            "--root",
            "enum_values_api.echo_set",
            "--referenced-types",
            "include",
            "--flag-enum-values",
            "--open-enum-values",
            "--enum-alias-identity",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let selected = String::from_utf8(selected.get_output().stdout.clone()).unwrap();
    assert!(selected.contains("pub fn echo_set"), "{selected}");
    assert!(selected.contains("pub struct Bits"), "{selected}");
    assert!(
        rust.contains("HashSet") && selected.contains("HashSet"),
        "both full and selected imported enum sets should lower to HashSet; full output:\n{rust}\nselected output:\n{selected}"
    );
}

#[test]
fn invalid_enum_metadata_fails_only_when_its_family_is_requested() {
    let directory = directory();
    let captured = capture(&directory, &["--flag-enum-values", "--open-enum-values"]);
    let mut envelope: Value = serde_json::from_slice(&captured).unwrap();
    envelope["extensions"][EXTENSION]["enums"][0]["members"][0]["alias_of"] =
        json!("missing_member");
    fs::write(
        directory.join("capture.json"),
        serde_json::to_vec(&envelope).unwrap(),
    )
    .unwrap();

    let requested = command(&directory)
        .args([
            "--ir",
            "capture.json",
            "--flag-enum-values",
            "--open-enum-values",
        ])
        .assert()
        .code(if cfg!(unix) { 1 } else { 3 });
    assert_eq!(requested.get_output().stdout, b"");
    let stderr = String::from_utf8_lossy(&requested.get_output().stderr);
    assert!(stderr.to_lowercase().contains("enum"), "{stderr}");

    let disabled = command(&directory)
        .args([
            "--ir",
            "capture.json",
            "--lenient-ir",
            "--report",
            "report.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_ne!(disabled.get_output().stdout.len(), 0);
    let report: Value =
        serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap();
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "enum_values_unconsumed")
    );
}
