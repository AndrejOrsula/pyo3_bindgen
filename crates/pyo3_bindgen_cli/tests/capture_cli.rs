#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
#[cfg(unix)]
use pyo3_bindgen::publication::Request;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::Duration;
use std::{fs, time};

const EXTENSION: &str = "pyo3_bindgen.capture";

fn wire(bytes: &[u8]) -> Value {
    assert_eq!(bytes.last(), Some(&b'\n'));
    let value: Value = serde_json::from_slice(bytes).unwrap();
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = jsonschema::Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/schema_ir.json")).unwrap(),
        )
        .unwrap()
        .add(
            format!("{base}analysis.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/analysis.json")).unwrap(),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(
            &serde_json::from_str::<Value>(include_str!("../../../schemas/capture.json")).unwrap(),
        )
        .unwrap()
        .validate(&value)
        .unwrap();
    value
}

fn file_exit() -> i32 {
    if cfg!(unix) { 0 } else { 3 }
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONSTARTUP")
        .env("PYTHONPATH", directory.path())
        .arg("capture");
    command
}

#[test]
fn capture_help_is_separate_and_does_not_start_python() {
    let directory = TempDir::create("capture_help");
    let result = command(&directory)
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .arg("--help")
        .assert()
        .success();
    let help = String::from_utf8_lossy(&result.get_output().stdout);
    assert!(help.contains("Usage: pyo3_bindgen capture"));
    assert!(help.contains("--allow-partial"));
    assert!(help.contains("--max-capture-bytes"));
    assert!(!help.contains("--call-builders"));
    assert!(!help.contains("--analysis"));
}

#[test]
fn capture_stdout_is_deterministic_wire_valid_and_suppresses_module_streams() {
    let directory = TempDir::create("capture_stdout");
    fs::write(directory.join("sample.py"), "import sys\nprint('PYTHON STDOUT')\nprint('PYTHON STDERR', file=sys.stderr)\ndef answer(value: int = 4) -> int:\n    return value + 1\n").unwrap();
    let args = [
        "-m",
        "sample",
        "--no-traverse-submodules",
        "--allow-partial",
    ];
    let first = command(&directory)
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    let second = command(&directory)
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(first.stdout, second.stdout);
    assert!(!String::from_utf8_lossy(&first.stderr).contains("PYTHON STDERR"));
    let captured = wire(&first.stdout);
    assert_eq!(
        captured["schema"]["modules"][0]["functions"][0]["name"],
        "sample.answer"
    );
    assert_eq!(
        captured["extensions"][EXTENSION]["options"]["allow_partial"],
        true
    );
    assert!(!String::from_utf8_lossy(&first.stdout).contains(directory.path().to_str().unwrap()));
}

#[test]
fn strict_capture_refuses_partial_source_before_file_or_stdout_delivery() {
    let directory = TempDir::create("capture_strict");
    fs::write(
        directory.join("lossy.py"),
        "async def deferred() -> int:\n    return 4\n",
    )
    .unwrap();
    let path = directory.join("capture.json");
    fs::write(&path, b"retained\n").unwrap();
    let file = command(&directory)
        .args(["-m", "lossy", "--no-traverse-submodules", "-o"])
        .arg(&path)
        .assert()
        .code(1);
    assert_eq!((file.get_output().stdout).len(), 0);
    let error = String::from_utf8_lossy(&file.get_output().stderr);
    assert!(error.contains("ERROR[capture_incomplete]"), "{error}");
    assert!(error.contains("representation_complete=false"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"retained\n");
    let stdout = command(&directory)
        .args(["-m", "lossy", "--no-traverse-submodules"])
        .assert()
        .code(1);
    assert_eq!((stdout.get_output().stdout).len(), 0);
    let partial = command(&directory)
        .args(["-m", "lossy", "--no-traverse-submodules", "--allow-partial"])
        .assert()
        .success();
    let partial = wire(&partial.get_output().stdout);
    let assessment = &partial["extensions"][EXTENSION]["assessment"];
    assert_eq!(assessment["complete"], false);
    assert!(
        assessment["representation"]["losses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|loss| loss["reason"] == "async_semantics")
    );
}

#[test]
fn capture_byte_limit_is_inclusive_and_never_replaces_on_rejection() {
    let directory = TempDir::create("capture_limit");
    fs::write(directory.join("empty.py"), "").unwrap();
    let initial = command(&directory)
        .args(["-m", "empty", "--no-traverse-submodules"])
        .assert()
        .success();
    let bytes = &initial.get_output().stdout;
    assert_eq!(
        wire(bytes)["extensions"][EXTENSION]["assessment"]["complete"],
        true
    );
    let exact = command(&directory)
        .args([
            "-m",
            "empty",
            "--no-traverse-submodules",
            "--max-capture-bytes",
        ])
        .arg(bytes.len().to_string())
        .assert()
        .success();
    assert_eq!(&exact.get_output().stdout, bytes);
    let path = directory.join("retained.json");
    for maximum in [0, bytes.len() - 1] {
        fs::write(&path, b"retained").unwrap();
        let result = command(&directory)
            .args([
                "-m",
                "empty",
                "--no-traverse-submodules",
                "--max-capture-bytes",
            ])
            .arg(maximum.to_string())
            .arg("-o")
            .arg(&path)
            .assert()
            .code(1);
        assert_eq!((result.get_output().stdout).len(), 0);
        assert!(
            String::from_utf8_lossy(&result.get_output().stderr)
                .contains("ERROR[capture_byte_limit_exceeded]")
        );
        assert_eq!(fs::read(&path).unwrap(), b"retained");
    }
}

#[test]
fn capture_file_checks_and_conditional_writes_keep_exact_bytes() {
    let directory = TempDir::create("capture_delivery");
    fs::write(directory.join("empty.py"), "").unwrap();
    let path = directory.join("capture.json");
    let initial = command(&directory)
        .args(["-m", "empty", "-o"])
        .arg(&path)
        .assert()
        .code(file_exit());
    assert_eq!((initial.get_output().stdout).len(), 0);
    let bytes = fs::read(&path).unwrap();
    wire(&bytes);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(time::UNIX_EPOCH + Duration::from_secs(10)))
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    }
    let before = fs::metadata(&path).unwrap();
    command(&directory)
        .args(["-m", "empty", "-o"])
        .arg(&path)
        .arg("--check")
        .assert()
        .success();
    command(&directory)
        .args(["-m", "empty", "-o"])
        .arg(&path)
        .arg("--write-if-changed")
        .assert()
        .code(file_exit());
    let after = fs::metadata(&path).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!((before.ino(), before.mode()), (after.ino(), after.mode()));
    }
    fs::write(&path, b"drifted").unwrap();
    let drift = command(&directory)
        .args(["-m", "empty", "-o"])
        .arg(&path)
        .arg("--check")
        .assert()
        .code(1);
    assert!(
        String::from_utf8_lossy(&drift.get_output().stderr).contains("ERROR[output_check_failed]")
    );
    assert_eq!(fs::read(&path).unwrap(), b"drifted");
    command(&directory)
        .args(["-m", "empty", "-o"])
        .arg(&path)
        .arg("--write-if-changed")
        .assert()
        .code(file_exit());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn metadata_and_acquisition_controls_are_explicit_and_canonical() {
    let directory = TempDir::create("capture_options");
    fs::write(directory.join("sample.py"), "\"\"\"module docs\"\"\"\ndef hidden() -> int:\n    return 1\ndef _visible() -> int:\n    return 2\n").unwrap();
    let result = command(&directory)
        .args([
            "-m",
            "sample",
            "--allow-partial",
            "--no-traverse-submodules",
            "--include-private",
            "--blocklist-name",
            "hidden",
            "--no-docstrings",
            "--distribution",
            "PYO3_BINDGEN_Missing.Distribution",
            "--distribution",
            "pyo3-bindgen-missing-distribution",
            "--provenance",
            "z=last=value",
            "--provenance",
            "a=",
        ])
        .assert()
        .success();
    let value = wire(&result.get_output().stdout);
    let manifest = &value["extensions"][EXTENSION];
    assert_eq!(
        manifest["packages"],
        json!([{"distribution":"pyo3-bindgen-missing-distribution", "version":null}])
    );
    assert_eq!(manifest["provenance"], json!({"a":"", "z":"last=value"}));
    assert_eq!(manifest["options"]["acquisition"]["include_private"], true);
    assert_eq!(manifest["options"]["acquisition"]["generate_docs"], false);
    let names: Vec<_> = value["schema"]["modules"][0]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"sample._visible"));
    assert!(!names.contains(&"sample.hidden"));
    assert!(!String::from_utf8_lossy(&result.get_output().stdout).contains("module docs"));
}

#[test]
fn invalid_arguments_and_metadata_fail_before_python_or_output_effects() {
    let directory = TempDir::create("capture_invalid");
    let path = directory.join("must-not-exist");
    for extra in [
        vec!["--check"],
        vec!["--write-if-changed"],
        vec!["--ir", "input.json"],
        vec!["--analysis", "analysis.json"],
        vec!["--call-builders"],
        vec!["--distribution", "bad/name"],
        vec!["--provenance", "missing-equals"],
        vec!["--provenance", "=empty-key"],
        vec!["--provenance", "x=1", "--provenance", "x=2"],
        vec!["--max-capture-bytes", "-1"],
    ] {
        let result = command(&directory)
            .env("PYTHONHOME", &path)
            .args(["-m", "anything"])
            .args(extra)
            .assert()
            .code(2);
        assert_eq!((result.get_output().stdout).len(), 0);
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("ERROR[invalid_arguments]"), "{stderr}");
    }
    let long_name = "x".repeat(4097);
    command(&directory)
        .env("PYTHONHOME", &path)
        .args(["-m", &long_name])
        .assert()
        .code(2);
    let mut many = command(&directory);
    many.env("PYTHONHOME", &path)
        .arg("-m")
        .args(vec!["anything"; 257]);
    many.assert().code(2);
    assert!(!path.exists());
}

#[cfg(unix)]
#[test]
fn unsafe_capture_path_is_rejected_before_python_startup() {
    let directory = TempDir::create("capture_symlink");
    let target = directory.join("target.json");
    let output = directory.join("capture.json");
    fs::write(&target, b"retained").unwrap();
    unix::fs::symlink(&target, &output).unwrap();
    let result = command(&directory)
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .args(["-m", "anything", "-o"])
        .arg(&output)
        .assert()
        .code(1);
    assert_eq!((result.get_output().stdout).len(), 0);
    assert!(
        String::from_utf8_lossy(&result.get_output().stderr)
            .contains("ERROR[unsafe_artifact_path]")
    );
    assert_eq!(fs::read(target).unwrap(), b"retained");
}

#[test]
fn captured_schema_replays_when_python_startup_would_fail() {
    let directory = TempDir::create("capture_replay");
    fs::write(
        directory.join("sample.py"),
        "def answer(value: int = 4) -> int:\n    return value + 1\n",
    )
    .unwrap();
    let result = command(&directory)
        .args([
            "-m",
            "sample",
            "--no-traverse-submodules",
            "--allow-partial",
        ])
        .assert()
        .success();
    let path = directory.join("capture.json");
    fs::write(&path, &result.get_output().stdout).unwrap();
    let replay = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .timeout(Duration::from_secs(30))
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .env_remove("RUST_LOG")
        .args(["--ir"])
        .arg(&path)
        .arg("--call-builders")
        .assert()
        .success();
    let rust = String::from_utf8_lossy(&replay.get_output().stdout);
    assert!(rust.contains("pub fn answer(") || rust.contains("pub fn answer<'py>("));
    assert!(rust.contains("answer_builder"));
}

#[test]
fn historical_capture_reports_producer_loss_separately_from_ir_generation() {
    let directory = TempDir::create("capture_historical");
    let input = directory.join("capture.json");
    let report = directory.join("report.json");
    // Frozen public capture output; future producers must not rewrite this compatibility input.
    fs::write(&input, include_bytes!("fixtures/historical_capture.json")).unwrap();
    let result = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .timeout(Duration::from_secs(30))
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .env_remove("RUST_LOG")
        .arg("--ir")
        .arg(&input)
        .arg("--report")
        .arg(&report)
        .assert()
        .code(file_exit());
    assert_ne!((result.get_output().stdout).len(), 0);
    let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
    assert_eq!(report["complete"], true);
    assert!(report["python"].is_null());
    let diagnostics = report["diagnostics"].as_array().unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["code"] == "capture_manifest")
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic["code"] == "capture_representation_loss")
    );
    assert!(
        !diagnostics
            .iter()
            .any(|diagnostic| diagnostic["code"] == "capture_source_incomplete")
    );
}

fn replay_command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .args(["--ir", "capture.json", "--report", "report.json"]);
    command
}

fn historical_document() -> Value {
    serde_json::from_slice(include_bytes!("fixtures/historical_capture.json")).unwrap()
}

fn save_document(directory: &TempDir, value: &Value) {
    fs::write(
        directory.join("capture.json"),
        serde_json::to_vec(value).unwrap(),
    )
    .unwrap();
}

fn replay_report(directory: &TempDir) -> Value {
    serde_json::from_slice(&fs::read(directory.join("report.json")).unwrap()).unwrap()
}

fn has_diagnostic(report: &Value, code: &str) -> bool {
    report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|diagnostic| diagnostic["code"] == code)
}

#[test]
fn replay_metadata_warnings_are_advisory_in_plain_and_analysis_paths() {
    let directory = TempDir::create("capture_advisory");
    let mut expected_rust = None;
    for analysis in [false, true] {
        for (replacement, expected) in [
            (None, "capture_source_incomplete"),
            (
                Some(json!({"invalid":"PRIVATE_METADATA"})),
                "capture_manifest_invalid",
            ),
            (Some(Value::Null), "capture_schema_mismatch"),
        ] {
            let mut document = historical_document();
            let manifest = &mut document["extensions"][EXTENSION];
            manifest["assessment"]["discovery"] = json!({"complete":false,"observations":[{
                "code":"capture_unknown_diagnostic","path":"PRIVATE_METADATA","owner":null,"occurrences":7
            }]});
            manifest["provenance"] = json!({"private":"PRIVATE_METADATA"});
            // Acquisition options are historical facts, not the replay configuration.
            manifest["options"]["acquisition"]["generate_functions"] = false.into();
            if let Some(replacement) = replacement {
                if replacement.is_null() {
                    manifest["schema"]["sha256"] = json!("0".repeat(64));
                } else {
                    *manifest = replacement;
                }
            }
            save_document(&directory, &document);
            let mut command = replay_command(&directory);
            if analysis {
                command.args(["--analysis", "analysis.json"]);
            }
            let result = command.assert().code(file_exit());
            let output = result.get_output();
            let rust = String::from_utf8_lossy(&output.stdout);
            assert!(rust.contains("pub fn blend(") || rust.contains("pub fn blend<'py>("));
            assert!(!rust.contains("PRIVATE_METADATA"));
            if let Some(expected) = &expected_rust {
                assert_eq!(&output.stdout, expected);
            } else {
                expected_rust = Some(output.stdout.clone());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(expected), "{stderr}");
            assert!(!stderr.contains("PRIVATE_METADATA"));
            assert!(!stderr.contains("capture manifest recognized"));
            let report = replay_report(&directory);
            assert_eq!(report["complete"], true);
            assert!(report["python"].is_null());
            assert!(has_diagnostic(&report, expected));
            assert_eq!(
                has_diagnostic(&report, "capture_manifest"),
                expected == "capture_source_incomplete"
            );
            assert_eq!(
                has_diagnostic(&report, "capture_representation_loss"),
                expected == "capture_source_incomplete"
            );
            assert!(!report.to_string().contains("PRIVATE_METADATA"));
        }
    }
    // An explicit subscriber filter remains authoritative.
    replay_command(&directory)
        .env("RUST_LOG", "off")
        .assert()
        .code(file_exit())
        .stderr("");
}

#[test]
fn replay_warning_policy_precedes_rust_and_analysis_delivery() {
    let directory = TempDir::create("capture_warning_policy");
    save_document(&directory, &historical_document());
    for mode in [
        vec![],
        vec!["--analysis", "analysis.json"],
        vec!["--precision-budget", "100"],
    ] {
        let mut combined = vec!["warning_policy", "warning_budget_exceeded"];
        if mode.is_empty() {
            combined.push("output_drift");
        }
        for (flags, expected_codes) in [
            (vec!["--deny-warnings"], vec!["warning_policy"]),
            (vec!["--warning-budget=0"], vec!["warning_budget_exceeded"]),
            (
                vec!["--check", "--deny-warnings", "--warning-budget=0"],
                combined,
            ),
        ] {
            fs::write(directory.join("bindings.rs"), "retained Rust").unwrap();
            fs::write(directory.join("analysis.json"), "retained analysis").unwrap();
            let result = replay_command(&directory)
                .args(["-o", "bindings.rs"])
                .args(flags)
                .args(&mode)
                .assert()
                .code(if cfg!(unix) { 1 } else { 3 });
            assert_eq!(result.get_output().stdout, b"");
            assert!(
                String::from_utf8_lossy(&result.get_output().stderr)
                    .contains("ERROR[warning_policy_failed]")
            );

            assert_eq!(
                fs::read_to_string(directory.join("bindings.rs")).unwrap(),
                "retained Rust"
            );
            assert_eq!(
                fs::read_to_string(directory.join("analysis.json")).unwrap(),
                "retained analysis"
            );
            let report = replay_report(&directory);
            let policy_codes = report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|diagnostic| diagnostic["code"].as_str())
                .filter(|code| {
                    matches!(
                        *code,
                        "warning_policy" | "warning_budget_exceeded" | "output_drift"
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(policy_codes, expected_codes);
            assert!(has_diagnostic(&report, "capture_manifest"));
            assert!(has_diagnostic(&report, "capture_representation_loss"));
            assert_eq!(report["outputs"], json!([]));
        }
    }
}

#[test]
fn replay_generation_and_precision_failures_retain_capture_diagnostics() {
    let directory = TempDir::create("capture_failure_report");
    for analysis in [false, true] {
        let mut document = historical_document();
        document["schema"]["modules"][0]["name"] = "".into();
        save_document(&directory, &document);
        let mut command = replay_command(&directory);
        if analysis {
            command.args(["--analysis", "analysis.json"]);
        }
        let result = command.assert().code(if cfg!(unix) { 1 } else { 3 });
        assert_eq!((result.get_output().stdout).len(), 0);
        let report = replay_report(&directory);
        assert_eq!(report["complete"], false);
        assert!(has_diagnostic(&report, "generation_failed"));
        assert!(has_diagnostic(&report, "capture_schema_mismatch"));
        assert!(!has_diagnostic(&report, "capture_manifest"));
        assert_eq!(report["outputs"], json!([]));
    }
    save_document(&directory, &historical_document());
    for analysis in [false, true] {
        let mut command = replay_command(&directory);
        command.args([
            "--precision-budget",
            "0",
            "--precision-reason",
            "explicit_any",
        ]);
        if analysis {
            command.args(["--analysis", "analysis.json"]);
        }
        let result = command.assert().code(if cfg!(unix) { 1 } else { 3 });
        assert_eq!((result.get_output().stdout).len(), 0);
        let report = replay_report(&directory);
        assert!(has_diagnostic(&report, "precision_limit_exceeded"));
        assert!(has_diagnostic(&report, "capture_manifest"));
        assert!(has_diagnostic(&report, "capture_representation_loss"));
        assert_eq!(report["outputs"], json!([]));
        assert!(!directory.join("analysis.json").exists());
    }
}

#[test]
fn replay_metadata_preserves_analysis_data_and_existing_transport_identity() {
    let directory = TempDir::create("capture_analysis_identity");
    let mut document = historical_document();
    let mut previous = None;
    for with_metadata in [true, false] {
        if !with_metadata {
            document["extensions"] = json!({"unrelated":{"private":"PRIVATE_METADATA"}});
        }
        save_document(&directory, &document);
        let result = replay_command(&directory)
            .args(["--analysis", "analysis.json"])
            .assert()
            .code(file_exit());
        let bytes = fs::read(directory.join("analysis.json")).unwrap();
        let mut analysis: Value = serde_json::from_slice(&bytes).unwrap();
        let operation = analysis
            .as_object_mut()
            .unwrap()
            .remove("operation_id")
            .unwrap();
        let report = replay_report(&directory);
        assert_eq!(report["operation_id"], operation);
        assert_eq!(has_diagnostic(&report, "capture_manifest"), with_metadata);
        if let Some((previous_operation, previous_analysis, previous_rust)) = &previous {
            // The existing raw input digest covers all envelope bytes, including extensions.
            assert_ne!(&operation, previous_operation);
            assert_eq!(&analysis, previous_analysis);
            assert_eq!(&result.get_output().stdout, previous_rust);
        } else {
            previous = Some((operation, analysis, result.get_output().stdout.clone()));
        }
        replay_command(&directory)
            .args(["--analysis", "analysis.json"])
            .env("RUST_LOG", "pyo3_bindgen_cli::capture_replay=info")
            .assert()
            .code(file_exit());
        assert_eq!(fs::read(directory.join("analysis.json")).unwrap(), bytes);
    }
}

#[test]
fn capture_traces_correlate_delivery_without_rust_identity_or_provenance_payloads() {
    use sha2::{Digest, Sha256};
    let directory = TempDir::create("capture_trace");
    fs::write(directory.join("empty.py"), "").unwrap();
    let result = command(&directory)
        .env("RUST_LOG", "pyo3_bindgen_cli=info,pyo3_bindgen_engine=info")
        .args([
            "-m",
            "empty",
            "--provenance",
            "private=NEVER_LOG_THIS_VALUE",
        ])
        .assert()
        .success();
    let output = result.get_output();
    wire(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let hash = format!("{:x}", Sha256::digest(&output.stdout));
    assert!(stderr.contains(&hash));
    assert_eq!(stderr.matches("CLI capture completed").count(), 1);
    assert!(!stderr.contains("CLI capture failed"));
    assert!(!stderr.contains("generation completed"));
    assert!(!stderr.contains("NEVER_LOG_THIS_VALUE"));
    assert!(!stderr.contains("op:"));
    fs::write(
        directory.join("lossy.py"),
        "async def deferred() -> int:\n    return 1\n",
    )
    .unwrap();
    let failure = command(&directory)
        .env("RUST_LOG", "pyo3_bindgen_cli=info,pyo3_bindgen_engine=info")
        .args(["-m", "lossy", "--no-traverse-submodules"])
        .assert()
        .code(1);
    let stderr = String::from_utf8_lossy(&failure.get_output().stderr);
    assert_eq!(stderr.matches("CLI capture failed").count(), 1);
    assert!(stderr.contains("capture_incomplete"));
    assert!(!stderr.contains("CLI capture completed"));
    assert!(!stderr.contains("generation_failed"));
    assert!(!stderr.contains("generation completed"));
    assert_eq!((failure.get_output().stdout).len(), 0);
}

#[cfg(unix)]
#[test]
fn capture_holds_the_output_lock_before_startup_and_revalidates_after_python() {
    let directory = TempDir::create("capture_lock");
    let path = directory.join("capture.json");
    fs::write(&path, b"retained").unwrap();
    let owner = Request::new(None, Some(path.clone()), None, false)
        .start()
        .unwrap();
    let locked = command(&directory)
        .env("PYTHONHOME", directory.join("unavailable-python"))
        .args(["-m", "anything", "-o"])
        .arg(&path)
        .assert()
        .code(1);
    assert!(
        String::from_utf8_lossy(&locked.get_output().stderr)
            .contains("ERROR[artifact_lock_failed]")
    );
    assert_eq!(fs::read(&path).unwrap(), b"retained");
    drop(owner);
    fs::write(directory.join("victim.json"), b"victim").unwrap();
    fs::write(directory.join("mutator.py"), "import os as _os\n_os.unlink('capture.json')\n_os.symlink('victim.json', 'capture.json')\n").unwrap();
    let changed = command(&directory)
        .args([
            "-m",
            "mutator",
            "--allow-partial",
            "--no-traverse-submodules",
            "-o",
        ])
        .arg(&path)
        .assert()
        .code(1);
    assert!(
        String::from_utf8_lossy(&changed.get_output().stderr)
            .contains("ERROR[artifact_revalidation_failed]")
    );
    assert_eq!((changed.get_output().stdout).len(), 0);
    assert_eq!(fs::read(directory.join("victim.json")).unwrap(), b"victim");
}

#[cfg(target_os = "linux")]
#[test]
fn capture_stdout_io_failure_returns_partial_publication() {
    use owned_temp::SpawnOwned;
    let directory = TempDir::create("capture_stdout_failure");
    fs::write(directory.join("empty.py"), "").unwrap();
    // The fixed shell wrapper replaces itself with the CLI. The owned-child deadline
    // still controls that direct child, while stdout reaches the real failing device.
    let output = Command::new("sh")
        .args([
            "-c",
            "exec \"$1\" capture -m empty > /dev/full",
            "capture-stdout-test",
        ])
        .arg(assert_cmd::cargo::cargo_bin!("pyo3_bindgen"))
        .current_dir(&directory)
        .env("PYTHONPATH", directory.path())
        .env_remove("PYTHONHOME")
        .env_remove("RUST_LOG")
        .spawn_owned(&directory)
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("ERROR[output_publication_uncertain]")
    );
}
