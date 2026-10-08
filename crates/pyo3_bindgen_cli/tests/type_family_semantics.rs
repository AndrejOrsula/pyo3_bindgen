use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::{fs, time::Duration};

#[path = "support/owned_temp.rs"]
mod owned_temp;
use owned_temp::TempDir;

const BASE: &str =
    include_str!("../../pyo3_bindgen_engine/tests/fixtures/semantic_comparison_old.json");

#[test]
fn cli_compares_type_family_manifests_without_python() {
    let directory = TempDir::create("type-family-semantic-compare");
    let mut old: Value = serde_json::from_str(BASE).expect("comparison fixture JSON");
    old["requested"]["type_families"] = serde_json::json!({"explicit_none": 1});
    old["producer"] = serde_json::json!({
        "status": "not_supplied",
        "source_complete": null,
        "representation_complete": null,
        "schema_sha256": null
    });
    let mut new = old.clone();
    new["generator_version"] = "0.6.1".into();
    fs::write(
        directory.join("old.json"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    fs::write(
        directory.join("new.json"),
        serde_json::to_vec(&new).unwrap(),
    )
    .unwrap();

    let output = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .timeout(Duration::from_secs(30))
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .env_remove("RUST_LOG")
        .args([
            "compare",
            "old.json",
            "new.json",
            "--format",
            "json",
            "--fail-on",
            "none",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(output.stderr.len(), 0);
    let result: Value = serde_json::from_slice(&output.stdout).expect("comparison JSON");
    assert!(
        jsonschema::validator_for(
            &serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                .unwrap()
        )
        .unwrap()
        .is_valid(&result)
    );
    assert_eq!(
        fs::read(directory.join("old.json")).unwrap(),
        serde_json::to_vec(&old).unwrap()
    );
    assert_eq!(
        fs::read(directory.join("new.json")).unwrap(),
        serde_json::to_vec(&new).unwrap()
    );
}
