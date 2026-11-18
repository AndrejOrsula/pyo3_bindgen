#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use jsonschema::draft202012;
use owned_temp::TempDir;
use serde_json::Value;
use std::fs;
use std::time::Duration;

const IR: &str = r#"{"modules":[{"name":"literal_cli","is_package":false,"functions":[
  {"name":"literal_cli.strings","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Literal['red', 'blue']"}],"return_type":"str"},
  {"name":"literal_cli.integers","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Literal[1, 2]"}],"return_type":"int"},
  {"name":"literal_cli.booleans","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Literal[True, False]"}],"return_type":"bool"},
  {"name":"literal_cli.optional","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Optional[typing.Literal['on', 'off']]"}],"return_type":"str"},
  {"name":"literal_cli.overlap","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Literal['red'] | str"}],"return_type":"str"},
  {"name":"literal_cli.unsupported","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"typing.Literal[1.5]"}],"return_type":"float"},
  {"name":"literal_cli.scalar","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"int"}],"return_type":"int"}
]}]}"#;

const LIVE: &str = "from typing import Literal, Optional, Union

def strings(value: Literal['red', 'blue']) -> str: return value
def integers(value: Literal[1, 2]) -> int: return value
def booleans(value: Literal[True, False]) -> bool: return value
def optional(value: Optional[Literal['on', 'off']]) -> str: return value or ''
def overlap(value: Union[Literal['red'], str]) -> str: return value
def unsupported(value: Literal[1.5]) -> float: return value
def scalar(value: int) -> int: return value
";

const LIVE_FUTURE: &str = "from __future__ import annotations
from typing import Literal, Optional, Union

def strings(value: Literal['red', 'blue']) -> str: return value
def integers(value: Literal[1, 2]) -> int: return value
def booleans(value: Literal[True, False]) -> bool: return value
def optional(value: Optional[Literal['on', 'off']]) -> str: return value or ''
def overlap(value: Union[Literal['red'], str]) -> str: return value
def unsupported(value: Literal[1.5]) -> float: return value
def scalar(value: int) -> int: return value
";

fn fixture() -> TempDir {
    let directory = TempDir::create("literal-unions-cli");
    fs::write(directory.join("schema.json"), IR).unwrap();
    directory
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env("PYTHONHOME", directory.join("unavailable-python"));
    command
}

fn run_ir(directory: &TempDir, extra: &[&str]) -> Vec<u8> {
    command(directory)
        .args(["--ir", "schema.json"])
        .args(extra)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone()
}

fn analysis(directory: &TempDir, extra: &[&str], path: &str) -> Value {
    command(directory)
        .args(["--ir", "schema.json"])
        .args(extra)
        .args(["--analysis", path])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    serde_json::from_slice(&fs::read(directory.join(path)).unwrap()).unwrap()
}

#[test]
fn disabled_output_identity_and_analysis_remain_unchanged() {
    let directory = fixture();
    let first = run_ir(&directory, &[]);
    let second = run_ir(&directory, &[]);
    assert_eq!(first, second);

    let baseline = analysis(&directory, &[], "baseline.json");
    assert!(baseline["options"].get("type_families").is_none());
    assert_eq!(baseline["rust"]["sha256"], sha256(&first));

    command(&directory)
        .args(["--ir", "schema.json", "--report", "report.json"])
        .assert()
        .success();
    let first_report: Value =
        serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap();
    command(&directory)
        .args(["--ir", "schema.json", "--report", "report.json"])
        .assert()
        .success();
    let second_report: Value =
        serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap();
    assert_eq!(first_report["operation_id"], second_report["operation_id"]);

    command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--literal-unions",
            "--report",
            "enabled-report.json",
        ])
        .assert()
        .success();
    let enabled_report: Value =
        serde_json::from_slice(&fs::read(directory.join("enabled-report.json")).unwrap()).unwrap();
    assert_ne!(first_report["operation_id"], enabled_report["operation_id"]);
}

#[test]
fn ir_flag_maps_finite_values_and_reports_family_and_fallbacks() {
    let directory = fixture();
    let baseline = run_ir(&directory, &[]);
    let enabled = run_ir(&directory, &["--literal-unions"]);
    let enabled = String::from_utf8(enabled).unwrap();
    assert_ne!(enabled.as_bytes(), baseline.as_slice());
    assert!(enabled.contains("Literal0"));
    assert!(enabled.contains("pub fn scalar"));
    assert!(enabled.contains("value: ::core::primitive::i64"));

    let analysis = analysis(&directory, &["--literal-unions"], "analysis.json");
    assert_eq!(analysis["options"]["type_families"]["literal_unions"], 1);
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    draft202012::new(&schema)
        .unwrap()
        .validate(&analysis)
        .unwrap();

    let explanation = analysis.to_string();
    assert!(
        explanation.contains("literal_union_ambiguous"),
        "{explanation}"
    );
    assert!(
        explanation.contains("literal_union_unsupported"),
        "{explanation}"
    );
    assert!(explanation.contains("mapped"), "{explanation}");
    for name in ["strings", "integers", "booleans", "optional"] {
        assert!(enabled.contains(&format!("pub fn {name}")));
    }
    for name in ["overlap", "unsupported"] {
        let function = enabled.split(&format!("pub fn {name}")).nth(1).unwrap();
        let function = function.split('}').next().unwrap();
        assert!(
            function.contains("PyAny"),
            "{name} must keep dynamic fallback: {function}"
        );
    }
}

#[test]
fn trusted_live_evaluated_and_future_annotations_receive_the_flag_before_registration() {
    let directory = fixture();
    for (module, source) in [("literal_live", LIVE), ("literal_future", LIVE_FUTURE)] {
        fs::write(directory.join(format!("{module}.py")), source).unwrap();
        let run = |enabled: bool| {
            let mut command = command(&directory);
            command
                .env_remove("PYTHONHOME")
                .env("PYTHONPATH", directory.path())
                .args(["--module-name", module, "--no-traverse-submodules"]);
            if enabled {
                command.arg("--literal-unions");
            }
            command.assert().success().get_output().stdout.clone()
        };
        let baseline = run(false);
        let enabled = String::from_utf8(run(true)).unwrap();
        assert_ne!(enabled.as_bytes(), baseline.as_slice(), "{module}");
        assert!(enabled.contains("Literal0"), "{module}");
        assert!(
            enabled.contains("value: ::core::primitive::i64"),
            "{module}"
        );
        assert!(enabled.contains("pub fn scalar"), "{module}");
        assert!(enabled.contains("pub fn optional"), "{module}");
    }
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
