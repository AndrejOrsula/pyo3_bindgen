#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

#[cfg(feature = "stubs")]
use assert_cmd::assert::Assert;
#[cfg(feature = "stubs")]
use assert_cmd::cargo::cargo_bin_cmd;
#[cfg(feature = "stubs")]
use jsonschema::draft202012;
#[cfg(feature = "stubs")]
use owned_temp::TempDir;
#[cfg(feature = "stubs")]
use serde_json::Value;
#[cfg(feature = "stubs")]
use std::fs;
#[cfg(feature = "stubs")]
use std::time::Duration;

#[cfg(feature = "stubs")]
const EXTENSION: &str = "pyo3_bindgen.stub";

#[cfg(feature = "stubs")]
fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    command
}

#[cfg(feature = "stubs")]
fn envelope(directory: &TempDir) -> Value {
    fs::write(
        directory.join("sample.pyi"),
        "from typing import overload
@overload
def convert(value: int, scale: int = ...) -> int: ...
@overload
def convert(value: str, scale: int = ...) -> str: ...
class Box:
    @overload
    def parse(self, value: int) -> int: ...
    @overload
    def parse(self, value: str) -> str: ...
",
    )
    .unwrap();
    let output = command(directory)
        .args(["stub", "--source-root"])
        .arg(directory.path())
        .args([
            "--module-name",
            "sample",
            "--python-version",
            "3.14",
            "--platform",
            "linux",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let document: Value = serde_json::from_slice(&output).unwrap();
    fs::write(directory.join("schema.json"), output).unwrap();
    document
}

#[cfg(feature = "stubs")]
fn replay(directory: &TempDir, extra: &[&str]) -> Assert {
    command(directory)
        .args(["--ir", "schema.json"])
        .args(extra)
        .assert()
}

#[cfg(feature = "stubs")]
fn report(directory: &TempDir, name: &str) -> Value {
    serde_json::from_slice(&fs::read(directory.join(name)).unwrap()).unwrap()
}

#[cfg(feature = "stubs")]
fn has_diagnostic(document: &Value, code: &str) -> bool {
    document["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == code)
}

#[cfg(feature = "stubs")]
fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(bytes))
}

#[cfg(feature = "stubs")]
#[test]
fn default_warns_and_opt_in_emits_correlated_signatures_and_analysis() {
    let directory = TempDir::create("overloads_cli");
    let document = envelope(&directory);
    let overloads = document["extensions"][EXTENSION]["overloads"]
        .as_array()
        .unwrap();
    assert_eq!(overloads.len(), 2);
    let class_overload = overloads
        .iter()
        .find(|group| group["path"] == "sample.Box.parse")
        .unwrap();
    assert_eq!(
        class_overload["kind"],
        serde_json::json!({"Method": {"method_type": "Instance"}})
    );
    let function_overload = overloads
        .iter()
        .find(|group| group["path"] == "sample.convert")
        .unwrap();
    assert_eq!(function_overload["kind"], "Function");

    let default_output = replay(
        &directory,
        &[
            "--analysis",
            "default-analysis.json",
            "--report",
            "default-report.json",
        ],
    )
    .success()
    .get_output()
    .stdout
    .clone();
    let default_output = String::from_utf8(default_output).unwrap();
    assert!(!default_output.contains("convert_overload_"));
    let default_report = report(&directory, "default-report.json");
    assert!(has_diagnostic(&default_report, "overload_unconsumed"));
    let default_analysis = report(&directory, "default-analysis.json");
    assert!(default_analysis.get("overloads").is_none());

    let enabled = replay(
        &directory,
        &[
            "--overloads",
            "--call-builders",
            "--analysis",
            "analysis.json",
            "--report",
            "enabled-report.json",
        ],
    )
    .success()
    .get_output()
    .stdout
    .clone();
    let enabled = String::from_utf8(enabled).unwrap();
    assert!(enabled.contains("convert_overload_1"), "{enabled}");
    assert!(enabled.contains("convert_overload_2"), "{enabled}");
    assert!(
        enabled.contains("scale"),
        "optional defaults use the correlated signature"
    );
    assert!(enabled.contains("call"), "call builders remain available");

    let analysis = report(&directory, "analysis.json");
    assert_eq!(analysis["options"]["type_families"]["overloads"], 1);
    let oracle: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    draft202012::new(&oracle)
        .unwrap()
        .validate(&analysis)
        .unwrap();
    let signatures = analysis["overloads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["symbol"] == "sample.convert")
        .unwrap()["signatures"]
        .as_array()
        .unwrap();
    assert_eq!(signatures[0]["ordinal"], 1);
    assert_eq!(signatures[1]["ordinal"], 2);
    assert!(
        signatures[0]["parameters"][1]["has_default"]
            .as_bool()
            .unwrap()
    );
    assert_ne!(
        signatures[0]["return_annotation"],
        signatures[1]["return_annotation"]
    );

    let selected = replay(&directory, &["--overloads", "--root", "sample.convert"])
        .success()
        .get_output()
        .stdout
        .clone();
    let selected = String::from_utf8(selected).unwrap();
    assert!(selected.contains("convert_overload_1"));
    assert!(selected.contains("convert_overload_2"));

    let precise = replay(&directory, &["--overloads", "--precision-budget", "1000"])
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(String::from_utf8_lossy(&precise).contains("convert_overload_1"));

    let enabled_report = report(&directory, "enabled-report.json");
    let transport_hash = sha256(&fs::read(directory.join("schema.json")).unwrap());
    assert_eq!(default_report["modules"][0]["source_hash"], transport_hash);
    assert_eq!(enabled_report["modules"][0]["source_hash"], transport_hash);
    assert_ne!(
        default_report["operation_id"],
        enabled_report["operation_id"]
    );
}

#[cfg(feature = "stubs")]
#[test]
fn malformed_metadata_fails_only_when_overloads_are_requested() {
    let directory = TempDir::create("overloads_malformed");
    let mut document = envelope(&directory);
    document["extensions"][EXTENSION]["overloads"][0]["signatures"][0]
        .as_object_mut()
        .unwrap()
        .remove("return_type");
    fs::write(
        directory.join("schema.json"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();

    replay(&directory, &["--overloads", "--report", "enabled.json"]).failure();
    let output = replay(&directory, &["--report", "disabled.json"])
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(!String::from_utf8_lossy(&output).contains("convert_overload_"));
    let disabled_report = report(&directory, "disabled.json");
    assert!(
        disabled_report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["severity"] == "warning" })
    );
}

#[cfg(feature = "stubs")]
#[test]
fn bare_schema_ignores_root_extensions_even_when_overloads_are_requested() {
    let directory = TempDir::create("overloads_bare_root_extension");
    let document = envelope(&directory);
    let schema = document["schema"].clone();
    let extensions = document["extensions"].clone();

    for (index, extension) in [Value::from(7), extensions].into_iter().enumerate() {
        let mut bare = schema.clone();
        bare["extensions"] = extension;
        fs::write(
            directory.join("schema.json"),
            serde_json::to_vec(&bare).unwrap(),
        )
        .unwrap();

        let output = replay(
            &directory,
            &["--overloads", "--report", &format!("bare-{index}.json")],
        )
        .success()
        .get_output()
        .stdout
        .clone();
        assert!(!String::from_utf8_lossy(&output).contains("convert_overload_"));
        let report = report(&directory, &format!("bare-{index}.json"));
        assert!(!has_diagnostic(&report, "overload_unconsumed"));
    }
}
