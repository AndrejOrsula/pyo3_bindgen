#![cfg(feature = "stubs")]

#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::{Value, json};
use std::fs;
use std::time::Duration;

const EXTENSION: &str = "pyo3_bindgen.stub";

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONPATH");
    command
}

fn producer_args(directory: &TempDir) -> Vec<String> {
    vec![
        "stub".to_owned(),
        "--source-root".to_owned(),
        directory.display().to_string(),
        "--module-name".to_owned(),
        "sample".to_owned(),
        "--python-version".to_owned(),
        "3.14".to_owned(),
        "--platform".to_owned(),
        "linux".to_owned(),
    ]
}

fn stub_schema() -> jsonschema::Validator {
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = jsonschema::Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/schema_ir.json"))
                .expect("stub schema fixture should contain valid JSON"),
        )
        .expect("schema registry should accept the IR schema fixture")
        .prepare()
        .expect("schema registry should prepare the IR schema");
    jsonschema::options()
        .with_registry(&registry)
        .build(
            &serde_json::from_str(include_str!("../../../schemas/stub.json"))
                .expect("stub schema fixture should contain valid JSON"),
        )
        .expect("stub JSON schema validator should build")
}

fn semantic_schema() -> jsonschema::Validator {
    let source = include_str!("../../../schemas/semantic_manifest.json");
    jsonschema::options()
        .build(
            &serde_json::from_str(source).expect("stub schema fixture should contain valid JSON"),
        )
        .expect("stub JSON schema validator should build")
}

fn write_fixture(directory: &TempDir) {
    fs::write(
        directory.join("sample.pyi"),
        "def answer(value: int = ...) -> int: ...\n",
    )
    .expect("stub fixture file should be writable");
    fs::write(
        directory.join("sample.py"),
        "raise RuntimeError('implementation was imported')\n",
    )
    .expect("stub fixture file should be writable");
}

fn replay_report(directory: &TempDir) -> Value {
    serde_json::from_slice(
        &fs::read(directory.join("report.json")).expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse")
}

fn has_diagnostic(document: &Value, code: &str) -> bool {
    document["diagnostics"]
        .as_array()
        .expect("diagnostics field should be a JSON array")
        .iter()
        .any(|diagnostic| diagnostic["code"] == code)
}

#[test]
fn stub_producer_emits_a_bounded_ir_envelope_without_importing_python() {
    let directory = TempDir::create("stub_stdout");
    write_fixture(&directory);
    let result = command(&directory)
        .args(producer_args(&directory))
        .assert()
        .success();
    let output = result.get_output();
    assert_eq!(output.stdout.last(), Some(&b'\n'));
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(
            directory
                .to_str()
                .expect("temporary directory path should be valid UTF-8")
        )
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("implementation was imported"));
    let document: Value =
        serde_json::from_slice(&output.stdout).expect("stub JSON output should parse");
    assert!(stub_schema().is_valid(&document));
    assert_eq!(document["schema"]["modules"][0]["name"], "sample");
    assert_eq!(
        document["extensions"][EXTENSION]["target"],
        json!({"python_major":3,"python_minor":14,"platform":"linux"})
    );
    assert_eq!(
        document["extensions"][EXTENSION]["sources"][0]["path"],
        "sample.pyi"
    );
    assert_eq!(document["extensions"][EXTENSION]["complete"], true);
    assert_eq!((output.stderr).len(), 0);
}

#[test]
fn stub_profile_and_limits_fail_before_any_envelope_is_written() {
    let directory = TempDir::create("stub_flags");
    write_fixture(&directory);

    let mut invalid_profile = producer_args(&directory);
    let version = invalid_profile
        .iter()
        .position(|argument| argument == "3.14")
        .expect("producer arguments should include a Python version");
    invalid_profile[version] = "3.256".to_owned();
    let invalid = command(&directory).args(invalid_profile).assert().code(2);
    assert_eq!((invalid.get_output().stdout).len(), 0);
    assert!(String::from_utf8_lossy(&invalid.get_output().stderr).contains("invalid_arguments"));

    let limit = command(&directory)
        .args(producer_args(&directory))
        .args(["--max-files", "0"])
        .assert()
        .code(1);
    assert_eq!((limit.get_output().stdout).len(), 0);
    assert!(String::from_utf8_lossy(&limit.get_output().stderr).contains("stub_production_failed"));
}

#[test]
fn stub_error_escapes_newlines_in_caller_paths() {
    let directory = TempDir::create("stub_newline_path");
    let source_root = format!("{}\ninjected", directory.path().display());
    let output = command(&directory)
        .args([
            "stub",
            "--source-root",
            &source_root,
            "--module-name",
            "sample",
            "--python-version",
            "3.14",
            "--platform",
            "linux",
        ])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.starts_with("ERROR[stub_production_failed]: "),
        "{stderr}"
    );
    assert!(stderr.contains("\\ninjected"), "{stderr}");
}

#[test]
fn partial_stub_metadata_warns_separately_from_successful_ir_generation() {
    let directory = TempDir::create("stub_partial");
    fs::write(
        directory.join("sample.pyi"),
        "@custom_runtime_magic\ndef answer() -> int: ...\n",
    )
    .expect("stub fixture file should be writable");
    let output = directory.join("partial.json");
    let mut args = producer_args(&directory);
    args.extend(["--output".to_owned(), output.display().to_string()]);
    let strict = command(&directory).args(args.clone()).assert().code(1);
    assert!(String::from_utf8_lossy(&strict.get_output().stderr).contains("stub_incomplete"));
    assert!(!output.exists());

    args.push("--allow-partial".to_owned());
    command(&directory)
        .args(args)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let envelope: Value =
        serde_json::from_slice(&fs::read(&output).expect("stub fixture file should be readable"))
            .expect("stub JSON output should parse");
    assert_eq!(envelope["extensions"][EXTENSION]["complete"], false);
    assert_ne!(
        envelope["extensions"][EXTENSION]["diagnostics"]
            .as_array()
            .expect("diagnostics field should be a JSON array")
            .len(),
        0
    );

    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert_eq!(report["complete"], true);
    assert!(has_diagnostic(&report, "stub_manifest"));
    assert!(has_diagnostic(&report, "stub_producer_incomplete"));
}

#[test]
fn stub_producer_assessment_reaches_semantic_and_comparison_guards() {
    let directory = TempDir::create("stub_semantic_assessment");
    write_fixture(&directory);
    let source =
        fs::read(directory.join("sample.pyi")).expect("stub fixture file should be readable");
    let complete_ir = directory.join("complete.json");
    command(&directory)
        .args(producer_args(&directory))
        .arg("--output")
        .arg(&complete_ir)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let complete_envelope: Value = serde_json::from_slice(
        &fs::read(&complete_ir).expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    let expected_hash =
        complete_envelope["extensions"][EXTENSION]["schema_identity"]["sha256"].clone();

    for (manifest, extra, complete) in [
        ("complete-default.json", vec![], true),
        ("complete-explicit-none.json", vec!["--explicit-none"], true),
    ] {
        command(&directory)
            .args(["--ir", "complete.json", "--root", "sample.answer"])
            .args(["--semantic-manifest", manifest])
            .args(extra)
            .assert()
            .code(if cfg!(unix) { 0 } else { 3 });
        let semantic: Value = serde_json::from_slice(
            &fs::read(directory.join(manifest)).expect("stub fixture file should be readable"),
        )
        .expect("stub JSON output should parse");
        assert!(semantic_schema().is_valid(&semantic));
        assert_eq!(semantic["producer"]["status"], "recognized");
        assert_eq!(semantic["producer"]["source_complete"], complete);
        assert_eq!(semantic["producer"]["representation_complete"], complete);
        assert_eq!(semantic["producer"]["schema_sha256"], expected_hash);
    }

    fs::write(
        directory.join("sample.pyi"),
        "def answer() -> int: ...\n@custom_runtime_magic\ndef omitted() -> int: ...\n",
    )
    .expect("stub fixture file should be writable");
    let partial_ir = directory.join("partial.json");
    let mut producer = producer_args(&directory);
    producer.extend([
        "--allow-partial".to_owned(),
        "--output".to_owned(),
        partial_ir.display().to_string(),
    ]);
    command(&directory)
        .args(producer)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let partial_envelope: Value = serde_json::from_slice(
        &fs::read(&partial_ir).expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    let partial_hash =
        partial_envelope["extensions"][EXTENSION]["schema_identity"]["sha256"].clone();
    assert_eq!(partial_envelope["extensions"][EXTENSION]["complete"], false);

    for (manifest, extra) in [
        ("partial-default.json", vec![]),
        ("partial-explicit-none.json", vec!["--explicit-none"]),
    ] {
        command(&directory)
            .args(["--ir", "partial.json", "--root", "sample.answer"])
            .args(["--semantic-manifest", manifest])
            .args(extra)
            .args(["--report", "partial-report.json"])
            .assert()
            .code(if cfg!(unix) { 0 } else { 3 });
        let semantic: Value = serde_json::from_slice(
            &fs::read(directory.join(manifest)).expect("stub fixture file should be readable"),
        )
        .expect("stub JSON output should parse");
        assert!(semantic_schema().is_valid(&semantic));
        assert_eq!(semantic["producer"]["status"], "recognized");
        assert_eq!(semantic["producer"]["source_complete"], false);
        assert_eq!(semantic["producer"]["representation_complete"], false);
        assert_eq!(semantic["producer"]["schema_sha256"], partial_hash);
        let report: Value = serde_json::from_slice(
            &fs::read(directory.join("partial-report.json"))
                .expect("stub fixture file should be readable"),
        )
        .expect("stub JSON output should parse");
        assert!(has_diagnostic(&report, "stub_producer_incomplete"));
    }

    command(&directory)
        .args([
            "--ir",
            "partial.json",
            "--root",
            "sample.answer",
            "--semantic-manifest",
            "denied.json",
            "--deny-warnings",
        ])
        .arg("-o")
        .arg("denied.rs")
        .assert()
        .code(1)
        .stderr(predicates::str::contains("warning_policy_failed"));
    assert!(!directory.join("denied.json").exists());
    assert!(!directory.join("denied.rs").exists());

    let comparison = command(&directory)
        .args([
            "compare",
            "complete-default.json",
            "partial-default.json",
            "--format",
            "json",
            "--fail-on",
            "none",
        ])
        .assert()
        .code(2)
        .get_output()
        .clone();
    let comparison: Value =
        serde_json::from_slice(&comparison.stdout).expect("stub JSON output should parse");
    assert_eq!(comparison["code"], "comparison_incomplete");

    let mut capture_document: Value =
        serde_json::from_slice(include_bytes!("fixtures/historical_capture.json"))
            .expect("stub JSON output should parse");
    capture_document["schema"] = partial_envelope["schema"].clone();
    let capture = &mut capture_document["extensions"]["pyo3_bindgen.capture"];
    capture["schema"]["sha256"] = partial_hash.clone();
    capture["schema"]["bytes"] =
        partial_envelope["extensions"][EXTENSION]["schema_identity"]["bytes"].clone();
    capture["assessment"]["representation"]["complete"] = true.into();
    capture["assessment"]["representation"]["losses"] = json!([]);
    capture["assessment"]["complete"] = true.into();
    capture_document["extensions"][EXTENSION] = partial_envelope["extensions"][EXTENSION].clone();
    fs::write(
        directory.join("combined.json"),
        serde_json::to_vec(&capture_document)
            .expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    command(&directory)
        .args([
            "--ir",
            "combined.json",
            "--root",
            "sample.answer",
            "--semantic-manifest",
            "combined.json.manifest",
            "--report",
            "combined.json.report",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let combined: Value = serde_json::from_slice(
        &fs::read(directory.join("combined.json.manifest"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(semantic_schema().is_valid(&combined));
    assert_eq!(combined["producer"]["status"], "recognized");
    assert_eq!(combined["producer"]["source_complete"], false);
    assert_eq!(combined["producer"]["representation_complete"], false);
    assert_eq!(combined["producer"]["schema_sha256"], partial_hash);
    let report: Value = serde_json::from_slice(
        &fs::read(directory.join("combined.json.report"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(has_diagnostic(&report, "stub_producer_incomplete"));

    let mut invalid_stub = capture_document;
    invalid_stub["extensions"][EXTENSION]["unexpected"] = true.into();
    fs::write(
        directory.join("invalid-stub.json"),
        serde_json::to_vec(&invalid_stub).expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    command(&directory)
        .args([
            "--ir",
            "invalid-stub.json",
            "--root",
            "sample.answer",
            "--semantic-manifest",
            "invalid-stub.manifest",
            "--report",
            "invalid-stub.report",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let invalid_stub_manifest: Value = serde_json::from_slice(
        &fs::read(directory.join("invalid-stub.manifest"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(semantic_schema().is_valid(&invalid_stub_manifest));
    assert_eq!(invalid_stub_manifest["producer"]["status"], "recognized");
    assert_eq!(invalid_stub_manifest["producer"]["source_complete"], true);
    assert_eq!(
        invalid_stub_manifest["producer"]["representation_complete"],
        true
    );
    let report: Value = serde_json::from_slice(
        &fs::read(directory.join("invalid-stub.report"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(has_diagnostic(&report, "capture_manifest"));
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));

    let mut invalid_capture = partial_envelope;
    invalid_capture["extensions"]["pyo3_bindgen.capture"] = json!({"invalid":true});
    fs::write(
        directory.join("invalid-capture.json"),
        serde_json::to_vec(&invalid_capture)
            .expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    command(&directory)
        .args([
            "--ir",
            "invalid-capture.json",
            "--root",
            "sample.answer",
            "--semantic-manifest",
            "invalid-capture.manifest",
            "--report",
            "invalid-capture.report",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let invalid_capture_manifest: Value = serde_json::from_slice(
        &fs::read(directory.join("invalid-capture.manifest"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(semantic_schema().is_valid(&invalid_capture_manifest));
    assert_eq!(invalid_capture_manifest["producer"]["status"], "recognized");
    assert_eq!(
        invalid_capture_manifest["producer"]["source_complete"],
        false
    );
    assert_eq!(
        invalid_capture_manifest["producer"]["representation_complete"],
        false
    );
    let report: Value = serde_json::from_slice(
        &fs::read(directory.join("invalid-capture.report"))
            .expect("stub fixture file should be readable"),
    )
    .expect("stub JSON output should parse");
    assert!(has_diagnostic(&report, "capture_manifest_invalid"));
    assert!(has_diagnostic(&report, "stub_producer_incomplete"));

    fs::write(directory.join("sample.pyi"), source).expect("stub fixture file should be writable");
}

#[test]
fn stub_file_delivery_check_and_write_if_changed_keep_the_exact_envelope() {
    let directory = TempDir::create("stub_delivery");
    write_fixture(&directory);
    let path = directory.join("stub.json");

    command(&directory)
        .args(producer_args(&directory))
        .arg("--output")
        .arg(&path)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let first = fs::read(&path).expect("stub fixture file should be readable");
    let before = fs::metadata(&path)
        .expect("stub output metadata should be readable")
        .modified()
        .expect("stub output modification time should be available");
    command(&directory)
        .args(producer_args(&directory))
        .args(["--output"])
        .arg(&path)
        .arg("--check")
        .assert()
        .success();
    command(&directory)
        .args(producer_args(&directory))
        .arg("--output")
        .arg(&path)
        .arg("--write-if-changed")
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_eq!(
        fs::read(&path).expect("stub fixture file should be readable"),
        first
    );
    assert_eq!(
        fs::metadata(&path)
            .expect("stub output metadata should be readable")
            .modified()
            .expect("stub output modification time should be available"),
        before
    );
}

#[test]
fn replay_recognizes_stub_metadata_and_keeps_invalid_metadata_advisory() {
    let directory = TempDir::create("stub_replay");
    write_fixture(&directory);
    let path = directory.join("stub.json");
    command(&directory)
        .args(producer_args(&directory))
        .arg("--output")
        .arg(&path)
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });

    let replay = command(&directory)
        .env("PYTHONHOME", directory.join("no-python"))
        .args(["--ir"])
        .arg(&path)
        .args(["--report", "report.json"])
        .args(["--analysis", "analysis.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = String::from_utf8_lossy(&replay.get_output().stdout);
    assert!(rust.contains("pub fn answer(") || rust.contains("pub fn answer<'py>("));
    let report = replay_report(&directory);
    assert_eq!(report["complete"], true);
    assert!(report["python"].is_null());
    assert!(has_diagnostic(&report, "stub_manifest"));
    assert!(directory.join("analysis.json").exists());

    let original: Value =
        serde_json::from_slice(&fs::read(&path).expect("stub fixture file should be readable"))
            .expect("stub JSON output should parse");
    let mut document = original.clone();
    document["extensions"][EXTENSION]["schema_identity"]["sha256"] = "0".repeat(64).into();
    fs::write(
        &path,
        serde_json::to_vec(&document).expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    let replay = command(&directory)
        .args(["--ir"])
        .arg(&path)
        .args(["--report", "report.json"])
        .args(["--analysis", "analysis.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = String::from_utf8_lossy(&replay.get_output().stdout);
    assert!(rust.contains("pub fn answer(") || rust.contains("pub fn answer<'py>("));
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_schema_mismatch"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let mut invalid_complete = original.clone();
    invalid_complete["extensions"][EXTENSION]["complete"] = false.into();
    fs::write(
        &path,
        serde_json::to_vec(&invalid_complete)
            .expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&path)
        .args(["--report", "report.json", "--analysis", "analysis.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let mut invalid_profile = original.clone();
    invalid_profile["extensions"][EXTENSION]["target"]["python_major"] = 0.into();
    fs::write(
        &path,
        serde_json::to_vec(&invalid_profile)
            .expect("stub metadata fixture should serialize as JSON"),
    )
    .expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&path)
        .args(["--report", "report.json", "--analysis", "analysis.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let original_bytes =
        serde_json::to_string(&original).expect("stub manifest should serialize as JSON");
    let duplicate_complete = original_bytes.replacen(
        "\"complete\":true",
        "\"complete\":true,\"complete\":false",
        1,
    );
    fs::write(&path, duplicate_complete).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&path)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));
}

#[test]
fn replay_rejects_malformed_envelopes_and_flags_without_replacing_files() {
    let directory = TempDir::create("stub_invalid");
    let malformed = directory.join("malformed.json");
    fs::write(&malformed, b"{\"schema\":{").expect("stub fixture file should be writable");
    let replay = command(&directory)
        .args(["--ir"])
        .arg(&malformed)
        .assert()
        .code(1);
    assert_eq!((replay.get_output().stdout).len(), 0);
    let stderr = String::from_utf8_lossy(&replay.get_output().stderr);
    assert!(stderr.contains("input_parse_failed"), "{stderr}");

    let missing = command(&directory)
        .args(["stub", "--source-root"])
        .arg(directory.path())
        .assert()
        .code(2);
    assert_eq!((missing.get_output().stdout).len(), 0);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("invalid_arguments"));
}

#[test]
fn duplicate_envelope_and_manifest_keys_cannot_assert_producer_metadata() {
    let directory = TempDir::create("stub_duplicate_keys");
    write_fixture(&directory);
    let produced = command(&directory)
        .args(producer_args(&directory))
        .assert()
        .success();
    let original: Value = serde_json::from_slice(&produced.get_output().stdout)
        .expect("stub JSON output should parse");
    let schema = original["schema"].to_string();
    let extensions = original["extensions"].to_string();
    let output = directory.join("duplicate.json");

    let duplicate_schema =
        format!("{{\"schema\":{schema},\"schema\":{schema},\"extensions\":{extensions}}}");
    fs::write(&output, duplicate_schema).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .assert()
        .code(1)
        .stderr(predicates::str::contains("invalid external IR envelope"));

    let duplicate_extensions =
        format!("{{\"schema\":{schema},\"extensions\":{extensions},\"extensions\":{extensions}}}");
    fs::write(&output, duplicate_extensions).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let duplicate_nested = String::from_utf8(produced.get_output().stdout.clone())
        .expect("stub producer output should be valid UTF-8");
    let duplicate_nested = duplicate_nested.replacen(
        "\"python_major\":3",
        "\"python_major\":3,\"python\\u005fmajor\":99",
        1,
    );
    fs::write(&output, duplicate_nested).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let duplicate_stub_extension = format!(
        "{{\"schema\":{schema},\"extensions\":{{\"{EXTENSION}\":{},\"{EXTENSION}\":{}}}}}",
        original["extensions"][EXTENSION], original["extensions"][EXTENSION]
    );
    fs::write(&output, duplicate_stub_extension).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "stub_manifest_invalid"));
    assert!(!has_diagnostic(&report, "stub_manifest"));

    let historical: Value =
        serde_json::from_slice(include_bytes!("fixtures/historical_capture.json"))
            .expect("historical capture fixture should contain valid JSON");
    let capture_schema = historical["schema"].to_string();
    let capture_manifest = historical["extensions"]["pyo3_bindgen.capture"].to_string();
    let capture_extensions = historical["extensions"].to_string();
    let duplicate_capture = format!(
        "{{\"schema\":{capture_schema},\"extensions\":{capture_extensions},\"extensions\":{capture_extensions}}}"
    );
    fs::write(&output, duplicate_capture).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "capture_manifest_invalid"));
    assert!(!has_diagnostic(&report, "capture_manifest"));

    let duplicate_capture_extension = format!(
        "{{\"schema\":{capture_schema},\"extensions\":{{\"pyo3_bindgen.capture\":{capture_manifest},\"pyo3_bindgen.capture\":{capture_manifest}}}}}"
    );
    fs::write(&output, duplicate_capture_extension).expect("stub fixture file should be writable");
    command(&directory)
        .args(["--ir"])
        .arg(&output)
        .args(["--report", "report.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let report = replay_report(&directory);
    assert!(has_diagnostic(&report, "capture_manifest_invalid"));
    assert!(!has_diagnostic(&report, "capture_manifest"));
}

#[cfg(unix)]
#[test]
fn relative_import_source_errors_fail_even_in_partial_mode_without_replacing_output() {
    use std::os::unix::fs::symlink;

    let directory = TempDir::create("stub_relative_import_error");
    let package = directory.join("sample");
    fs::create_dir(&package).expect("stub package fixture directory should be creatable");
    fs::write(package.join("__init__.pyi"), "from . import child\n")
        .expect("stub fixture file should be writable");
    let outside = directory.join("outside.pyi");
    fs::write(&outside, "def value() -> int: ...\n").expect("stub fixture file should be writable");
    symlink(&outside, package.join("child.pyi"))
        .expect("relative-import symlink fixture should be creatable");

    let output = directory.join("stub.json");
    fs::write(&output, b"existing output bytes").expect("stub fixture file should be writable");
    let mut args = producer_args(&directory);
    args.extend([
        "--allow-partial".to_owned(),
        "--output".to_owned(),
        output.display().to_string(),
    ]);
    let result = command(&directory)
        .args(args)
        .assert()
        .code(1)
        .stdout(predicates::str::is_empty());
    let stderr = String::from_utf8_lossy(&result.get_output().stderr);
    assert!(stderr.contains("ERROR[stub_production_failed]"), "{stderr}");
    assert_eq!(
        fs::read(&output).expect("stub fixture file should be readable"),
        b"existing output bytes"
    );
}
