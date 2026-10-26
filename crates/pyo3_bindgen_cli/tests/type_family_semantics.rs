use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use std::fs;
use std::time::Duration;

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
        serde_json::to_vec(&old).expect("old manifest fixture must serialize"),
    )
    .expect("old manifest fixture must be writable");
    fs::write(
        directory.join("new.json"),
        serde_json::to_vec(&new).expect("new manifest fixture must serialize"),
    )
    .expect("new manifest fixture must be writable");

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
    assert!(
        output.stderr.is_empty(),
        "successful JSON comparison should not write diagnostics: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)
        .expect("successful comparison output must be valid JSON");
    assert!(
        jsonschema::validator_for(
            &serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                .expect("comparison schema fixture must be valid JSON")
        )
        .expect("comparison schema fixture must compile")
        .is_valid(&result)
    );
    assert_eq!(
        fs::read(directory.join("old.json")).expect("old manifest fixture must remain readable"),
        serde_json::to_vec(&old).expect("old manifest fixture must serialize for comparison")
    );
    assert_eq!(
        fs::read(directory.join("new.json")).expect("new manifest fixture must remain readable"),
        serde_json::to_vec(&new).expect("new manifest fixture must serialize for comparison")
    );
}
