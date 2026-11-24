#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Duration;

const INPUT: &str = r#"{"modules":[{"name":"selected","is_package":false,"functions":[{"name":"selected.keep","kind":"Function","params":[{"name":"value","annotation":"int","kind":"PositionalOrKeyword"}],"return_type":"int"},{"name":"selected.omit","kind":"Function","return_type":"int"}]}]}"#;

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env("PYTHONHOME", directory.join("unavailable-python"));
    command
}

#[test]
#[cfg(unix)]
fn selected_rust_manifest_and_analysis_share_one_artifact_and_check_together() {
    let directory = TempDir::create("semantic-delivery");
    fs::write(directory.join("schema.json"), INPUT)
        .expect("semantic delivery schema should be writable");
    let args = [
        "--ir",
        "schema.json",
        "--root",
        "selected.keep",
        "--output",
        "bindings.rs",
        "--semantic-manifest",
        "semantic.json",
        "--analysis",
        "analysis.json",
        "--report",
        "report.json",
    ];
    command(&directory)
        .args(args)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = fs::read(directory.join("bindings.rs"))
        .expect("generated Rust artifact should be readable");
    let manifest: Value = serde_json::from_slice(
        &fs::read(directory.join("semantic.json")).expect("semantic manifest should be readable"),
    )
    .expect("semantic manifest should contain valid JSON");
    let analysis: Value = serde_json::from_slice(
        &fs::read(directory.join("analysis.json")).expect("analysis artifact should be readable"),
    )
    .expect("analysis artifact should contain valid JSON");
    let report: Value = serde_json::from_slice(
        &fs::read(directory.join("report.json")).expect("generation report should be readable"),
    )
    .expect("generation report should contain valid JSON");
    let digest = format!("{:x}", Sha256::digest(&rust));
    assert_eq!(manifest["rust"]["sha256"], digest);
    assert_eq!(analysis["rust"]["sha256"], digest);
    assert_eq!(manifest["operation_id"], report["operation_id"]);
    assert_eq!(analysis["operation_id"], report["operation_id"]);
    assert_eq!(manifest["producer"]["status"], "absent");
    assert_eq!(manifest["producer"]["source_complete"], Value::Null);
    assert!(!String::from_utf8_lossy(&rust).contains("pub fn omit"));
    command(&directory)
        .args(args)
        .arg("--check")
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    fs::write(directory.join("semantic.json"), b"manifest drift")
        .expect("drifted semantic manifest fixture should be writable");
    command(&directory)
        .args(args)
        .arg("--check")
        .assert()
        .code(1);
    let drift_report: Value = serde_json::from_slice(
        &fs::read(directory.join("report.json")).expect("semantic drift report should be readable"),
    )
    .expect("semantic drift report should contain valid JSON");
    let drift_codes = drift_report["diagnostics"]
        .as_array()
        .expect("semantic drift report should contain diagnostics")
        .iter()
        .filter_map(|diagnostic| diagnostic["code"].as_str())
        .filter(|code| code.ends_with("_drift"))
        .collect::<Vec<_>>();
    assert_eq!(drift_codes, ["semantic_manifest_drift"]);
    assert_eq!(
        fs::read(directory.join("bindings.rs"))
            .expect("generated Rust artifact should remain readable"),
        rust
    );
    assert_eq!(
        fs::read(directory.join("semantic.json")).expect("drifted manifest should remain readable"),
        b"manifest drift"
    );
}

#[test]
fn capture_assessments_are_separate_from_generation_completeness() {
    let original: Value = serde_json::from_str(include_str!("fixtures/historical_capture.json"))
        .expect("historical capture fixture should be valid JSON");
    for (status, expected_warning) in [
        ("recognized", "capture_representation_loss"),
        ("invalid", "capture_manifest_invalid"),
        ("schema_mismatch", "capture_schema_mismatch"),
    ] {
        let directory = TempDir::create("semantic-producer");
        let mut input = original.clone();
        let capture = &mut input["extensions"]["pyo3_bindgen.capture"];
        match status {
            "invalid" => capture["unexpected"] = true.into(),
            "schema_mismatch" => capture["schema"]["sha256"] = "0".repeat(64).into(),
            _ => {}
        }
        fs::write(
            directory.join("schema.json"),
            serde_json::to_vec(&input).expect("mutated capture fixture should serialize"),
        )
        .expect("mutated capture fixture should be writable");
        let output = command(&directory)
            .args([
                "--ir",
                "schema.json",
                "--root",
                "capture_runtime_functions",
                "--semantic-manifest",
                "semantic.json",
            ])
            .assert()
            .code(if cfg!(unix) { 0 } else { 3 })
            .get_output()
            .clone();
        let manifest: Value = serde_json::from_slice(
            &fs::read(directory.join("semantic.json"))
                .expect("generated semantic manifest should be readable"),
        )
        .expect("generated semantic manifest should contain valid JSON");
        assert_eq!(
            manifest["producer"]["status"], status,
            "capture assessment status did not match {status}"
        );
        assert_eq!(manifest["acquisition"]["complete"], true);
        assert_eq!(
            manifest["rust"]["sha256"],
            format!("{:x}", Sha256::digest(&output.stdout))
        );
        if status == "recognized" {
            assert_eq!(manifest["producer"]["source_complete"], true);
            assert_eq!(manifest["producer"]["representation_complete"], false);
            assert_eq!(
                manifest["producer"]["schema_sha256"],
                original["extensions"]["pyo3_bindgen.capture"]["schema"]["sha256"]
            );
        } else {
            for field in [
                "source_complete",
                "representation_complete",
                "schema_sha256",
            ] {
                assert!(
                    manifest["producer"][field].is_null(),
                    "producer field {field} should be absent for {status} capture"
                );
            }
        }
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected_warning),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn rejection_preserves_all_artifacts_and_missing_roots_are_usage_errors() {
    let directory = TempDir::create("semantic-rejection");
    fs::write(
        directory.join("schema.json"),
        INPUT.replace("\"annotation\":\"int\"", "\"annotation\":\"Unknown\""),
    )
    .expect("unknown-schema fixture should be writable");
    let base = [
        "--ir",
        "schema.json",
        "--root",
        "selected.keep",
        "--output",
        "bindings.rs",
        "--semantic-manifest",
        "semantic.json",
        "--analysis",
        "analysis.json",
    ];
    for extra in [["--max-analysis-bytes", "0"], ["--precision-budget", "0"]] {
        for file in ["bindings.rs", "semantic.json", "analysis.json"] {
            fs::write(directory.join(file), file).expect("sentinel artifact should be writable");
        }
        command(&directory).args(base).args(extra).assert().code(1);
        for file in ["bindings.rs", "semantic.json", "analysis.json"] {
            assert_eq!(
                fs::read(directory.join(file)).expect("sentinel artifact should remain readable"),
                file.as_bytes()
            );
        }
    }
    command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--semantic-manifest",
            "semantic.json",
        ])
        .assert()
        .code(2);
    command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--root",
            "selected.keep",
            "--semantic-manifest",
            "schema.json",
        ])
        .assert()
        .code(1);
}

#[test]
fn live_selection_records_unknown_producer_without_reacquisition() {
    let directory = TempDir::create("semantic-live");
    fs::write(
        directory.join("semantic_live.py"),
        "def keep(value: int = 1) -> int:\n    return value\n",
    )
    .expect("live semantic Python fixture should be writable");
    let output = command(&directory)
        .env_remove("PYTHONHOME")
        .env("PYTHONPATH", &directory)
        .args([
            "-m",
            "semantic_live",
            "--root",
            "semantic_live.keep",
            "--semantic-manifest",
            "semantic.json",
            "--call-builders",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 })
        .get_output()
        .clone();
    let manifest: Value = serde_json::from_slice(
        &fs::read(directory.join("semantic.json"))
            .expect("live semantic manifest should be readable"),
    )
    .expect("live semantic manifest should contain valid JSON");
    assert_eq!(manifest["producer"]["status"], "not_supplied");
    assert_eq!(
        manifest["rust"]["sha256"],
        format!("{:x}", Sha256::digest(&output.stdout))
    );
    assert_ne!(
        (manifest["builders"]
            .as_array()
            .expect("generated manifest should contain a builder array"))
        .len(),
        0
    );
}
