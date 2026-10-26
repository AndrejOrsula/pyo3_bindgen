#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::Value;
use std::fs;
use std::time::Duration;

const SCHEMA: &str = r#"{"modules":[{"name":"explicit_none_cli","is_package":false,"functions":[
  {"name":"explicit_none_cli.explicit","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"None","has_default":true}],"return_type":"None"},
  {"name":"explicit_none_cli.missing","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":""}],"return_type":""}
]}]}"#;

fn fixture() -> TempDir {
    let directory = TempDir::create("explicit-none-cli");
    fs::write(directory.join("schema.json"), SCHEMA).unwrap();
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

fn missing_suffix(output: &str) -> &str {
    output.split("pub fn missing").nth(1).unwrap()
}

#[test]
fn default_bytes_stay_unchanged_and_flag_maps_explicit_none_only() {
    let directory = fixture();
    let baseline = command(&directory)
        .args(["--ir", "schema.json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let default_analysis = command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--analysis",
            "baseline-analysis.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_eq!(default_analysis.get_output().stdout, baseline);
    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("baseline-analysis.json")).unwrap())
            .unwrap();
    assert!(analysis["options"].get("type_families").is_none());

    let explicit = command(&directory)
        .args(["--ir", "schema.json", "--explicit-none"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    assert!(
        explicit != baseline,
        "explicit None must change generated Rust"
    );
    let baseline = String::from_utf8(baseline).unwrap();
    let explicit = String::from_utf8(explicit).unwrap();
    assert!(baseline.contains("pub fn explicit"));
    assert!(baseline.contains("PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>>"));
    assert!(explicit.contains("PyResult<()>"));
    assert!(baseline.contains("p_value: impl ::pyo3::IntoPyObject<'py>"));
    assert!(explicit.contains("p_value: ()"));
    assert_eq!(missing_suffix(&baseline), missing_suffix(&explicit));
}

#[test]
fn explicit_none_emits_analysis_and_keeps_stdout_rust_only() {
    let directory = fixture();
    let result = command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--explicit-none",
            "--root",
            "explicit_none_cli.explicit",
            "--call-builders",
            "--precision-budget",
            "0",
            "--output",
            "bindings.rs",
            "--analysis",
            "analysis.json",
            "--semantic-manifest",
            "semantic.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_eq!(result.get_output().stdout, Vec::<u8>::new());
    let rust = fs::read(directory.join("bindings.rs")).unwrap();
    let rust = String::from_utf8(rust).unwrap();
    assert!(rust.contains("PyResult<()>"));
    assert!(rust.contains("explicit_builder"));
    assert!(rust.contains("p_value: ()"));
    assert!(!rust.contains("pub fn missing"));

    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("analysis.json")).unwrap()).unwrap();
    assert_eq!(analysis["options"]["type_families"]["explicit_none"], 1);
}

#[test]
fn explicit_none_is_applied_before_live_registration() {
    let directory = fixture();
    for (module, source) in [
        (
            "evaluated_none_live",
            "def explicit() -> None:\n    return None\n",
        ),
        (
            "text_none_live",
            "from __future__ import annotations\ndef explicit() -> None:\n    return None\n",
        ),
    ] {
        fs::write(directory.join(format!("{module}.py")), source).unwrap();
        let run = |explicit_none: bool| {
            let mut command = command(&directory);
            command
                .env_remove("PYTHONHOME")
                .env("PYTHONPATH", directory.path());
            command.args(["--module-name", module, "--no-traverse-submodules"]);
            if explicit_none {
                command.arg("--explicit-none");
            }
            command.assert().success().get_output().stdout.clone()
        };
        let baseline = run(false);
        let explicit = run(true);
        assert!(
            explicit != baseline,
            "live explicit None must change output for {module}"
        );
        let baseline = String::from_utf8(baseline).unwrap();
        let explicit = String::from_utf8(explicit).unwrap();
        assert!(baseline.contains("PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>>"));
        assert!(explicit.contains("PyResult<()>"));
    }
}
