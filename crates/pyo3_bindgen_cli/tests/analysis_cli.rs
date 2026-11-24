#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Duration;

const SCHEMA: &str = r#"{"modules":[{"name":"analysis_cli","is_package":false,"functions":[
  {"name":"analysis_cli.missing","kind":"Function","params":[
    {"name":"value","kind":"PositionalOrKeyword","annotation":""}
  ],"return_type":"int"},
  {"name":"analysis_cli.intentional","kind":"Function","params":[],"return_type":"Any"}
]}]}"#;

fn fixture() -> TempDir {
    let dir = TempDir::create("analysis");
    fs::write(dir.join("schema.json"), SCHEMA).unwrap();
    dir
}

fn command(dir: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command.current_dir(dir).timeout(Duration::from_secs(30));
    command.env_remove("RUST_LOG");
    command
}

fn json(dir: &TempDir, path: &str) -> Value {
    serde_json::from_slice(&fs::read(dir.join(path)).unwrap()).unwrap()
}

#[test]
fn builder_option_reaches_plain_analysis_and_precision_generation() {
    let dir = fixture();
    let baseline = command(&dir)
        .args(["--ir", "schema.json"])
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&baseline.get_output().stdout).contains("missing_builder"));
    let plain = command(&dir)
        .env("PYTHONHOME", dir.join("absent-python-home"))
        .args(["--ir", "schema.json", "--call-builders"])
        .assert()
        .success();
    let rust = &plain.get_output().stdout;
    assert!(String::from_utf8_lossy(rust).contains("fn missing_builder"));
    let analyzed = command(&dir)
        .env("PYTHONHOME", dir.join("absent-python-home"))
        .args([
            "--ir",
            "schema.json",
            "--call-builders",
            "--analysis",
            "analysis.json",
        ])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_eq!(&analyzed.get_output().stdout, rust);
    let analysis = json(&dir, "analysis.json");
    assert_eq!(analysis["options"]["call_builders"], true);
    assert_eq!(
        analysis["rust"]["sha256"],
        format!("{:x}", Sha256::digest(rust))
    );
    let precision = command(&dir)
        .args([
            "--ir",
            "schema.json",
            "--call-builders",
            "--precision-budget",
            "1",
        ])
        .assert()
        .success();
    assert_eq!(&precision.get_output().stdout, rust);
    // Check mode compares this enabled surface; the default surface must differ.
    fs::write(dir.join("bindings.rs"), rust).unwrap();
    command(&dir)
        .args([
            "--ir",
            "schema.json",
            "--call-builders",
            "-o",
            "bindings.rs",
            "--check",
        ])
        .assert()
        .success();
    command(&dir)
        .args(["--ir", "schema.json", "-o", "bindings.rs", "--check"])
        .assert()
        .code(1);
}

#[test]
fn sidecar_stdout_preserves_rust_and_associates_exact_bytes() {
    let dir = fixture();
    let baseline = command(&dir)
        .args(["--ir", "schema.json"])
        .assert()
        .success();
    let analyzed = command(&dir)
        .env("PYTHONHOME", dir.join("absent-python-home"))
        .args(["--ir", "schema.json", "--analysis", "analysis.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    let rust = &analyzed.get_output().stdout;
    assert_eq!(rust, &baseline.get_output().stdout);
    let sidecar = json(&dir, "analysis.json");
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    jsonschema::validator_for(&schema)
        .unwrap()
        .validate(&sidecar)
        .unwrap();
    assert_eq!(
        sidecar["rust"]["sha256"],
        format!("{:x}", Sha256::digest(rust))
    );
    assert!(sidecar["operation_id"].as_str().unwrap().starts_with("op:"));
}

#[test]
fn parser_dependencies_and_semantic_policy_errors_precede_generation() {
    let dir = fixture();
    for extra in [
        vec!["--max-analysis-bytes", "1"],
        vec!["--precision-reason", "explicit_any"],
        vec!["--precision-symbol", "*"],
        vec!["--precision-budget", "-1"],
        vec!["--precision-budget", "18446744073709551616"],
        vec![
            "--analysis",
            "analysis.json",
            "--check",
            "--write-if-changed",
        ],
    ] {
        let result = command(&dir)
            .args(["--ir", "schema.json"])
            .args(extra)
            .assert()
            .code(2);
        assert_eq!((result.get_output().stdout).len(), 0);
    }
    for (flag, value) in [
        ("--precision-reason", "mapped"),
        ("--precision-reason", "EXPLICIT_ANY"),
        ("--precision-reason", "missing_annotation,explicit_any"),
        ("--precision-reason", "literal_union_unsupported"),
        ("--precision-symbol", "bad..symbol"),
        ("--precision-symbol", "bad?symbol"),
    ] {
        let result = command(&dir)
            .args([
                "--module-name",
                "module_that_must_not_be_imported",
                "--precision-budget",
                "0",
                flag,
                value,
            ])
            .assert()
            .code(2);
        assert!(
            String::from_utf8_lossy(&result.get_output().stderr)
                .contains("ERROR[invalid_precision_policy]"),
            "invalid precision policy accepted for {flag}={value}"
        );
    }
    assert!(!dir.join("analysis.json").exists());
}

#[test]
fn precision_without_sidecar_obeys_filters_reasons_and_inclusive_limit() {
    let dir = fixture();
    let baseline = command(&dir)
        .args(["--ir", "schema.json"])
        .assert()
        .success();
    for extra in [
        vec!["--precision-budget", "1"],
        vec![
            "--precision-budget",
            "0",
            "--precision-symbol",
            "analysis_cli.intentional",
        ],
        vec![
            "--precision-budget",
            "1",
            "--precision-reason",
            "explicit_any",
        ],
    ] {
        let result = command(&dir)
            .args(["--ir", "schema.json"])
            .args(extra)
            .assert()
            .success();
        assert_eq!(result.get_output().stdout, baseline.get_output().stdout);
    }
    for (extra, code) in [
        (vec!["--precision-budget", "0"], "precision_limit_exceeded"),
        (
            vec![
                "--precision-budget",
                "0",
                "--precision-reason",
                "explicit_any",
            ],
            "precision_limit_exceeded",
        ),
        (
            vec![
                "--precision-budget",
                "0",
                "--precision-symbol",
                "*",
                "--precision-symbol",
                "no.such.symbol",
            ],
            "precision_empty_selection",
        ),
    ] {
        let result = command(&dir)
            .args(["--ir", "schema.json"])
            .args(extra)
            .assert()
            .code(if code == "precision_empty_selection" {
                2
            } else {
                1
            });
        assert_eq!((result.get_output().stdout).len(), 0);
        assert!(
            String::from_utf8_lossy(&result.get_output().stderr)
                .contains(&format!("ERROR[{code}]"))
        );
    }
    assert!(!dir.join("analysis.json").exists());
}

#[test]
fn literal_union_fallback_reasons_are_defaulted_and_cli_selectable() {
    let dir = fixture();
    let schema = r#"{"modules":[{"name":"literal_precision","is_package":false,"functions":[
      {"name":"literal_precision.ambiguous","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[1] | int"}],"return_type":"int"},
      {"name":"literal_precision.over_limit","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]"}],"return_type":"int"},
      {"name":"literal_precision.unsupported","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[None]"}],"return_type":"int"}
    ]}]}"#;
    fs::write(dir.join("literal-schema.json"), schema).unwrap();

    let default = command(&dir)
        .args([
            "--ir",
            "literal-schema.json",
            "--literal-unions",
            "--precision-budget",
            "0",
        ])
        .assert()
        .code(1);
    assert!(
        String::from_utf8_lossy(&default.get_output().stderr)
            .contains("ERROR[precision_limit_exceeded]")
    );

    for reason in [
        "literal_union_ambiguous",
        "literal_union_limit",
        "literal_union_unsupported",
    ] {
        let selected = command(&dir)
            .args([
                "--ir",
                "literal-schema.json",
                "--literal-unions",
                "--precision-budget",
                "0",
                "--precision-reason",
                reason,
            ])
            .assert()
            .code(1);
        assert!(
            String::from_utf8_lossy(&selected.get_output().stderr)
                .contains("ERROR[precision_limit_exceeded]"),
            "{reason} was not recognized and applied"
        );
    }
}

#[test]
fn all_four_cli_target_roles_must_be_distinct() {
    let dir = fixture();
    let names = ["schema.json", "bindings.rs", "report.json", "analysis.json"];
    for name in &names[1..] {
        fs::write(dir.join(name), name).unwrap();
    }
    let before: Vec<_> = names
        .iter()
        .map(|name| fs::read(dir.join(name)).unwrap())
        .collect();
    for left in 0..4 {
        for right in left + 1..4 {
            let mut paths = names;
            paths[right] = paths[left];
            let result = command(&dir)
                .args([
                    "--ir",
                    paths[0],
                    "--output",
                    paths[1],
                    "--report",
                    paths[2],
                    "--analysis",
                    paths[3],
                ])
                .assert()
                .code(1);
            assert_eq!(
                (result.get_output().stdout).len(),
                0,
                "overlapping artifact paths {left} and {right} wrote to stdout"
            );
            assert!(
                String::from_utf8_lossy(&result.get_output().stderr)
                    .contains("ERROR[unsafe_artifact_path]")
            );
            for (name, bytes) in names.iter().zip(&before) {
                assert_eq!(&fs::read(dir.join(name)).unwrap(), bytes);
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use clap::Parser;
    use pyo3_bindgen::publication::AnalysisDeliveryState;
    use pyo3_bindgen::{ArtifactUpdate, TestPublicationFailure};
    use pyo3_bindgen_cli::{CliArgs, ExitClass, OperationCode, run_cli_detailed, run_cli_outcome};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    type PublicationFailureCase = (fn(TestPublicationFailure), &'static str, bool, bool);

    fn paired(command: &mut assert_cmd::Command) -> &mut assert_cmd::Command {
        command.args([
            "--ir",
            "schema.json",
            "--output",
            "bindings.rs",
            "--analysis",
            "analysis.json",
            "--report",
            "report.json",
        ])
    }

    fn api_args(dir: &TempDir, extra: &[&str]) -> CliArgs {
        let mut args = vec!["pyo3_bindgen".to_owned()];
        for (flag, name) in [
            ("--ir", "schema.json"),
            ("--output", "bindings.rs"),
            ("--analysis", "analysis.json"),
            ("--report", "report.json"),
        ] {
            args.extend([
                flag.to_owned(),
                dir.join(name).to_string_lossy().into_owned(),
            ]);
        }
        args.extend(extra.iter().map(|value| (*value).to_owned()));
        CliArgs::try_parse_from(args).unwrap()
    }

    #[test]
    fn byte_limits_and_pair_checks_preserve_existing_artifacts() {
        let dir = fixture();
        paired(&mut command(&dir)).assert().success();
        let rust = fs::read(dir.join("bindings.rs")).unwrap();
        let sidecar = fs::read(dir.join("analysis.json")).unwrap();
        let cap = sidecar.len().to_string();
        paired(&mut command(&dir))
            .args(["--max-analysis-bytes", &cap])
            .assert()
            .success();
        assert_eq!(fs::read(dir.join("analysis.json")).unwrap(), sidecar);
        for limit in [0, sidecar.len() - 1] {
            let result = paired(&mut command(&dir))
                .args(["--max-analysis-bytes", &limit.to_string()])
                .assert()
                .code(1);
            assert!(
                String::from_utf8_lossy(&result.get_output().stderr)
                    .contains("ERROR[analysis_byte_limit_exceeded]")
            );
            assert_eq!(fs::read(dir.join("bindings.rs")).unwrap(), rust);
            assert_eq!(fs::read(dir.join("analysis.json")).unwrap(), sidecar);
            assert_eq!(json(&dir, "report.json")["outputs"], serde_json::json!([]));
        }
        paired(&mut command(&dir)).arg("--check").assert().success();
        assert_eq!(
            json(&dir, "report.json")["outputs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        fs::write(dir.join("analysis.json"), "drift").unwrap();
        paired(&mut command(&dir)).arg("--check").assert().code(1);
        assert_eq!(fs::read(dir.join("bindings.rs")).unwrap(), rust);
        assert_eq!(
            fs::read_to_string(dir.join("analysis.json")).unwrap(),
            "drift"
        );
        assert!(
            json(&dir, "report.json")["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["code"] == "analysis_drift")
        );
        fs::write(dir.join("bindings.rs"), "drift Rust").unwrap();
        paired(&mut command(&dir)).arg("--check").assert().code(1);
        let report = json(&dir, "report.json");
        for code in ["output_drift", "analysis_drift"] {
            assert!(
                report["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["code"] == code)
            );
        }
        fs::write(dir.join("bindings.rs"), &rust).unwrap();
        fs::remove_file(dir.join("analysis.json")).unwrap();
        let missing = paired(&mut command(&dir)).arg("--check").assert().code(1);
        assert!(
            String::from_utf8_lossy(&missing.get_output().stderr)
                .contains("ERROR[analysis_check_failed]")
        );
        assert!(!dir.join("analysis.json").exists());
    }

    #[test]
    fn rich_receipts_and_legacy_conversion_keep_partial_failure_and_correlation() {
        let failures: [PublicationFailureCase; 3] = [
            (
                pyo3_bindgen::inject_output_publication_failure_once,
                "output_write_failed",
                false,
                false,
            ),
            (
                pyo3_bindgen::inject_analysis_publication_failure_once,
                "analysis_write_failed",
                true,
                false,
            ),
            (
                pyo3_bindgen::inject_report_publication_failure_once,
                "report_write_failed",
                true,
                true,
            ),
        ];
        for (hook, expected_code, rust_present, analysis_present) in failures {
            let dir = fixture();
            hook(TestPublicationFailure::NotPublished);
            let outcome = run_cli_outcome(api_args(&dir, &[]));
            assert_eq!(
                outcome.failure().unwrap().primary().code().as_str(),
                expected_code
            );
            assert_eq!(
                outcome.exit_class(),
                if rust_present {
                    ExitClass::PartialPublication
                } else {
                    ExitClass::Failure
                }
            );
            assert_eq!(dir.join("bindings.rs").exists(), rust_present);
            assert_eq!(dir.join("analysis.json").exists(), analysis_present);
            assert_eq!(
                matches!(
                    outcome.analysis_delivery(),
                    AnalysisDeliveryState::Published(_)
                ),
                analysis_present
            );
            if expected_code == "report_write_failed" {
                assert!(!dir.join("report.json").exists());
            } else {
                let report = json(&dir, "report.json");
                assert_eq!(report["operation_id"], outcome.operation_id());
                assert_eq!(
                    report["outputs"].as_array().unwrap().len(),
                    usize::from(rust_present)
                );
            }
            let exit = outcome.exit_class();
            let legacy = outcome.into_legacy_outcome();
            assert_eq!(ExitClass::from(&legacy), exit);
            if expected_code == "analysis_write_failed" {
                assert_eq!(
                    legacy.failure().unwrap().primary.code,
                    OperationCode::OutputWriteFailed
                );
            }
        }
        let dir = fixture();
        let rich = run_cli_outcome(api_args(&dir, &["--precision-budget", "0"]));
        let legacy = run_cli_detailed(api_args(&dir, &["--precision-budget", "0"]));
        assert_eq!(
            rich.failure().unwrap().primary().code().as_str(),
            "precision_limit_exceeded"
        );
        assert_eq!(
            legacy.failure().unwrap().primary.code,
            OperationCode::GenerationFailed
        );
        assert_eq!(legacy.operation_id(), rich.operation_id());
        assert_eq!(legacy, rich.into_legacy_outcome());
    }

    #[test]
    fn unchanged_rust_still_delivers_analysis_and_durability_failures_remain_partial() {
        let dir = fixture();
        assert_eq!(
            run_cli_outcome(api_args(&dir, &[])).exit_class(),
            ExitClass::Success
        );
        fs::set_permissions(dir.join("bindings.rs"), fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(dir.join("bindings.rs")).unwrap();
        fs::write(dir.join("analysis.json"), "stale").unwrap();
        let outcome = run_cli_outcome(api_args(&dir, &["--write-if-changed"]));
        assert_eq!(outcome.output_update(), Some(ArtifactUpdate::Unchanged));
        let after = fs::metadata(dir.join("bindings.rs")).unwrap();
        assert_eq!(
            (before.ino(), before.modified().unwrap(), before.mode()),
            (after.ino(), after.modified().unwrap(), after.mode())
        );
        for failure in [
            TestPublicationFailure::DirectorySyncFailed,
            TestPublicationFailure::PlatformUnsupported,
        ] {
            pyo3_bindgen::inject_analysis_publication_failure_once(failure);
            let outcome = run_cli_outcome(api_args(&dir, &["--write-if-changed"]));
            assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
            assert_eq!(
                outcome.failure().unwrap().primary().code().as_str(),
                "analysis_durability_failed"
            );
            assert!(matches!(
                outcome.analysis_delivery(),
                AnalysisDeliveryState::Published(_)
            ));
            assert_eq!(
                ExitClass::from(&outcome.into_legacy_outcome()),
                ExitClass::PartialPublication
            );
        }
    }

    #[test]
    fn strict_live_discovery_precedes_precision_and_preserves_origin_diagnostics() {
        let dir = fixture();
        let package = dir.join("analysis_live");
        fs::create_dir(&package).unwrap();
        fs::write(package.join("__init__.py"), "").unwrap();
        fs::write(
            package.join("good.py"),
            "def ready(value: int) -> int:\n    return value\n",
        )
        .unwrap();
        fs::write(
            package.join("broken.py"),
            "raise RuntimeError('intentional discovery failure')\n",
        )
        .unwrap();
        let result = command(&dir)
            .env("PYTHONPATH", dir.path())
            .args([
                "--module-name",
                "analysis_live",
                "--strict-completeness",
                "--analysis",
                "analysis.json",
                "--precision-budget",
                "0",
                "--precision-symbol",
                "no.such.symbol",
                "--max-analysis-bytes",
                "0",
                "--report",
                "report.json",
                "--output",
                "bindings.rs",
            ])
            .assert()
            .code(1);
        assert_eq!((result.get_output().stdout).len(), 0);
        let stderr = String::from_utf8_lossy(&result.get_output().stderr);
        assert!(stderr.contains("ERROR[strict_completeness_failed]"));
        assert!(!stderr.contains("ERROR[precision_empty_selection]"));
        assert!(!dir.join("bindings.rs").exists());
        assert!(!dir.join("analysis.json").exists());
        let report = json(&dir, "report.json");
        assert_eq!(report["complete"], false);
        assert_eq!(report["outputs"], serde_json::json!([]));
        for code in [
            "strict_completeness_failed",
            "discovery_submodule_failed",
            "discovery_submodule_emitted",
            "discovery_submodule_summary",
        ] {
            assert!(
                report["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["code"] == code),
                "missing {code}"
            );
        }
    }

    #[test]
    fn flat_live_analysis_opts_into_ownership_before_registration() {
        let dir = fixture();
        fs::write(dir.join("analysis_flat.py"), "class Base:\n    def call(self, value: int) -> int:\n        return value\n\nclass Child(Base):\n    pass\n").unwrap();
        command(&dir)
            .env("PYTHONPATH", dir.path())
            .args([
                "--module-name",
                "analysis_flat",
                "--no-traverse-submodules",
                "--no-deduplicate-inherited-members",
                "--analysis",
                "analysis.json",
                "--output",
                "bindings.rs",
            ])
            .assert()
            .success();
        assert_eq!(
            json(&dir, "analysis.json")["options"]["capture_ownership"],
            true
        );
        assert_ne!(
            (json(&dir, "analysis.json")["positions"].as_array().unwrap()).len(),
            0
        );
    }

    #[test]
    fn bounded_input_warning_policy_and_precision_rejection_have_distinct_reports() {
        let dir = fixture();
        let mut schema: Value = serde_json::from_str(SCHEMA).unwrap();
        schema["unknown_bare_field"] = true.into();
        fs::write(
            dir.join("schema.json"),
            serde_json::to_vec(&schema).unwrap(),
        )
        .unwrap();
        for (extra, expected) in [
            (vec!["--max-ir-bytes", "0"], "ir_input_too_large"),
            (vec!["--deny-warnings"], "warning_policy"),
            (vec!["--precision-budget", "0"], "precision_limit_exceeded"),
        ] {
            paired(&mut command(&dir)).args(extra).assert().code(1);
            let report = json(&dir, "report.json");
            assert!(
                report["diagnostics"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["code"] == expected)
            );
            assert_eq!(report["outputs"], serde_json::json!([]));
            assert!(!dir.join("bindings.rs").exists());
            assert!(!dir.join("analysis.json").exists());
        }
        fs::write(dir.join("schema.json"), "{").unwrap();
        let malformed = paired(&mut command(&dir)).assert().code(1);
        assert!(
            String::from_utf8_lossy(&malformed.get_output().stderr)
                .contains("ERROR[input_parse_failed]")
        );
        assert!(
            json(&dir, "report.json")["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["code"] == "ir_parse_failed")
        );
    }

    #[test]
    fn default_process_adapter_keeps_reusable_args_report_bytes() {
        let dir = fixture();
        let args = [
            "pyo3_bindgen".to_owned(),
            "--ir".to_owned(),
            dir.join("schema.json").display().to_string(),
            "--output".to_owned(),
            dir.join("bindings.rs").display().to_string(),
            "--report".to_owned(),
            dir.join("report.json").display().to_string(),
        ];
        pyo3_bindgen_cli::run(pyo3_bindgen_cli::Args::try_parse_from(&args).unwrap()).unwrap();
        let rust = fs::read(dir.join("bindings.rs")).unwrap();
        let report = fs::read(dir.join("report.json")).unwrap();
        let outcome = run_cli_outcome(CliArgs::try_parse_from(&args).unwrap());
        assert_eq!(outcome.exit_class(), ExitClass::Success, "{outcome:#?}");
        assert!(matches!(
            outcome.analysis_delivery(),
            AnalysisDeliveryState::NotRequested
        ));
        assert_eq!(fs::read(dir.join("bindings.rs")).unwrap(), rust);
        assert_eq!(fs::read(dir.join("report.json")).unwrap(), report);
        assert!(outcome.operation_id().starts_with("op:"));
    }

    #[test]
    fn failed_analysis_with_failed_recovery_keeps_both_codes() {
        let dir = fixture();
        pyo3_bindgen::inject_analysis_publication_failure_once(
            TestPublicationFailure::NotPublished,
        );
        pyo3_bindgen::inject_report_publication_failure_once(TestPublicationFailure::NotPublished);
        let outcome = run_cli_outcome(api_args(&dir, &[]));
        let failure = outcome.failure().unwrap();
        assert_eq!(failure.primary().code().as_str(), "analysis_write_failed");
        assert_eq!(failure.related().len(), 1);
        assert_eq!(failure.related()[0].code().as_str(), "report_write_failed");
        assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
        assert!(dir.join("bindings.rs").exists());
        assert!(!dir.join("analysis.json").exists());
        assert!(!dir.join("report.json").exists());
    }
}

#[test]
fn precision_rejection_preserves_both_outputs_and_reports_the_stable_code() {
    let dir = fixture();
    fs::write(dir.join("bindings.rs"), "old Rust").unwrap();
    fs::write(dir.join("analysis.json"), "old analysis").unwrap();
    let result = command(&dir)
        .args([
            "--ir",
            "schema.json",
            "--output",
            "bindings.rs",
            "--analysis",
            "analysis.json",
            "--precision-budget",
            "0",
            "--report",
            "report.json",
        ])
        .assert()
        .code(if cfg!(unix) { 1 } else { 3 });
    assert_eq!((result.get_output().stdout).len(), 0);
    assert!(
        String::from_utf8_lossy(&result.get_output().stderr)
            .contains("ERROR[precision_limit_exceeded]")
    );
    assert_eq!(
        fs::read_to_string(dir.join("bindings.rs")).unwrap(),
        "old Rust"
    );
    assert_eq!(
        fs::read_to_string(dir.join("analysis.json")).unwrap(),
        "old analysis"
    );
    let report = json(&dir, "report.json");
    assert_eq!(report["outputs"], serde_json::json!([]));
    assert_eq!(report["complete"], true);
    assert_eq!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["code"] == "precision_limit_exceeded")
            .count(),
        1,
        "a report carrying the precision error must not duplicate it during CLI failure handling"
    );
}
