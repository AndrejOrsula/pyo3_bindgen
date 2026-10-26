#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use pyo3_bindgen::selection::{ReferencedTypes, SelectionOptions};
use pyo3_bindgen::{Codegen, GenerationOptions, SchemaIr};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Duration;

const INPUT: &str = r#"{"modules":[{"name":"selected","is_package":false,"classes":[{"name":"selected.Item"}],"functions":[
{"name":"selected.keep","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"selected.Item"}],"return_type":"selected.Item"},
{"name":"selected.omit","kind":"Function","return_type":"int"}]}]}"#;

fn fixture() -> TempDir {
    let directory = TempDir::create("selection");
    fs::write(directory.join("schema.json"), INPUT).unwrap();
    directory
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG");
    command
}

#[test]
fn selected_ir_process_matches_the_facade_for_both_policies_and_builders() {
    let directory = fixture();
    for builders in [false, true] {
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            let mut command = command(&directory);
            command
                .env("PYTHONHOME", directory.join("absent-python-home"))
                .args([
                    "--ir",
                    "schema.json",
                    "--root",
                    "selected.keep",
                    "--referenced-types",
                    if policy == ReferencedTypes::Include {
                        "include"
                    } else {
                        "dynamic"
                    },
                    "--report",
                    "report.json",
                ]);
            if builders {
                command.arg("--call-builders");
            }
            let process = command.assert().code(if cfg!(unix) { 0 } else { 3 });
            let schema: SchemaIr = serde_json::from_str(INPUT).unwrap();
            let context = pyo3_bindgen::ExternalIrSourceContext::bounded(
                format!("sha256:{:x}", Sha256::digest(INPUT.as_bytes())),
                INPUT.len(),
                64 * 1024 * 1024,
                "cli:bounded_file_snapshot",
            )
            .unwrap();
            let expected = Codegen::default()
                .with_generation_options(GenerationOptions::new().with_call_builders(builders))
                .with_selection(
                    SelectionOptions::new(["selected.keep"]).with_referenced_types(policy),
                )
                .unwrap()
                .modules_from_ir_with_source_context(schema, context)
                .unwrap()
                .generate_artifact_with_selection()
                .unwrap();
            assert_eq!(
                process.get_output().stdout,
                expected.generated().artifact.bytes(),
                "CLI output differed for builders={builders}, referenced types={policy:?}"
            );
            let report: Value =
                serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap();
            assert_eq!(
                report["operation_id"],
                expected.manifest().operation_id().unwrap()
            );
            assert!(!String::from_utf8_lossy(&process.get_output().stdout).contains("pub fn omit"));
        }
    }
}

#[test]
fn live_roots_activate_ownership_before_flat_acquisition_and_preserve_analysis() {
    let directory = fixture();
    fs::write(directory.join("selected_live.py"), "class Item: pass\ndef keep(value: 'Item') -> 'Item': return value\ndef omit() -> int: return 99\n").unwrap();
    let output = command(&directory)
        .env("PYTHONPATH", directory.path())
        .args([
            "-m",
            "selected_live",
            "--no-traverse-submodules",
            "--no-deduplicate-inherited-members",
            "--root",
            "selected_live.keep",
            "--referenced-types",
            "dynamic",
            "--call-builders",
            "--analysis",
            "analysis.json",
            "--precision-budget",
            "2",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = String::from_utf8_lossy(&output.get_output().stdout);
    assert!(
        rust.contains("pub fn keep") && rust.contains("keep_builder"),
        "generated Rust omitted the selected function or its builder:\n{rust}"
    );
    assert!(
        !rust.contains("pub fn omit") && !rust.contains("struct Item"),
        "generated Rust included unselected members:\n{rust}"
    );
    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("analysis.json")).unwrap()).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    jsonschema::validator_for(&schema)
        .unwrap()
        .validate(&analysis)
        .unwrap();
    assert_eq!(
        analysis["rust"]["sha256"],
        format!(
            "{:x}",
            Sha256::digest(output.get_output().stdout.as_slice())
        )
    );
    assert!(
        analysis["positions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|position| position["identity"]["symbol"] == "selected_live.keep")
    );
}

#[test]
fn root_parser_and_generation_failures_preserve_existing_output() {
    let directory = fixture();
    for extra in [
        vec!["--referenced-types", "dynamic"],
        vec!["--root"],
        vec!["--root", "selected.keep", "--referenced-types", "guess"],
    ] {
        command(&directory)
            .args(["--ir", "schema.json"])
            .args(extra)
            .assert()
            .code(2);
    }
    for root in ["", "selected.*", "selected.missing", "selected::keep"] {
        for analysis in [false, true] {
            fs::write(directory.join("bindings.rs"), "sentinel").unwrap();
            let mut process = command(&directory);
            process.args(["--ir", "schema.json", "--root", root, "-o", "bindings.rs"]);
            if analysis {
                process.args(["--analysis", "analysis.json"]);
            }
            process.assert().code(1);
            assert_eq!(
                fs::read_to_string(directory.join("bindings.rs")).unwrap(),
                "sentinel",
                "invalid root {root:?} with analysis={analysis} replaced existing output"
            );
            assert!(!directory.join("analysis.json").exists());
        }
    }
}

#[test]
fn roots_remain_exact_and_byte_check_retains_its_existing_meaning() {
    let directory = fixture();
    let selected = command(&directory)
        .args(["--ir", "schema.json", "--root", "selected.keep"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let duplicated = command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--root",
            "selected.keep",
            "--root",
            "selected.keep",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(selected, duplicated);
    fs::write(directory.join("bindings.rs"), &selected).unwrap();
    command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--root",
            "selected.keep",
            "-o",
            "bindings.rs",
            "--check",
        ])
        .assert()
        .success();
    command(&directory)
        .args(["--ir", "schema.json", "-o", "bindings.rs", "--check"])
        .assert()
        .code(1);
    command(&directory)
        .args([
            "--ir",
            "schema.json",
            "--root",
            "selected.keep",
            "--referenced-types",
            "dynamic",
            "-o",
            "bindings.rs",
            "--check",
        ])
        .assert()
        .code(1);
    assert_eq!(fs::read(directory.join("bindings.rs")).unwrap(), selected);
}
