#![allow(clippy::unwrap_used)]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use std::{fs, time::Duration};
#[path = "support/owned_temp.rs"]
mod owned_temp;
use owned_temp::TempDir;

const OLD: &str =
    include_str!("../../pyo3_bindgen_engine/tests/fixtures/semantic_comparison_old.json");
const NEW: &str =
    include_str!("../../pyo3_bindgen_engine/tests/fixtures/semantic_comparison_new.json");
fn fixture() -> TempDir {
    let directory = TempDir::create("semantic-compare");
    fs::write(directory.join("old.json"), OLD).unwrap();
    fs::write(directory.join("new.json"), NEW).unwrap();
    directory
}
fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .env_remove("RUST_LOG")
        .args(["compare", "old.json", "new.json"]);
    command
}

#[test]
fn comparison_is_a_separate_command() {
    cargo_bin_cmd!("pyo3_bindgen")
        .args(["compare", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--fail-on"));
}

#[test]
fn comparison_policies_json_and_human_preserve_input_files_without_python() {
    let directory = fixture();
    for (policy, code) in [("breaking", 1), ("review", 1), ("any", 1), ("none", 0)] {
        let output = command(&directory)
            .args(["--format", "json", "--fail-on", policy])
            .assert()
            .code(code)
            .get_output()
            .clone();
        assert_eq!((output.stderr).len(), 0);
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(document["policy"], policy);
        assert_eq!(
            document["status"],
            if code == 0 { "accepted" } else { "rejected" }
        );
        assert_eq!(document["changes"][0]["category"], "signature");
        assert_eq!(document["changes"][0]["rust"], "breaking");
        assert_eq!(document["changes"][0]["python"], "none");
        assert!(
            jsonschema::validator_for(
                &serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                    .unwrap()
            )
            .unwrap()
            .is_valid(&document)
        );
    }
    command(&directory)
        .assert()
        .code(1)
        .stdout(predicates::str::contains("Rust: breaking, Python: none"));
    assert_eq!(fs::read_to_string(directory.join("old.json")).unwrap(), OLD);
    assert_eq!(fs::read_to_string(directory.join("new.json")).unwrap(), NEW);
}

#[test]
fn incompatible_incomplete_invalid_and_bounded_inputs_are_not_policy_successes() {
    for (mutation, code) in [
        ("config", "comparison_incompatible"),
        ("incomplete", "comparison_incomplete"),
        ("unknown", "comparison_invalid_manifest"),
    ] {
        let directory = fixture();
        let mut new: Value = serde_json::from_str(NEW).unwrap();
        match mutation {
            "config" => new["requested"]["roots"] = json!(["elsewhere"]),
            "incomplete" => new["acquisition"]["complete"] = false.into(),
            _ => new["extra"] = true.into(),
        }
        fs::write(
            directory.join("new.json"),
            serde_json::to_vec(&new).unwrap(),
        )
        .unwrap();
        let output = command(&directory)
            .args(["--format", "json", "--fail-on", "none"])
            .assert()
            .code(2)
            .get_output()
            .clone();
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(document["status"], "invalid");
        assert_eq!(document["code"], code);
        assert!(document.get("changes").is_none());
        assert!(
            jsonschema::validator_for(
                &serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                    .unwrap()
            )
            .unwrap()
            .is_valid(&document)
        );
    }
    let directory = fixture();
    for (flag, value) in [
        ("--max-input-bytes", "0"),
        ("--max-nodes", "0"),
        ("--max-changes", "0"),
        ("--max-output-bytes", "0"),
        ("--max-input-bytes", "67108865"),
    ] {
        command(&directory).args([flag, value]).assert().code(2);
    }
    command(&directory)
        .args(["--output", "old.json"])
        .assert()
        .code(2);
    assert_eq!(fs::read_to_string(directory.join("old.json")).unwrap(), OLD);
}

#[cfg(unix)]
#[test]
fn symlinks_directories_and_fifo_inputs_fail_without_blocking() {
    use std::os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, symlink},
    };
    let directory = fixture();
    fs::remove_file(directory.join("old.json")).unwrap();
    symlink(directory.join("new.json"), directory.join("old.json")).unwrap();
    command(&directory).assert().code(2);
    fs::remove_file(directory.join("old.json")).unwrap();
    fs::create_dir(directory.join("old.json")).unwrap();
    command(&directory).assert().code(2);
    fs::remove_dir(directory.join("old.json")).unwrap();
    let fifo = std::ffi::CString::new(directory.join("old.json").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(
        fs::metadata(directory.join("old.json"))
            .unwrap()
            .file_type()
            .is_fifo()
    );
    command(&directory).assert().code(2);
}

#[test]
fn live_adaptive_output_is_readable_without_python_during_comparison() {
    let directory = fixture();
    fs::write(directory.join("compare_live.py"), "class Base:\n    def keep(self, value: int = 1) -> int:\n        return value\nclass Child(Base):\n    pass\n").unwrap();
    for flat in [false, true] {
        let mut generate = cargo_bin_cmd!("pyo3_bindgen");
        generate
            .current_dir(&directory)
            .env("PYTHONPATH", &directory)
            .env_remove("PYTHONHOME")
            .timeout(Duration::from_secs(30))
            .args([
                "-m",
                "compare_live",
                "--root",
                "compare_live",
                "--call-builders",
                "--semantic-manifest",
                "old.json",
            ]);
        if flat {
            generate.arg("--no-deduplicate-inherited-members");
        }
        generate.assert().code(if cfg!(unix) { 0 } else { 3 });
        fs::copy(directory.join("old.json"), directory.join("new.json")).unwrap();
        command(&directory)
            .args(["--format", "json", "--fail-on", "any"])
            .assert()
            .success();
    }
}
