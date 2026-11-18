#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::assert::Assert;
use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use pyo3_bindgen::environment;
use serde_json::Value;
#[cfg(unix)]
use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::io;
#[cfg(target_os = "linux")]
use std::process::Command;
use std::time::{Duration, Instant};

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    let captures = directory.join("captures");
    fs::create_dir_all(&captures).unwrap();
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(20))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONSTARTUP")
        .env("PYTHONPATH", directory.path())
        .env("TMPDIR", &captures)
        .env("TMP", &captures)
        .env("TEMP", &captures)
        .arg("doctor");
    command
}

fn json(result: &Assert) -> Value {
    let output = result.get_output();
    assert_eq!(output.stdout.last(), Some(&b'\n'));
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    let schema: Value = serde_json::from_str(include_str!("../../../schemas/doctor.json")).unwrap();
    jsonschema::validator_for(&schema)
        .unwrap()
        .validate(&document)
        .unwrap();
    document
}

fn has_code(document: &Value, code: &str) -> bool {
    document["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["code"] == code)
}

fn captures_removed(directory: &TempDir) {
    assert_eq!(fs::read_dir(directory.join("captures")).unwrap().count(), 0);
}

#[test]
fn requested_imports_report_runtime_paths_and_keep_module_output_in_captures() {
    let directory = TempDir::create("doctor_import");
    fs::write(
        directory.join("doctor_sample.py"),
        "import sys\nprint('module stdout')\nprint('module stderr', file=sys.stderr)\n",
    )
    .unwrap();
    let result = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env("PYTHONPATH", directory.path())
        .args(["doctor", "--json", "--module-name", "doctor_sample"])
        .assert()
        .success();
    let document = json(&result);
    assert_eq!(document["status"], "ok");
    assert_eq!(document["linked_runtime"]["initialized"], false);
    assert_eq!(document["inspection"]["status"], "completed");
    assert_eq!(
        document["inspection"]["runtime"]["implementation"],
        "cpython"
    );
    assert!(
        document["inspection"]["runtime"]["sys_path"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path["value"] == directory.path().to_str().unwrap())
    );
    assert_eq!(
        document["inspection"]["modules"][0]["name"],
        "doctor_sample"
    );
    assert_eq!(document["inspection"]["modules"][0]["status"], "ok");
    assert_eq!(document["inspection"]["stdout"]["value"], "module stdout\n");
    assert_eq!(document["inspection"]["stderr"]["value"], "module stderr\n");
    assert!(!directory.join("__pycache__").exists());
}

#[test]
fn default_doctor_reports_linked_facts_without_starting_python() {
    let directory = TempDir::create("doctor_default");
    let result = cargo_bin_cmd!("pyo3_bindgen")
        .current_dir(&directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env("PATH", "")
        .env("PYO3_PYTHON", directory.join("missing-build-selection"))
        .env("PYTHONHOME", directory.join("missing-python-home"))
        .args(["doctor", "--json"])
        .assert()
        .success();
    let document = json(&result);
    assert_eq!(document["kind"], "pyo3_bindgen.doctor");
    assert_eq!(document["status"], "ok");
    assert_eq!(document["inspection"]["status"], "not_requested");
    assert_eq!(document["linked_runtime"]["initialized"], false);
    assert!(
        document["linked_runtime"]["version"]
            .as_str()
            .unwrap()
            .starts_with("3.")
    );
    assert_eq!(
        document["build"]["generator_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(document["build"]["pyo3_version"], "0.30.1");
    assert!(
        document["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["code"] == "path_python_missing")
    );
}

#[test]
fn default_inspection_neither_runs_startup_hooks_nor_executes_path_candidates() {
    let directory = TempDir::create("doctor_no_execution");
    fs::write(
        directory.join("sitecustomize.py"),
        "from pathlib import Path\nPath('startup-ran').write_text('yes')\n",
    )
    .unwrap();
    #[cfg(windows)]
    let executable = directory.join("python.exe");
    #[cfg(not(windows))]
    let executable = directory.join("python");
    fs::write(
        &executable,
        "#!/bin/sh\nprintf ran > candidate-ran\nexit 97\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let result = command(&directory)
        .env("PATH", directory.path())
        .env("PYO3_PYTHON", &executable)
        .arg("--json")
        .assert()
        .success();
    let document = json(&result);
    assert!(!has_code(&document, "path_python_missing"));
    assert!(has_code(&document, "python_selection_ignored"));
    assert!(
        document["path_python"]
            .as_array()
            .unwrap()
            .iter()
            .any(|candidate| candidate["path"]["value"] == executable.to_str().unwrap())
    );
    assert!(!directory.join("candidate-ran").exists());
    assert!(!directory.join("startup-ran").exists());
    assert!(!directory.join("__pycache__").exists());
    assert_eq!(document["inspection"]["runtime"], Value::Null);
    captures_removed(&directory);
}

#[test]
fn initialization_is_explicit_and_runs_the_embedded_interpreter() {
    let directory = TempDir::create("doctor_initialize");
    fs::write(
        directory.join("sitecustomize.py"),
        "from pathlib import Path\nPath('startup-ran').write_text('yes')\n",
    )
    .unwrap();
    let result = command(&directory)
        .args(["--json", "--initialize"])
        .assert()
        .success();
    let document = json(&result);
    assert_eq!(document["linked_runtime"]["initialized"], false);
    assert_eq!(document["inspection"]["status"], "completed");
    assert_eq!(document["inspection"]["modules"], serde_json::json!([]));
    assert_eq!(document["inspection"]["exit_code"], 0);
    assert_eq!(
        document["inspection"]["runtime"]["version"],
        document["linked_runtime"]["version"]
    );
    assert_eq!(
        fs::read_to_string(directory.join("startup-ran")).unwrap(),
        "yes"
    );
    assert!(!directory.join("__pycache__").exists());
    captures_removed(&directory);
}

#[test]
fn failed_import_does_not_skip_later_requests_or_lose_order() {
    let directory = TempDir::create("doctor_failed_import");
    fs::write(
        directory.join("doctor_bad.py"),
        "raise RuntimeError('specific import failure')\n",
    )
    .unwrap();
    let result = command(&directory)
        .args([
            "--json",
            "--module-name",
            "doctor_bad",
            "--module-name",
            "sys",
            "--module-name",
            "pyo3_bindgen_doctor_missing_module_714",
        ])
        .assert()
        .code(1);
    let document = json(&result);
    assert_eq!(document["status"], "error");
    assert_eq!(document["inspection"]["status"], "failed");
    let modules = document["inspection"]["modules"].as_array().unwrap();
    assert_eq!(
        modules
            .iter()
            .map(|module| module["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "doctor_bad",
            "sys",
            "pyo3_bindgen_doctor_missing_module_714"
        ]
    );
    assert_eq!(modules[0]["status"], "error");
    assert!(
        modules[0]["error"]
            .as_str()
            .unwrap()
            .contains("specific import failure")
    );
    assert_eq!(modules[1]["status"], "ok");
    assert_eq!(modules[2]["status"], "error");
    assert!(
        modules[2]["error"]
            .as_str()
            .unwrap()
            .contains("ModuleNotFoundError")
    );
    assert!(has_code(&document, "module_import_failed"));
    captures_removed(&directory);
}

#[test]
fn fatal_startup_and_early_success_exit_cannot_be_reported_as_success() {
    let directory = TempDir::create("doctor_fatal_startup");
    let result = command(&directory)
        .env("PYTHONHOME", directory.join("missing-home"))
        .args(["--json", "--initialize"])
        .assert()
        .code(1);
    let document = json(&result);
    assert!(has_code(&document, "probe_exit_failed"));
    assert_eq!(document["inspection"]["runtime"], Value::Null);
    assert_ne!(
        (document["inspection"]["stderr"]["value"].as_str().unwrap()).len(),
        0
    );
    captures_removed(&directory);

    fs::write(directory.join("doctor_exit.py"), "import os\nos._exit(0)\n").unwrap();
    let result = command(&directory)
        .args(["--json", "--module-name", "doctor_exit"])
        .assert()
        .code(1);
    let document = json(&result);
    assert!(has_code(&document, "probe_protocol_failed"));
    assert_eq!(
        document["inspection"]["modules"][0]["status"],
        "unavailable"
    );
    captures_removed(&directory);
}

#[test]
fn timeout_reaps_the_direct_probe_and_removes_captures() {
    let directory = TempDir::create("doctor_timeout");
    fs::write(directory.join("doctor_slow.py"), "import os, time\nfrom pathlib import Path\nPath('probe-pid').write_text(str(os.getpid()))\nprint('before wait', flush=True)\ntime.sleep(60)\n").unwrap();
    let started = Instant::now();
    let result = command(&directory)
        .args([
            "--json",
            "--module-name",
            "doctor_slow",
            "--timeout-seconds",
            "1",
        ])
        .assert()
        .code(1);
    assert!(started.elapsed() < Duration::from_secs(15));
    let document = json(&result);
    assert!(has_code(&document, "probe_timeout"));
    assert_eq!(document["inspection"]["stdout"]["value"], "before wait\n");
    #[cfg(unix)]
    {
        let pid: libc::pid_t = fs::read_to_string(directory.join("probe-pid"))
            .unwrap()
            .parse()
            .unwrap();
        // Signal zero observes liveness only. The marker comes from this test's direct probe.
        // SAFETY: The direct probe wrote its own PID to this test's private marker. `kill` does
        // not dereference pointers, and signal zero only checks whether that PID still exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }
    captures_removed(&directory);
}

#[test]
fn output_limit_rejects_both_streams_without_spilling_to_disk() {
    let directory = TempDir::create("doctor_noisy");
    // A slow child is caught while alive; a fast child writes far past the limit and exits.
    // The doctor can kill a fast child while its exit path writes a coverage profile, and one
    // truncated profile fails the whole `cargo llvm-cov` merge, so those write none.
    for (descriptor, body, exits) in [
        (
            1,
            "os.write(1, b'x' * (1024 * 1024 + 32))\ntime.sleep(60)",
            false,
        ),
        (
            2,
            "os.write(2, b'x' * (1024 * 1024 + 32))\ntime.sleep(60)",
            false,
        ),
        (1, "os.write(1, b'x' * (64 * 1024 * 1024))", true),
        (2, "os.write(2, b'x' * (64 * 1024 * 1024))", true),
    ] {
        fs::write(
            directory.join("doctor_noisy.py"),
            format!("import os, time\n{body}\n"),
        )
        .unwrap();
        let mut command = command(&directory);
        if exits {
            command.env("LLVM_PROFILE_FILE", "/dev/null");
        }
        let result = command
            .args([
                "--json",
                "--module-name",
                "doctor_noisy",
                "--timeout-seconds",
                "5",
            ])
            .assert()
            .code(1);
        let document = json(&result);
        let limits = document["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["code"] == "probe_output_limit")
            .count();
        assert_eq!(limits, 1, "fd {descriptor}");
        assert!(!has_code(&document, "probe_timeout"));
        assert_eq!(document["inspection"]["status"], "failed");
        let stream = ["stdout", "stderr"][descriptor - 1];
        assert_eq!(document["inspection"][stream], Value::Null);
        captures_removed(&directory);
    }
    fs::write(
        directory.join("doctor_noisy.py"),
        "import os\nos.write(2, b'x' * (1024 * 1024))\n",
    )
    .unwrap();
    let result = command(&directory)
        .args(["--json", "--module-name", "doctor_noisy"])
        .assert()
        .success();
    let document = json(&result);
    assert_eq!(
        document["inspection"]["stderr"]["value"]
            .as_str()
            .unwrap()
            .len(),
        1024 * 1024
    );
    captures_removed(&directory);
}

#[cfg(unix)]
#[test]
fn descendants_holding_inherited_streams_fail_after_the_drain_grace() {
    let directory = TempDir::create("doctor_descendant");
    fs::write(
        directory.join("doctor_daemon.py"),
        "import subprocess\nfrom pathlib import Path\nprint('before spawn', flush=True)\nchild = subprocess.Popen(['sleep', '60'])\nPath('descendant-pid').write_text(str(child.pid))\n",
    )
    .unwrap();
    let started = Instant::now();
    let result = command(&directory)
        .args(["--json", "--module-name", "doctor_daemon"])
        .assert()
        .code(1);
    let elapsed = started.elapsed();
    let pid: libc::pid_t = fs::read_to_string(directory.join("descendant-pid"))
        .unwrap()
        .parse()
        .unwrap();
    // The marker names the descendant this test's module started; the parent leaves it alone.
    // SAFETY: The test module wrote the PID returned for its `sleep` child to the private marker.
    // `kill` does not dereference pointers, and SIGKILL is sent only to that fixture child.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    let document = json(&result);
    assert!(has_code(&document, "probe_io_failed"));
    assert!(!has_code(&document, "probe_timeout"));
    assert_eq!(document["inspection"]["status"], "failed");
    assert_eq!(document["inspection"]["exit_code"], 0);
    assert_eq!(
        document["inspection"]["modules"][0]["status"],
        "unavailable"
    );
    assert!(
        document["inspection"]["stdout"]["value"]
            .as_str()
            .unwrap()
            .starts_with("before spawn\n")
    );
    captures_removed(&directory);
}

#[test]
fn private_probe_mode_without_its_parent_still_stops_at_the_deadline() {
    let directory = TempDir::create("doctor_unparented");
    fs::write(
        directory.join("doctor_stall.py"),
        "import time\ntime.sleep(60)\n",
    )
    .unwrap();
    let started = Instant::now();
    let result = command(&directory)
        .args([
            "--__probe",
            "--module-name",
            "doctor_stall",
            "--timeout-seconds",
            "1",
        ])
        .assert()
        .code(1);
    let elapsed = started.elapsed();
    // The unparented probe stops one second after its own deadline.
    assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    assert!(!String::from_utf8_lossy(&result.get_output().stdout).contains("PYO3_BINDGEN_DOCTOR"));
    captures_removed(&directory);
}

#[test]
fn feature_requirements_use_effective_engine_features() {
    let directory = TempDir::create("doctor_features");
    let info = environment::build_info();
    for feature in ["numpy", "num-complex"] {
        let enabled = info.effective_features().contains(&feature);
        let result = command(&directory)
            .args(["--json", "--require-feature", feature])
            .assert()
            .code(i32::from(!enabled));
        let document = json(&result);
        assert_eq!(has_code(&document, "feature_missing"), !enabled);
        assert_eq!(
            document["build"]["effective_features"],
            serde_json::json!(info.effective_features())
        );
        assert_eq!(document["inspection"]["status"], "not_requested");
    }
}

#[test]
fn usage_validation_precedes_startup_and_help_keeps_the_private_protocol_hidden() {
    let directory = TempDir::create("doctor_usage");
    let oversized = "é".repeat(2049);
    for arguments in [
        vec!["--timeout-seconds", "0"],
        vec!["--timeout-seconds", "301"],
        vec!["--timeout-seconds", "-1"],
        vec!["--require-feature", "missing"],
        vec!["--module-name", ""],
        vec!["--module-name", &oversized],
        vec!["--ir", "schema.json"],
    ] {
        let result = command(&directory)
            .env("PYTHONHOME", directory.join("bad-home"))
            .arg("--initialize")
            .args(arguments)
            .assert()
            .code(2);
        assert_eq!((result.get_output().stdout).len(), 0);
        assert!(
            String::from_utf8_lossy(&result.get_output().stderr)
                .contains("ERROR[invalid_arguments]")
        );
    }
    let mut many = command(&directory);
    for _ in 0..33 {
        many.args(["--module-name", "sys"]);
    }
    many.assert().code(2);
    for argument in ["--help", "--version"] {
        let result = command(&directory)
            .env("PYTHONHOME", directory.join("bad-home"))
            .arg(argument)
            .assert()
            .success();
        let stdout = String::from_utf8_lossy(&result.get_output().stdout);
        assert!(stdout.contains("pyo3_bindgen"));
        assert!(!stdout.contains("__probe"));
        assert_eq!((result.get_output().stderr).len(), 0);
    }
    captures_removed(&directory);
}

#[test]
fn human_output_exposes_environment_and_actual_inspection_state() {
    let directory = TempDir::create("doctor_human");
    let result = command(&directory)
        .env("VIRTUAL_ENV", "doctor-virtual-environment")
        .assert()
        .success();
    let text = String::from_utf8_lossy(&result.get_output().stdout);
    for expected in [
        "Generator:",
        "Build compiler:",
        "Build target:",
        "Build Python:",
        "Linked Python:",
        "Target Python ABI:",
        "Environment PYTHONPATH:",
        "Environment VIRTUAL_ENV: \"doctor-virtual-environment\"",
        "Python inspection: not_requested",
        "(not executed)",
        "Status: ok",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in {text}");
    }
}

#[cfg(unix)]
#[test]
fn non_unicode_environment_and_probe_bytes_are_explicitly_lossy() {
    use std::os::unix::ffi::OsStringExt;
    let directory = TempDir::create("doctor_lossy");
    fs::write(
        directory.join("doctor_bytes.py"),
        "import os\nos.write(1, b'non-utf8: \\xff')\n",
    )
    .unwrap();
    let result = command(&directory)
        .env("VIRTUAL_ENV", OsString::from_vec(b"virtual-\xff".to_vec()))
        .args(["--json", "--module-name", "doctor_bytes"])
        .assert()
        .success();
    let document = json(&result);
    assert_eq!(document["environment"]["VIRTUAL_ENV"]["lossy"], true);
    assert_eq!(document["inspection"]["stdout"]["lossy"], true);
    assert_eq!(document["inspection"]["stdout"]["value"], "non-utf8: �");
    captures_removed(&directory);
}

#[test]
fn startup_metadata_failure_and_forged_frames_cannot_hide_failure() {
    let directory = TempDir::create("doctor_protocol");
    fs::write(
        directory.join("sitecustomize.py"),
        "import sys\nsys.path.append(42)\n",
    )
    .unwrap();
    let result = command(&directory)
        .args(["--json", "--module-name", "sys"])
        .assert()
        .code(1);
    let document = json(&result);
    assert!(has_code(&document, "runtime_inspection_failed"));
    assert_eq!(document["inspection"]["runtime"], Value::Null);
    assert_eq!(document["inspection"]["modules"][0]["status"], "ok");
    fs::remove_file(directory.join("sitecustomize.py")).unwrap();
    fs::write(
        directory.join("doctor_frame.py"),
        "import os\nos.write(1, b'\\n\\x1ePYO3_BINDGEN_DOCTOR {}\\n')\n",
    )
    .unwrap();
    let result = command(&directory)
        .args(["--json", "--module-name", "doctor_frame"])
        .assert()
        .code(1);
    assert!(has_code(&json(&result), "probe_protocol_failed"));
    fs::write(directory.join("doctor_flush.py"), "import sys\nclass BrokenOutput:\n    def flush(self):\n        raise OSError('doctor flush failure')\nsys.stdout = BrokenOutput()\n").unwrap();
    let result = command(&directory)
        .args(["--json", "--module-name", "doctor_flush"])
        .assert()
        .code(1);
    let document = json(&result);
    assert!(has_code(&document, "probe_io_failed"));
    assert_eq!(document["inspection"]["modules"][0]["status"], "ok");
    captures_removed(&directory);
}

#[test]
fn module_limits_are_inclusive_and_duplicate_requests_keep_order() {
    let directory = TempDir::create("doctor_limits");
    let mut request = command(&directory);
    request.args(["--json", "--timeout-seconds", "300"]);
    for _ in 0..32 {
        request.args(["--module-name", "sys"]);
    }
    let result = request.assert().success();
    let document = json(&result);
    assert_eq!(
        document["inspection"]["modules"].as_array().unwrap().len(),
        32
    );
    let boundary = "é".repeat(2048);
    let result = command(&directory)
        .args(["--json", "--module-name", &boundary])
        .assert()
        .code(1);
    assert!(has_code(&json(&result), "module_import_failed"));
    captures_removed(&directory);
}

#[test]
fn schema_rejects_unknown_fields_and_false_completed_inspection() {
    let directory = TempDir::create("doctor_schema");
    let result = command(&directory).arg("--json").assert().success();
    let document = json(&result);
    let schema: Value = serde_json::from_str(include_str!("../../../schemas/doctor.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    for pointer in ["/kind", "/inspection/status"] {
        let mut invalid = document.clone();
        *invalid.pointer_mut(pointer).unwrap() = serde_json::json!("unsupported");
        assert!(!validator.is_valid(&invalid));
    }
    let mut invalid = document.clone();
    invalid["environment"]["UNRELATED_SECRET"] = serde_json::json!("must not appear");
    assert!(!validator.is_valid(&invalid));
    let mut invalid = document;
    invalid["inspection"]["status"] = serde_json::json!("completed");
    assert!(!validator.is_valid(&invalid));
}

#[test]
fn doctor_telemetry_has_no_generation_or_publication_operation() {
    let directory = TempDir::create("doctor_trace");
    let result = command(&directory)
        .env("RUST_LOG", "info")
        .arg("--json")
        .assert()
        .success();
    json(&result);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("pyo3_bindgen.cli.doctor"));
    assert!(stderr.contains("doctor completed"));
    assert!(stderr.contains("initialization_requested=false"));
    assert!(stderr.contains("exit_class=0"));
    assert!(!stderr.contains("operation_id"));
    assert!(!stderr.contains("pyo3_bindgen.generation"));
    assert!(!stderr.contains("publication"));
}

#[cfg(target_os = "linux")]
#[test]
fn stdout_delivery_failure_uses_partial_output_exit_and_completion_event() {
    let directory = TempDir::create("doctor_output_failure");
    let output = Command::new(assert_cmd::cargo::cargo_bin!("pyo3_bindgen"))
        .current_dir(directory.path())
        .args(["doctor", "--json"])
        .env("RUST_LOG", "info")
        .stdout(
            fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ERROR[doctor_output_failed]"));
    assert!(stderr.contains("doctor completed"));
    assert!(stderr.contains("exit_class=3"));
}
