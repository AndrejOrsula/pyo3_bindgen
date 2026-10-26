#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use pyo3_bindgen::SchemaIr;
use serde_json::{Value, json};
use sha2::Sha256;
use std::fs;
use std::time::Duration;

const NESTED: &str = "pyo3_bindgen.nested_classes";
const SOURCE: &str = "
class Outer:
    class Inner:
        def add(self, amount: int) -> int:
            return amount + 1

InnerAlias = Outer.Inner

class Base:
    class Child:
        pass

class Inherits(Base):
    pass

class Shadows(Base):
    class Child:
        pass
";

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(45))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONSTARTUP")
        .env("PYTHONPATH", directory.path());
    command
}

fn fixture_schema() -> SchemaIr {
    serde_json::from_value(json!({
        "modules": [{
            "name": "sample",
            "is_package": false,
            "classes": [
                {"name": "sample.Outer"},
                {"name": "sample.Outer.Inner"}
            ],
            "imports": [{"origin": "sample.Outer.Inner", "target": "sample.InnerAlias"}]
        }]
    }))
    .expect("valid nested SchemaIr")
}

fn flat_schema() -> SchemaIr {
    serde_json::from_value(json!({
        "modules": [{"name": "flat", "is_package": false}]
    }))
    .expect("valid flat SchemaIr")
}

fn nested_depth_schema(owner_segments: usize) -> SchemaIr {
    let mut path = String::from("nested_depth");
    let classes = (1..=owner_segments)
        .map(|index| {
            use std::fmt::Write as _;
            write!(path, ".Class{index}").unwrap();
            json!({"name": path})
        })
        .collect::<Vec<_>>();
    serde_json::from_value(json!({
        "modules": [{
            "name": "nested_depth",
            "is_package": false,
            "classes": classes
        }]
    }))
    .expect("valid nested depth SchemaIr")
}

fn envelope(schema: &SchemaIr, schema_hash: Option<&str>) -> Vec<u8> {
    use sha2::Digest as _;

    let schema_bytes = serde_json::to_vec(schema).expect("canonical SchemaIr bytes");
    let digest = format!("{:x}", Sha256::digest(&schema_bytes));
    let value = json!({
        "schema": schema,
        "extensions": {
            (NESTED): {
                "schema_identity": {
                    "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                    "sha256": schema_hash.unwrap_or(&digest),
                    "bytes": schema_bytes.len()
                },
                "owners": if schema.modules[0]
                    .classes
                    .iter()
                    .any(|class| class.name == "sample.Outer.Inner")
                {
                    json!([{
                        "class_path": "sample.Outer.Inner",
                        "owner_class_path": "sample.Outer"
                    }])
                } else {
                    json!([])
                }
            }
        }
    });
    serde_json::to_vec(&value).expect("envelope JSON")
}

fn report(directory: &TempDir, path: &str) -> Value {
    let report_path = directory.join(path);
    let bytes = fs::read(&report_path)
        .unwrap_or_else(|error| panic!("analysis report {path:?} should be readable: {error}"));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!("analysis report {path:?} should contain valid JSON: {error}")
    })
}

#[test]
fn nested_classes_flag_is_listed_and_keeps_default_cli_surface() {
    let directory = TempDir::create("nested_classes_help");
    let help = command(&directory)
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(String::from_utf8_lossy(&help).contains("--nested-classes"));

    fs::write(directory.join("sample.py"), SOURCE).unwrap();
    let default = command(&directory)
        .args(["--module-name", "sample", "--no-traverse-submodules"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let repeated = command(&directory)
        .args(["--module-name", "sample", "--no-traverse-submodules"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(default, repeated);
    assert!(!String::from_utf8_lossy(&default).contains("pub mod __nested_classes"));
}

#[test]
fn live_capture_replay_selection_aliases_shadows_and_analysis_use_canonical_owner_paths() {
    use sha2::Digest as _;

    let directory = TempDir::create("nested_classes_live_capture");
    fs::write(directory.join("sample.py"), SOURCE).unwrap();

    let live = command(&directory)
        .args([
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--nested-classes",
            "--analysis",
            "live-analysis.json",
            "--root",
            "sample.Outer.Inner.add",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let live_rust = String::from_utf8_lossy(&live);
    assert!(
        live_rust.contains("pub mod __nested_classes"),
        "{live_rust}"
    );
    assert!(live_rust.contains("pub mod Outer"), "{live_rust}");
    assert!(live_rust.contains("pub mod Inner"), "{live_rust}");
    assert!(live_rust.contains("pub struct InnerClass"), "{live_rust}");
    assert!(live_rust.contains("fn add"), "{live_rust}");
    assert!(!live_rust.contains("pub struct ChildClass"), "{live_rust}");

    let analysis = report(&directory, "live-analysis.json");
    assert_eq!(analysis["options"]["type_families"]["nested_classes"], 1);
    assert_eq!(
        analysis["rust"]["sha256"],
        format!("{:x}", Sha256::digest(&live))
    );
    let add = analysis["positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|position| position["identity"]["symbol"] == "sample.Outer.Inner.add")
        .expect("selected method has an analysis position");
    let location = add["mappings"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|mapping| mapping["locations"].as_array().unwrap())
        .find(|location| location["member"] == "add")
        .expect("analysis points at the emitted method");
    assert!(
        add["mappings"].as_array().unwrap().iter().any(|mapping| {
            mapping["rust_module"]
                .as_str()
                .is_some_and(|module| module.contains("__nested_classes::Outer::Inner"))
        }),
        "expected nested Rust module in analysis location: {location}"
    );

    let captured = command(&directory)
        .arg("capture")
        .args([
            "--module-name",
            "sample",
            "--no-traverse-submodules",
            "--nested-classes",
            "--allow-partial",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let capture: Value = serde_json::from_slice(&captured).unwrap();
    let extension = &capture["extensions"][NESTED];
    let owners = extension["owners"].as_array().unwrap();
    assert!(owners.iter().any(|owner| {
        owner["class_path"] == "sample.Base.Child" && owner["owner_class_path"] == "sample.Base"
    }));
    assert!(owners.iter().any(|owner| {
        owner["class_path"] == "sample.Shadows.Child"
            && owner["owner_class_path"] == "sample.Shadows"
    }));
    assert!(
        !owners
            .iter()
            .any(|owner| owner["class_path"] == "sample.Inherits.Child")
    );
    assert!(
        capture["schema"]["modules"][0]["imports"]
            .as_array()
            .unwrap()
            .iter()
            .any(|import| {
                import["origin"] == "sample.Outer.Inner" && import["target"] == "sample.InnerAlias"
            })
    );
    assert!(
        !capture["extensions"]["pyo3_bindgen.capture"]["assessment"]["representation"]["losses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|loss| loss["reason"] == "nested_ownership")
    );
    fs::write(directory.join("capture.json"), captured).unwrap();

    let replay = command(&directory)
        .args([
            "--ir",
            "capture.json",
            "--nested-classes",
            "--root",
            "sample.Outer.Inner.add",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let replay_rust = String::from_utf8_lossy(&replay);
    assert!(
        replay_rust.contains("pub mod __nested_classes"),
        "{replay_rust}"
    );
    assert!(replay_rust.contains("pub mod Outer"), "{replay_rust}");
    assert!(replay_rust.contains("pub mod Inner"), "{replay_rust}");
    assert!(
        replay_rust.contains("pub struct InnerClass"),
        "{replay_rust}"
    );
    assert!(replay_rust.contains("fn add"), "{replay_rust}");
    assert!(!replay_rust.contains("pub struct Inner {"), "{replay_rust}");
}

#[test]
fn direct_ir_derives_nested_owners_and_metadata_errors_are_opt_in() {
    let directory = TempDir::create("nested_classes_direct_ir");
    let schema = fixture_schema();
    let direct = serde_json::to_vec(&schema).unwrap();
    fs::write(directory.join("direct.json"), &direct).unwrap();
    let output = command(&directory)
        .args(["--ir", "direct.json", "--nested-classes"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rust = String::from_utf8_lossy(&output);
    assert!(rust.contains("pub mod __nested_classes"), "{rust}");
    assert!(rust.contains("pub struct InnerClass"), "{rust}");

    let metadata_schema = flat_schema();
    let (tag, bytes, expected_status) = (
        "invalid",
        envelope(&metadata_schema, Some(&"0".repeat(64))),
        "schema_mismatch",
    );
    fs::write(directory.join(format!("{tag}.json")), bytes).unwrap();
    command(&directory)
        .args(["--ir", &format!("{tag}.json"), "--nested-classes"])
        .assert()
        .failure();

    command(&directory)
        .args([
            "--ir",
            &format!("{tag}.json"),
            "--report",
            &format!("{tag}-report.json"),
        ])
        .assert()
        .success();
    let report = report(&directory, &format!("{tag}-report.json"));
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["code"]
                    .as_str()
                    .is_some_and(|code| code.contains("nested") || code.contains("metadata"))
                    && item["severity"] == "warning"
            }),
        "disabled nested metadata should remain diagnostic ({expected_status}): {report}"
    );
}

#[test]
fn nested_owner_depth_is_bounded_before_cli_output_publication() {
    let directory = TempDir::create("nested_classes_depth");

    // One module segment + companion namespace + 30 owner segments uses the default
    // recursion budget of 32 exactly.
    let in_budget = serde_json::to_vec(&nested_depth_schema(30)).unwrap();
    fs::write(directory.join("in-budget.json"), in_budget).unwrap();
    let in_budget_output = command(&directory)
        .args([
            "--ir",
            "in-budget.json",
            "--nested-classes",
            "--output",
            "in-budget.rs",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(in_budget_output, Vec::<u8>::new());
    let generated = fs::read(directory.join("in-budget.rs")).unwrap();
    assert!(String::from_utf8_lossy(&generated).contains("pub mod __nested_classes"));

    // The next owner segment crosses the structural budget during validation. Generation
    // must fail before creating or publishing the requested artifact.
    let over_budget = serde_json::to_vec(&nested_depth_schema(31)).unwrap();
    fs::write(directory.join("over-budget.json"), over_budget).unwrap();
    let failure = command(&directory)
        .args([
            "--ir",
            "over-budget.json",
            "--nested-classes",
            "--output",
            "over-budget.rs",
            "--report",
            "over-budget-report.json",
        ])
        .assert()
        .failure();
    assert_eq!(failure.get_output().stdout, Vec::<u8>::new());
    assert!(!directory.join("over-budget.rs").exists());

    let failure_report = report(&directory, "over-budget-report.json");
    assert_eq!(failure_report["outputs"], json!([]));
    assert!(
        failure_report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| {
                diagnostic["code"] == "generation_failed"
                    && diagnostic["message"].as_str().is_some_and(|message| {
                        message.contains(
                            "resource limit exceeded for recursion_depth during validation",
                        ) && message.contains("observed 33, limit 32")
                    })
            }),
        "expected structured recursion resource failure: {failure_report}"
    );
}
