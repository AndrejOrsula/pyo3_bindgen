#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use jsonschema::draft202012;
use owned_temp::TempDir;
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

type MetadataMutation = Box<dyn Fn(&mut Value)>;

const EXTENSION: &str = "pyo3_bindgen.async";

fn publication_exit() -> i32 {
    if cfg!(unix) { 0 } else { 3 }
}

fn directory() -> TempDir {
    let directory = TempDir::create("async-adapters-cli");
    fs::write(
        directory.join("sample.py"),
        "async def fetch(value: int) -> str:\n    return str(value)\n",
    )
    .unwrap();
    directory
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(45))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env("PYTHONPATH", directory.path());
    command
}

fn capture(directory: &TempDir) -> Value {
    let output = command(directory)
        .args([
            "capture",
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--allow-partial",
            "--async-adapters",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let envelope: Value = serde_json::from_slice(&output).unwrap();
    let schema: Value = serde_json::from_str(include_str!("../../../schemas/async.json")).unwrap();
    draft202012::new(&schema)
        .unwrap()
        .validate(&envelope["extensions"][EXTENSION])
        .unwrap();
    let awaited_return = envelope["extensions"][EXTENSION]["callables"][0]["awaited_return"]
        .as_str()
        .unwrap();
    assert!(matches!(awaited_return, "str" | "builtins.str"));
    assert!(
        envelope["extensions"]["pyo3_bindgen.capture"]["assessment"]["representation"]["losses"]
            .as_array()
            .unwrap()
            .iter()
            .all(|loss| loss["reason"] != "async_semantics")
    );
    fs::write(directory.join("schema.json"), &output).unwrap();
    fs::write(
        directory.join("plain.json"),
        serde_json::to_vec(&envelope["schema"]).unwrap(),
    )
    .unwrap();
    envelope
}

fn capture_without_async_opt_in(directory: &TempDir) -> Value {
    let output = command(directory)
        .args([
            "capture",
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--allow-partial",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).unwrap()
}

fn replay(directory: &TempDir, source: &str, extra: &[&str]) -> assert_cmd::Command {
    let mut command = command(directory);
    command.args(["--ir", source]).args(extra);
    command
}

fn position<'a>(analysis: &'a Value, kind: &str) -> &'a Value {
    analysis["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|position| {
            position["identity"]["symbol"] == "sample.fetch"
                && position["identity"]["position"]["kind"] == kind
        })
        .unwrap_or_else(|| panic!("missing {kind} position: {analysis}"))
}

fn assert_typed_string(mapping: &Value) {
    let owned_type = mapping["owned_type"].as_str().unwrap();
    assert!(owned_type.contains("String"), "{owned_type}");
    assert!(!owned_type.contains("PyAny"), "{owned_type}");
}

#[test]
fn async_adapter_cli_capture_and_replay_are_independently_opted_in() {
    let directory = directory();
    capture(&directory);

    let default_analysis = replay(
        &directory,
        "schema.json",
        &[
            "--analysis",
            "default-analysis.json",
            "--report",
            "default-report.json",
        ],
    )
    .assert()
    .code(publication_exit())
    .get_output()
    .stdout
    .clone();
    let default = replay(&directory, "schema.json", &[])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = replay(&directory, "plain.json", &[])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(default, plain, "disabled async metadata preserves bytes");
    assert_eq!(default_analysis, default);
    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("default-analysis.json")).unwrap())
            .unwrap();
    assert!(analysis["options"].get("type_families").is_none());
    let default_report: Value =
        serde_json::from_slice(&fs::read(directory.join("default-report.json")).unwrap()).unwrap();

    let live = command(&directory)
        .args([
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--async-adapters",
            "--analysis",
            "live-analysis.json",
        ])
        .assert()
        .code(publication_exit());
    let live_rust = String::from_utf8(live.get_output().stdout.clone()).unwrap();
    assert!(live_rust.contains("pub fn fetch_task<"), "{live_rust}");
    let live_analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("live-analysis.json")).unwrap()).unwrap();
    assert_eq!(live_analysis["options"]["type_families"]["async_tasks"], 1);
    assert_typed_string(&position(&live_analysis, "awaited_return")["mappings"][0]);

    let result = replay(
        &directory,
        "schema.json",
        &[
            "--async-adapters",
            "--analysis",
            "analysis.json",
            "--report",
            "report.json",
        ],
    )
    .assert()
    .code(publication_exit());
    let rust = String::from_utf8(result.get_output().stdout.clone()).unwrap();
    assert!(
        rust.contains("pub fn fetch<"),
        "raw coroutine entry stays: {rust}"
    );
    assert!(
        rust.contains("pub fn fetch_task<"),
        "task helper is opt-in: {rust}"
    );
    let raw_start = rust.find("pub fn fetch<").unwrap();
    let raw_tail = &rust[raw_start..];
    let raw_signature = &raw_tail[..raw_tail.find('{').unwrap()];
    assert!(
        raw_signature.contains("PyAny"),
        "raw return stays dynamic: {raw_signature}"
    );

    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("analysis.json")).unwrap()).unwrap();
    assert_eq!(analysis["options"]["type_families"]["async_tasks"], 1);
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    draft202012::new(&schema)
        .unwrap()
        .validate(&analysis)
        .unwrap();

    let raw = position(&analysis, "return");
    let awaited = position(&analysis, "awaited_return");
    assert_typed_string(&awaited["mappings"][0]);
    let raw_locations = raw["mappings"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|mapping| mapping["locations"].as_array().unwrap())
        .collect::<Vec<_>>();
    let awaited_locations = awaited["mappings"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|mapping| mapping["locations"].as_array().unwrap())
        .collect::<Vec<_>>();
    assert!(
        raw_locations
            .iter()
            .all(|location| location["member"] != "fetch_task")
    );
    assert!(
        awaited_locations
            .iter()
            .any(|location| location["member"] == "fetch_task")
    );
    let report: Value =
        serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap();
    assert_ne!(report["operation_id"], default_report["operation_id"]);
    let transport_hash = {
        use sha2::{Digest, Sha256};
        format!(
            "sha256:{:x}",
            Sha256::digest(fs::read(directory.join("schema.json")).unwrap())
        )
    };
    assert_eq!(report["modules"][0]["source_hash"], transport_hash);
}

#[test]
fn requested_async_metadata_rejects_invalid_and_schema_mismatched_extensions() {
    let directory = directory();
    let envelope = capture(&directory);

    let mutations: [(&str, MetadataMutation); 2] = [
        (
            "invalid",
            Box::new(|metadata: &mut Value| {
                metadata["callables"][0]["role"] = json!("property");
            }),
        ),
        (
            "mismatch",
            Box::new(|metadata: &mut Value| {
                metadata["schema"]["sha256"] = json!("0".repeat(64));
            }),
        ),
    ];
    for (name, mutate) in mutations {
        let mut malformed = envelope.clone();
        mutate(&mut malformed["extensions"][EXTENSION]);
        fs::write(
            directory.join(format!("{name}.json")),
            serde_json::to_vec(&malformed).unwrap(),
        )
        .unwrap();
        replay(&directory, &format!("{name}.json"), &[])
            .assert()
            .success();
        replay(&directory, &format!("{name}.json"), &["--async-adapters"])
            .assert()
            .failure();
    }
}

#[test]
fn capture_help_advertises_independent_async_metadata_acquisition() {
    let directory = directory();
    let help = command(&directory)
        .args(["capture", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(String::from_utf8_lossy(&help).contains("--async-adapters"));
}

#[test]
fn capture_async_metadata_requires_its_own_opt_in() {
    let directory = directory();
    let disabled = capture_without_async_opt_in(&directory);
    assert!(disabled["extensions"].get(EXTENSION).is_none());

    let enabled = capture(&directory);
    assert!(enabled["extensions"].get(EXTENSION).is_some());
}

#[test]
fn async_opt_in_does_not_invent_awaited_returns_for_overload_signatures() {
    let directory = directory();
    fs::write(
        directory.join("sample.py"),
        "from typing import overload
@overload
async def convert(value: int) -> str: ...
@overload
async def convert(value: str) -> int: ...
async def convert(value: object) -> object:
    return value
",
    )
    .unwrap();
    let bytes = command(&directory)
        .args([
            "capture",
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--allow-partial",
            "--async-adapters",
            "--overloads",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    fs::write(directory.join("schema.json"), &bytes).unwrap();
    let Some(groups) = envelope["extensions"]["pyo3_bindgen.overloads"]["groups"].as_array() else {
        // The producer only retains runtime overload metadata on interpreters that expose it.
        return;
    };
    if groups.is_empty() {
        return;
    }

    let result = replay(
        &directory,
        "schema.json",
        &[
            "--async-adapters",
            "--overloads",
            "--analysis",
            "analysis.json",
        ],
    )
    .assert()
    .code(publication_exit());
    let rust = String::from_utf8(result.get_output().stdout.clone()).unwrap();
    assert!(rust.contains("convert_overload_1"), "{rust}");
    assert!(rust.contains("convert_overload_2"), "{rust}");
    assert!(!rust.contains("convert_overload_1_task"), "{rust}");
    assert!(!rust.contains("convert_overload_2_task"), "{rust}");

    let analysis: Value =
        serde_json::from_slice(&fs::read(directory.join("analysis.json")).unwrap()).unwrap();
    let group = analysis["overloads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["symbol"] == "sample.convert")
        .unwrap();
    assert_eq!(group["signatures"].as_array().unwrap().len(), 2);
    assert!(
        group["signatures"]
            .as_array()
            .unwrap()
            .iter()
            .all(|signature| signature.get("awaited_return").is_none())
    );
}
