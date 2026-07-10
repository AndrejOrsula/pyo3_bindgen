mod test_cli {
    use assert_cmd::cargo::cargo_bin_cmd;
    use predicates::prelude::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    const BIN_NAME: &str = "pyo3_bindgen";

    fn cli_command() -> assert_cmd::Command {
        cargo_bin_cmd!("pyo3_bindgen")
    }

    fn temp_dir(test_name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_cli_{test_name}_{}_{}",
            std::process::id(),
            nanos
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn test_cli_help() {
        // Arrange
        let mut cmd = cli_command();

        // Act
        let assert = cmd.arg("-h").assert();

        // Assert
        assert.success().stdout(
            predicate::str::contains(format!("Usage: {BIN_NAME}"))
                .and(predicate::str::contains("Options:"))
                .and(predicate::str::contains("--module-name <MODULE_NAMES>"))
                .and(predicate::str::contains("--output <OUTPUT>"))
                .and(predicate::str::contains("--output-dir <OUTPUT_DIR>"))
                .and(predicate::str::contains("--report <REPORT>"))
                .and(predicate::str::contains("--check"))
                .and(predicate::str::contains("--include-private"))
                .and(predicate::str::contains("--no-traverse-submodules"))
                .and(predicate::str::contains(
                    "--blocklist-name <BLOCKLIST_NAMES>",
                )),
        );
    }

    #[test]
    fn test_cli_default() {
        // Arrange
        let mut cmd = cli_command();

        // Act
        let assert = cmd.assert();

        // Assert
        assert.failure().stderr(
            predicate::str::contains("error: the following required arguments")
                .and(predicate::str::contains("--module-name <MODULE_NAMES>"))
                .and(predicate::str::contains(format!("Usage: {BIN_NAME}"))),
        );
    }

    #[test]
    fn test_cli_bindgen_os() {
        // Arrange
        let mut cmd = cli_command();

        // Act
        let assert = cmd.arg("-m").arg("os").assert();

        // Assert: success and stdout contains expected generated item
        assert
            .success()
            .stdout(predicate::str::contains("pub mod os"));
    }

    #[test]
    fn test_cli_bindgen_sys() {
        // Arrange
        let mut cmd = cli_command();

        // Act
        let assert = cmd.arg("-m").arg("sys").assert();

        // Assert: success and stdout contains expected generated item
        assert
            .success()
            .stdout(predicate::str::contains("pub mod sys"));
    }

    #[test]
    fn test_cli_file_report_and_check_mode() {
        // Arrange
        let temp_dir = temp_dir("file_report_and_check_mode");
        let output = temp_dir.join("bindings.rs");
        let report = temp_dir.join("report.json");

        // Act
        let mut generate_cmd = cli_command();
        let generate_assert = generate_cmd
            .args(["-m", "sys", "--output"])
            .arg(&output)
            .args(["--report"])
            .arg(&report)
            .assert();

        // Assert
        generate_assert.success();
        assert!(fs::read_to_string(&output).unwrap().contains("pub mod sys"));
        let report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(
            report_json["outputs"][0]["path"],
            output.display().to_string()
        );

        let mut check_cmd = cli_command();
        check_cmd
            .args(["-m", "sys", "--output"])
            .arg(&output)
            .arg("--check")
            .assert()
            .success();

        fs::write(&output, "stale\n").unwrap();
        let drift_report = temp_dir.join("drift_report.json");
        let mut drift_cmd = cli_command();
        drift_cmd
            .args(["-m", "sys", "--output"])
            .arg(&output)
            .arg("--check")
            .arg("--report")
            .arg(&drift_report)
            .assert()
            .failure()
            .stderr(predicate::str::contains("generated output drift detected"));
        let drift_report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&drift_report).unwrap()).unwrap();
        assert!(drift_report_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "output_drift"));
    }

    #[test]
    fn test_cli_output_dir() {
        // Arrange
        let temp_dir = temp_dir("output_dir");

        // Act
        let mut cmd = cli_command();
        let assert = cmd
            .args(["-m", "sys", "--output-dir"])
            .arg(&temp_dir)
            .assert();

        // Assert
        assert.success();
        assert!(temp_dir.join("bindings.rs").exists());
    }

    #[test]
    fn test_cli_warning_policy_report() {
        // Arrange
        let temp_dir = temp_dir("warning_policy_report");
        let python_dir = temp_dir.join("python");
        fs::create_dir_all(&python_dir).unwrap();
        fs::write(
            python_dir.join("warnmod.py"),
            r#"
from enum import Flag, auto

class Permission(Flag):
    READ = auto()
    WRITE = auto()
"#,
        )
        .unwrap();
        let report = temp_dir.join("warning_report.json");

        // Act
        let mut cmd = cli_command();
        let assert = cmd
            .env("PYTHONPATH", &python_dir)
            .args(["-m", "warnmod", "--deny-warnings", "--report"])
            .arg(&report)
            .assert();

        // Assert
        assert
            .failure()
            .stderr(predicate::str::contains("--deny-warnings is set"));
        let report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
        assert!(report_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "enum_flag_fallback"));
        assert!(report_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "warning_policy"));
    }

    #[test]
    fn test_cli_filters_private_blocklist_and_submodule_traversal() {
        // Arrange
        let temp_dir = temp_dir("filters_private_blocklist_and_submodule_traversal");
        let python_dir = temp_dir.join("python");
        let package_dir = python_dir.join("filterpkg");
        fs::create_dir_all(&package_dir).unwrap();
        fs::write(
            package_dir.join("__init__.py"),
            r#"
from . import child

def visible():
    pass

def _secret():
    pass

def blocked():
    pass
"#,
        )
        .unwrap();
        fs::write(
            package_dir.join("child.py"),
            r#"
def child_visible():
    pass
"#,
        )
        .unwrap();
        let default_output = temp_dir.join("default.rs");
        let filtered_output = temp_dir.join("filtered.rs");
        let filtered_report = temp_dir.join("filtered_report.json");

        // Act + assert default filtering keeps public attrs, skips private attrs, and traverses packages.
        let mut default_cmd = cli_command();
        default_cmd
            .env("PYTHONPATH", &python_dir)
            .args(["-m", "filterpkg", "--output"])
            .arg(&default_output)
            .assert()
            .success();
        let default_bindings = fs::read_to_string(&default_output).unwrap();
        assert!(default_bindings.contains("pub fn visible"));
        assert!(default_bindings.contains("pub fn blocked"));
        assert!(default_bindings.contains("pub mod child"));
        assert!(!default_bindings.contains("pub fn _secret"));

        // Act + assert explicit flags include private attrs, skip the custom blocklist, and stop at the package root.
        let mut filtered_cmd = cli_command();
        filtered_cmd
            .env("PYTHONPATH", &python_dir)
            .args([
                "-m",
                "filterpkg",
                "--include-private",
                "--no-traverse-submodules",
                "--blocklist-name",
                "blocked",
                "--output",
            ])
            .arg(&filtered_output)
            .args(["--report"])
            .arg(&filtered_report)
            .assert()
            .success();
        let filtered_bindings = fs::read_to_string(&filtered_output).unwrap();
        assert!(filtered_bindings.contains("pub fn visible"));
        assert!(filtered_bindings.contains("pub fn _secret"));
        assert!(!filtered_bindings.contains("pub fn blocked"));
        assert!(!filtered_bindings.contains("pub mod child"));
        let report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&filtered_report).unwrap()).unwrap();
        assert_eq!(report_json["modules"].as_array().unwrap().len(), 1);
        assert_eq!(report_json["modules"][0]["name"], "filterpkg");
    }

    #[test]
    fn test_cli_warning_budget() {
        // Arrange: a Python module that triggers at least one codegen warning
        // (Flag enums fall back to a generic binding, emitting enum_flag_fallback)
        let temp_dir = temp_dir("warning_budget");
        let python_dir = temp_dir.join("python");
        fs::create_dir_all(&python_dir).unwrap();
        fs::write(
            python_dir.join("budgetmod.py"),
            r#"
from enum import Flag, auto

class Permission(Flag):
    READ = auto()
    WRITE = auto()
"#,
        )
        .unwrap();

        // A generous budget must pass
        let mut pass_cmd = cli_command();
        pass_cmd
            .env("PYTHONPATH", &python_dir)
            .args(["-m", "budgetmod", "--warning-budget", "100"])
            .assert()
            .success();

        // A budget of 0 must fail because the module generates at least one warning
        let mut fail_cmd = cli_command();
        fail_cmd
            .env("PYTHONPATH", &python_dir)
            .args(["-m", "budgetmod", "--warning-budget", "0"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("warning budget"));
    }

    // --- --ir end-to-end tests ---

    /// Minimal valid SchemaIr JSON: one module ("mymod") with one class ("mymod.MyClass")
    /// and one free function ("mymod.greet").  Written to a temp file and fed to the CLI
    /// via `--ir`; no live Python introspection required.
    fn minimal_ir_json() -> String {
        serde_json::json!({
            "modules": [{
                "name": "mymod",
                "is_package": false,
                "classes": [{
                    "name": "mymod.MyClass",
                    "base_classes": [],
                    "methods": [{
                        "name": "mymod.MyClass.__init__",
                        "kind": { "Method": { "method_type": "Constructor" } },
                        "params": [
                            { "name": "self", "kind": "PositionalOrKeyword", "annotation": "", "has_default": false }
                        ],
                        "return_type": "",
                        "docstring": null
                    }]
                }],
                "functions": [{
                    "name": "mymod.greet",
                    "kind": "Function",
                    "params": [
                        { "name": "name", "kind": "PositionalOrKeyword", "annotation": "str", "has_default": false }
                    ],
                    "return_type": "str",
                    "docstring": null
                }]
            }]
        })
        .to_string()
    }

    #[test]
    fn test_cli_ir_generates_rust_to_stdout() {
        // Arrange: write a minimal SchemaIr JSON to a temp file
        let temp_dir = temp_dir("ir_generates_rust_to_stdout");
        let ir_path = temp_dir.join("schema.json");
        fs::write(&ir_path, minimal_ir_json()).unwrap();

        // Act: invoke CLI with --ir (no --module-name, no Python required)
        let mut cmd = cli_command();
        let assert = cmd.arg("--ir").arg(&ir_path).assert();

        // Assert: exits 0 and stdout contains the expected Rust module and items
        assert
            .success()
            .stdout(predicate::str::contains("pub mod mymod"))
            .stdout(predicate::str::contains("pub struct MyClass"))
            .stdout(predicate::str::contains("pub fn greet"));
    }

    #[test]
    fn test_cli_ir_writes_output_file() {
        // Arrange
        let temp_dir = temp_dir("ir_writes_output_file");
        let ir_path = temp_dir.join("schema.json");
        let output_path = temp_dir.join("bindings.rs");
        fs::write(&ir_path, minimal_ir_json()).unwrap();

        // Act
        let mut cmd = cli_command();
        cmd.arg("--ir")
            .arg(&ir_path)
            .arg("--output")
            .arg(&output_path)
            .assert()
            .success();

        // Assert: output file exists and contains expected Rust items
        let bindings = fs::read_to_string(&output_path).unwrap();
        assert!(bindings.contains("pub mod mymod"), "expected pub mod mymod");
        assert!(
            bindings.contains("pub struct MyClass"),
            "expected MyClass wrapper"
        );
        assert!(bindings.contains("pub fn greet"), "expected greet fn");
    }

    #[test]
    fn test_cli_ir_missing_file_exits_nonzero() {
        // Arrange: path that does not exist
        let temp_dir = temp_dir("ir_missing_file");
        let ir_path = temp_dir.join("nonexistent.json");

        // Act
        let mut cmd = cli_command();
        let assert = cmd.arg("--ir").arg(&ir_path).assert();

        // Assert: non-zero exit with a helpful error message
        assert
            .failure()
            .stderr(predicate::str::contains("Failed to read IR file"));
    }

    #[test]
    fn test_cli_ir_malformed_json_exits_nonzero() {
        // Arrange: syntactically invalid JSON
        let temp_dir = temp_dir("ir_malformed_json");
        let ir_path = temp_dir.join("bad.json");
        fs::write(&ir_path, "{ not valid json }").unwrap();

        // Act
        let mut cmd = cli_command();
        let assert = cmd.arg("--ir").arg(&ir_path).assert();

        // Assert: non-zero exit with a parse-error message
        assert
            .failure()
            .stderr(predicate::str::contains("Failed to parse IR file"));
    }

    #[test]
    fn test_cli_ir_with_report() {
        // Arrange
        let temp_dir = temp_dir("ir_with_report");
        let ir_path = temp_dir.join("schema.json");
        let report_path = temp_dir.join("report.json");
        fs::write(&ir_path, minimal_ir_json()).unwrap();

        // Act
        let mut cmd = cli_command();
        cmd.arg("--ir")
            .arg(&ir_path)
            .arg("--report")
            .arg(&report_path)
            .assert()
            .success();

        // Assert: report JSON is written
        let report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        // The --ir path must not require any live module flag
        assert!(report_json["outputs"].is_array());
    }

    #[test]
    fn test_cli_parse_failure_writes_report() {
        // Arrange
        let temp_dir = temp_dir("parse_failure_writes_report");
        let report = temp_dir.join("failure_report.json");

        // Act
        let mut cmd = cli_command();
        let assert = cmd
            .args(["-m", "definitely_missing_bindgen_module", "--report"])
            .arg(&report)
            .assert();

        // Assert
        assert
            .failure()
            .stderr(predicate::str::contains("Failed to parse the content"));
        let report_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
        assert!(report_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "module_parse_failed"
                && diagnostic["path"] == "definitely_missing_bindgen_module"));
    }
}
