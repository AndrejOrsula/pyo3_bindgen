use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
#[cfg(unix)]
use std::ffi::CString;
use std::fs;
use std::time::Duration;
#[path = "support/owned_temp.rs"]
mod owned_temp;
use owned_temp::TempDir;
use predicates::str;
#[cfg(unix)]
use std::os::unix;

const OLD: &str =
    include_str!("../../pyo3_bindgen_engine/tests/fixtures/semantic_comparison_old.json");
const NEW: &str =
    include_str!("../../pyo3_bindgen_engine/tests/fixtures/semantic_comparison_new.json");
fn fixture() -> TempDir {
    let directory = TempDir::create("semantic-compare");
    fs::write(directory.join("old.json"), OLD).expect("old comparison fixture should be writable");
    fs::write(directory.join("new.json"), NEW).expect("new comparison fixture should be writable");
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
        .stdout(str::contains("--fail-on"));
}

#[test]
fn human_comparison_errors_use_stderr_and_parser_errors_have_standard_prefix() {
    let directory = fixture();
    fs::write(directory.join("new.json"), "not json")
        .expect("malformed comparison fixture should be writable");
    let malformed = command(&directory).assert().code(2).get_output().clone();
    assert_eq!(malformed.stdout, Vec::<u8>::new());
    let malformed_stderr = String::from_utf8_lossy(&malformed.stderr);
    assert!(
        malformed_stderr.contains("ERROR[comparison_invalid_manifest]"),
        "malformed manifest diagnostic was missing:\n{malformed_stderr}"
    );
    let unknown = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .args(["compare", "--unknown"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    let unknown_stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        unknown_stderr.contains("ERROR[invalid_arguments]"),
        "unknown-argument diagnostic was missing:\n{unknown_stderr}"
    );
}

#[test]
fn dash_operand_is_rejected_without_creating_a_dash_file() {
    let directory = fixture();
    for operands in [["-", "new.json"], ["old.json", "-"]] {
        let output = cargo_bin_cmd!("pyo3_bindgen")
            .current_dir(&directory)
            .args(["compare", operands[0], operands[1]])
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("ERROR[invalid_arguments]"),
            "dash-operand diagnostic was missing:\n{stderr}"
        );
        assert_eq!(output.stdout, Vec::<u8>::new());
        assert!(!directory.path().join("-").exists());
    }
}

#[test]
fn oversized_comparison_never_writes_partial_stdout() {
    let directory = fixture();
    let output = command(&directory)
        .args([
            "--format",
            "json",
            "--fail-on",
            "review",
            "--max-output-bytes",
            "1",
        ])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert_eq!(output.stdout, Vec::<u8>::new());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("comparison_output_limit"),
        "output-limit diagnostic was missing:\n{stderr}"
    );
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
        let document: Value = serde_json::from_slice(&output.stdout)
            .expect("comparison command should emit valid JSON");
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
                    .expect("semantic comparison schema fixture should be valid JSON")
            )
            .expect("semantic comparison schema should compile")
            .is_valid(&document),
            "comparison document should satisfy the schema: {document}"
        );
    }
    command(&directory)
        .assert()
        .code(1)
        .stdout(str::contains("Rust: breaking, Python: none"));
    assert_eq!(
        fs::read_to_string(directory.join("old.json"))
            .expect("old comparison fixture should remain readable"),
        OLD
    );
    assert_eq!(
        fs::read_to_string(directory.join("new.json"))
            .expect("new comparison fixture should remain readable"),
        NEW
    );
}

#[test]
fn incompatible_incomplete_invalid_and_bounded_inputs_are_not_policy_successes() {
    for (mutation, code) in [
        ("config", "comparison_incompatible"),
        ("incomplete", "comparison_incomplete"),
        ("unknown", "comparison_invalid_manifest"),
    ] {
        let directory = fixture();
        let mut new: Value =
            serde_json::from_str(NEW).expect("new comparison fixture should be valid JSON");
        match mutation {
            "config" => new["requested"]["roots"] = json!(["elsewhere"]),
            "incomplete" => new["acquisition"]["complete"] = false.into(),
            _ => new["extra"] = true.into(),
        }
        fs::write(
            directory.join("new.json"),
            serde_json::to_vec(&new).expect("mutated comparison fixture should serialize"),
        )
        .expect("mutated comparison fixture should be writable");
        let output = command(&directory)
            .args(["--format", "json", "--fail-on", "none"])
            .assert()
            .code(2)
            .get_output()
            .clone();
        let document: Value = serde_json::from_slice(&output.stdout)
            .expect("invalid comparison command should emit valid JSON diagnostics");
        assert_eq!(document["status"], "invalid");
        assert_eq!(document["code"], code);
        assert!(document.get("changes").is_none());
        assert!(
            jsonschema::validator_for(
                &serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                    .expect("semantic comparison schema fixture should be valid JSON")
            )
            .expect("semantic comparison schema should compile")
            .is_valid(&document),
            "invalid comparison document should satisfy the schema: {document}"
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
    assert_eq!(
        fs::read_to_string(directory.join("old.json"))
            .expect("old comparison fixture should remain readable"),
        OLD
    );
}

#[cfg(unix)]
#[test]
fn symlinks_directories_and_fifo_inputs_fail_without_blocking() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::FileTypeExt;
    let directory = fixture();
    fs::remove_file(directory.join("old.json"))
        .expect("old comparison fixture should be removable");
    unix::fs::symlink(directory.join("new.json"), directory.join("old.json"))
        .expect("comparison symlink fixture should be creatable");
    command(&directory).assert().code(2);
    fs::remove_file(directory.join("old.json"))
        .expect("comparison symlink fixture should be removable");
    fs::create_dir(directory.join("old.json"))
        .expect("directory input fixture should be creatable");
    command(&directory).assert().code(2);
    fs::remove_dir(directory.join("old.json"))
        .expect("directory input fixture should be removable");
    let fifo = CString::new(directory.join("old.json").as_os_str().as_bytes())
        .expect("FIFO fixture path should not contain a NUL byte");
    // SAFETY: `fifo` owns a live NUL-terminated pathname for the duration of the call.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(
        fs::metadata(directory.join("old.json"))
            .expect("comparison input metadata should be readable")
            .file_type()
            .is_fifo()
    );
    command(&directory).assert().code(2);
}

#[test]
fn live_adaptive_output_is_readable_without_python_during_comparison() {
    let directory = fixture();
    fs::write(directory.join("compare_live.py"), "class Base:\n    def keep(self, value: int = 1) -> int:\n        return value\nclass Child(Base):\n    pass\n")
        .expect("live comparison Python fixture should be writable");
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
        fs::copy(directory.join("old.json"), directory.join("new.json"))
            .expect("generated semantic manifest should be copied for comparison");
        command(&directory)
            .args(["--format", "json", "--fail-on", "any"])
            .assert()
            .success();
    }
}
