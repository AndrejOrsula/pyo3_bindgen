use super::*;

#[test]
fn diagnostic_escaping_keeps_one_line_and_readable_text() {
    assert_eq!(
        crate::escape_diagnostic("path 'ü\"x'\nERROR[forged]\t\u{1b}[31m"),
        "path 'ü\"x'\\nERROR[forged]\\t\\u{1b}[31m"
    );
}

#[test]
fn diagnostic_escaping_shows_bidi_controls_as_text() {
    // A terminal reorders text around these, so a message could hide or forge a code.
    assert_eq!(
        crate::escape_diagnostic(
            "a\u{202a}\u{202b}\u{202c}\u{202d}\u{202e}b\u{2066}\u{2067}\u{2068}\u{2069}c\u{200e}\u{200f}\u{61c}d"
        ),
        "a\\u{202a}\\u{202b}\\u{202c}\\u{202d}\\u{202e}b\\u{2066}\\u{2067}\\u{2068}\\u{2069}c\\u{200e}\\u{200f}\\u{61c}d"
    );
    // Neighbouring format characters that do not reorder text stay as written.
    assert_eq!(
        crate::escape_diagnostic("\u{202f}\u{2065}\u{206a}\u{200d}\u{2060}"),
        "\u{202f}\u{2065}\u{206a}\u{200d}\u{2060}"
    );
}

#[test]
fn rejected_argument_values_cannot_forge_diagnostic_lines() {
    let error = clap::Command::new("probe")
        .arg(clap::Arg::new("mode").long("mode").value_parser(["a", "b"]))
        .try_get_matches_from(["probe", "--mode", "x\nERROR[forged]: injected\r\u{1b}[31m"])
        .unwrap_err();
    let rendered = crate::render_argument_error(&error);
    assert!(
        rendered.lines().all(|line| !line.starts_with("ERROR[")),
        "{rendered}"
    );
    assert!(!rendered.contains(['\r', '\u{1b}']), "{rendered}");
    assert!(rendered.contains("  ERROR[forged]: injected"), "{rendered}");
}

fn artifact_test_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_{name}_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    // Publication reports the resolved path, so the expected paths derived from this directory
    // must be resolved too. On macOS `env::temp_dir()` sits under `/var`, a symlink to
    // `/private/var`, which otherwise makes every delivery-path assertion fail there alone.
    std::fs::canonicalize(&directory).unwrap_or(directory)
}

fn expected_file_publication_exit_class() -> ExitClass {
    if cfg!(unix) {
        ExitClass::Success
    } else {
        ExitClass::PartialPublication
    }
}

fn expected_failure_report_exit_class() -> ExitClass {
    if cfg!(unix) {
        ExitClass::Failure
    } else {
        ExitClass::PartialPublication
    }
}

fn external_ir_cli_args(output: &Path, report: &Path) -> CliArgs {
    let ir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal_ir.json");
    CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--output".to_owned(),
        output.display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap()
}

fn external_ir_report_only_cli_args(report: &Path) -> CliArgs {
    let ir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal_ir.json");
    CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap()
}

fn external_ir_check_cli_args(output: &Path, report: &Path) -> CliArgs {
    let ir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal_ir.json");
    CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--output".to_owned(),
        output.display().to_string(),
        "--check".to_owned(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap()
}

fn external_ir_conditional_cli_args(output: &Path, report: &Path) -> CliArgs {
    let ir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal_ir.json");
    CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--output".to_owned(),
        output.display().to_string(),
        "--write-if-changed".to_owned(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap()
}

#[test]
fn unchanged_output_retains_typed_durability_and_report_failures() {
    let directory = artifact_test_directory("unchanged_failure_receipts");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    let initial = crate::run_cli_detailed(external_ir_cli_args(&output, &report));
    assert_eq!(
        ExitClass::from(&initial),
        expected_file_publication_exit_class()
    );
    let bytes = std::fs::read(&output).unwrap();
    let before = std::fs::metadata(&output).unwrap().modified().unwrap();
    for fault in [
        InjectedOutputWrite::NotPublished,
        InjectedOutputWrite::DirectorySyncFailed,
        InjectedOutputWrite::PlatformUnsupported,
    ] {
        inject_output_write_once(fault);
        let outcome = crate::run_cli_detailed(external_ir_conditional_cli_args(&output, &report));
        let not_accepted = matches!(fault, InjectedOutputWrite::NotPublished);
        assert_eq!(
            ExitClass::from(&outcome),
            if not_accepted {
                expected_failure_report_exit_class()
            } else {
                ExitClass::PartialPublication
            }
        );
        assert_eq!(
            outcome.failure().unwrap().primary.code,
            if not_accepted {
                OperationCode::OutputWriteFailed
            } else {
                OperationCode::OutputDurabilityFailed
            }
        );
        let diagnostic: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        assert_eq!(
            diagnostic["outputs"].as_array().unwrap().len(),
            usize::from(!not_accepted)
        );
        assert_eq!(std::fs::read(&output).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&output).unwrap().modified().unwrap(),
            before
        );
    }
    inject_report_write_failure_once();
    let outcome = crate::run_cli_detailed(external_ir_conditional_cli_args(&output, &report));
    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Published(_)
    ));
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        if cfg!(unix) {
            OperationCode::ReportWriteFailed
        } else {
            OperationCode::OutputDurabilityFailed
        }
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn invalid_reusable_command_has_typed_validation_failure() {
    let args =
        CliArgs::try_parse_from(["pyo3_bindgen", "--module-name", "math", "--check"]).unwrap();

    let outcome = crate::run_cli_detailed(args);

    assert_eq!(ExitClass::from(&outcome), ExitClass::Usage);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::InvalidArguments
    );
}

#[test]
fn invalid_check_command_delivers_distinct_safe_failure_report() {
    let directory = artifact_test_directory("typed_invalid_report");
    let report = directory.join("report.json");
    let args = CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--module-name".to_owned(),
        "math".to_owned(),
        "--check".to_owned(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap();

    let outcome = crate::run_cli_detailed(args);

    assert_eq!(ExitClass::from(&outcome), ExitClass::Usage);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::InvalidArguments
    );
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            ..
        })
    ));
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(report["outputs"], serde_json::json!([]));
    assert_eq!(report["diagnostics"][0]["code"], "invalid_arguments");
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn successful_command_has_complete_typed_delivery_state() {
    let directory = artifact_test_directory("typed_success");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report));

    assert_eq!(
        ExitClass::from(&outcome),
        expected_file_publication_exit_class()
    );
    if cfg!(unix) {
        assert!(outcome.failure().is_none());
    } else {
        assert_eq!(
            outcome.failure().unwrap().primary.code,
            OperationCode::OutputDurabilityFailed
        );
    }
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::OutputFile,
            ..
        })
    ));
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            ..
        })
    ));
    assert!(output.exists());
    assert!(report.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn malformed_input_has_typed_parse_failure_and_report_receipt() {
    let directory = artifact_test_directory("typed_input_parse");
    let ir = directory.join("bad.json");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    std::fs::write(&ir, "{not-json").unwrap();
    let args = CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--output".to_owned(),
        output.display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
    ])
    .unwrap();

    let outcome = crate::run_cli_detailed(args);

    assert_eq!(
        ExitClass::from(&outcome),
        expected_failure_report_exit_class()
    );
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::InputParseFailed
    );
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            ..
        })
    ));
    assert!(!output.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn colliding_artifacts_have_typed_unsafe_path_failure() {
    let directory = artifact_test_directory("typed_unsafe_path");
    let collision = directory.join("same.json");

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&collision, &collision));

    assert_eq!(ExitClass::from(&outcome), ExitClass::Failure);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::UnsafeArtifactPath
    );
    assert!(!collision.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn lock_contention_has_typed_lock_failure() {
    let directory = artifact_test_directory("typed_lock_failure");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    let ir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal_ir.json");
    let _publication = PublicationPlan::snapshot(
        PublicationPolicy::cli(),
        Some(&ir),
        Some(&output),
        Some(&report),
    )
    .unwrap()
    .acquire()
    .unwrap();

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::Failure);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::ArtifactLockFailed
    );
    assert!(!output.exists());
    assert!(!report.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn warning_policy_has_typed_failure_and_no_output_publication() {
    let directory = artifact_test_directory("typed_warning_policy");
    let ir = directory.join("bare.json");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    let mut bare: serde_json::Value =
        serde_json::from_slice(include_bytes!("../../tests/fixtures/minimal_ir.json")).unwrap();
    bare.as_object_mut()
        .unwrap()
        .insert("bare_unknown".to_owned(), serde_json::Value::Bool(true));
    std::fs::write(&ir, serde_json::to_vec(&bare).unwrap()).unwrap();
    let args = CliArgs::try_parse_from(vec![
        "pyo3_bindgen".to_owned(),
        "--ir".to_owned(),
        ir.display().to_string(),
        "--output".to_owned(),
        output.display().to_string(),
        "--report".to_owned(),
        report.display().to_string(),
        "--deny-warnings".to_owned(),
    ])
    .unwrap();

    let outcome = crate::run_cli_detailed(args);

    assert_eq!(
        ExitClass::from(&outcome),
        expected_failure_report_exit_class()
    );
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::WarningPolicyFailed
    );
    assert!(matches!(
        outcome.state().output,
        DeliveryState::NotPublished { .. }
    ));
    assert!(!output.exists());
    assert!(report.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn output_failure_with_recovered_report_is_an_ordinary_typed_failure() {
    let directory = artifact_test_directory("typed_output_failure");
    let output = directory.join("bindings.rs");
    let report_path = directory.join("report.json");
    inject_output_write_once(InjectedOutputWrite::NotPublished);

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report_path));

    assert_eq!(
        ExitClass::from(&outcome),
        expected_failure_report_exit_class()
    );
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::OutputWriteFailed
    );
    assert!(matches!(
        outcome.state().output,
        DeliveryState::NotPublished {
            kind: DeliveryKind::OutputFile,
            ..
        }
    ));
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            ..
        })
    ));
    assert!(!output.exists());
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["outputs"], serde_json::json!([]));
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "output_write_failed")
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn output_success_then_report_failure_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_report_failure");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    inject_report_write_failure_once();

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    let failure = outcome.failure().unwrap();
    if cfg!(unix) {
        assert_eq!(failure.primary.code, OperationCode::ReportWriteFailed);
        assert_eq!((failure.related).len(), 0);
    } else {
        assert_eq!(failure.primary.code, OperationCode::OutputDurabilityFailed);
        assert_eq!(failure.related.len(), 1);
        assert_eq!(failure.related[0].code, OperationCode::ReportWriteFailed);
    }
    let DeliveryState::Published(receipt) = &outcome.state().output else {
        panic!("published output identity must survive report failure")
    };
    let output_bytes = std::fs::read(&output).unwrap();
    let expected_output_path = std::fs::canonicalize(&output).unwrap();
    assert_eq!(receipt.kind, DeliveryKind::OutputFile);
    assert_eq!(
        receipt.path.as_deref(),
        Some(expected_output_path.as_path())
    );
    assert_eq!(receipt.bytes, output_bytes.len());
    assert_eq!(receipt.hash, pyo3_bindgen::stable_hash(&output_bytes));
    assert_eq!(
        receipt.durability,
        if cfg!(unix) {
            DeliveryDurability::DirectorySynchronized
        } else {
            DeliveryDurability::PlatformUnsupported
        }
    );
    assert!(matches!(
        outcome.state().report,
        DeliveryState::NotPublished {
            kind: DeliveryKind::Report,
            ..
        }
    ));
    assert!(!report.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn visible_output_with_directory_sync_failure_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_output_durability");
    let output = directory.join("bindings.rs");
    let report_path = directory.join("report.json");
    inject_output_write_once(InjectedOutputWrite::DirectorySyncFailed);

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report_path));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::OutputDurabilityFailed
    );
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Published(DeliveryReceipt {
            durability: DeliveryDurability::DirectorySyncFailed { .. },
            ..
        })
    ));
    assert!(output.exists());
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            ..
        })
    ));
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report["outputs"].as_array().unwrap().len(), 1);
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "output_durability_failed")
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn visible_report_with_directory_sync_failure_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_report_durability");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    inject_report_directory_sync_failure_once();

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    let failure = outcome.failure().unwrap();
    if cfg!(unix) {
        assert_eq!(failure.primary.code, OperationCode::ReportDurabilityFailed);
        assert_eq!((failure.related).len(), 0);
    } else {
        assert_eq!(failure.primary.code, OperationCode::OutputDurabilityFailed);
        assert_eq!(failure.related.len(), 1);
        assert_eq!(
            failure.related[0].code,
            OperationCode::ReportDurabilityFailed
        );
    }
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::OutputFile,
            ..
        })
    ));
    let DeliveryState::Published(output_receipt) = &outcome.state().output else {
        panic!("published output identity must survive report durability failure")
    };
    assert_eq!(
        output_receipt.durability,
        if cfg!(unix) {
            DeliveryDurability::DirectorySynchronized
        } else {
            DeliveryDurability::PlatformUnsupported
        }
    );
    assert!(matches!(
        outcome.state().report,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            durability: DeliveryDurability::DirectorySyncFailed { .. },
            ..
        })
    ));
    assert!(output.exists());
    assert!(report.exists());
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn visible_output_with_platform_unsupported_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_output_platform_unsupported");
    let output = directory.join("bindings.rs");
    let report = directory.join("report.json");
    inject_output_write_once(InjectedOutputWrite::PlatformUnsupported);

    let outcome = crate::run_cli_detailed(external_ir_cli_args(&output, &report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::OutputDurabilityFailed
    );
    let output_bytes = std::fs::read(&output).unwrap();
    let DeliveryState::Published(receipt) = &outcome.state().output else {
        panic!("published output identity must survive unsupported durability")
    };
    assert_eq!(receipt.kind, DeliveryKind::OutputFile);
    assert_eq!(receipt.path.as_deref(), Some(output.as_path()));
    assert_eq!(receipt.hash, pyo3_bindgen::stable_hash(&output_bytes));
    assert_eq!(receipt.bytes, output_bytes.len());
    assert_eq!(receipt.durability, DeliveryDurability::PlatformUnsupported);
    assert!(report.exists());
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert!(
        report_json["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "output_durability_failed")
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn visible_report_with_platform_unsupported_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_report_platform_unsupported");
    let report = directory.join("report.json");
    inject_report_platform_unsupported_once();

    let outcome = crate::run_cli_detailed(external_ir_report_only_cli_args(&report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::ReportDurabilityFailed
    );
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::StandardOutput,
            ..
        })
    ));
    let DeliveryState::Published(receipt) = &outcome.state().report else {
        panic!("published report identity must survive unsupported durability")
    };
    assert_eq!(receipt.kind, DeliveryKind::Report);
    assert_eq!(receipt.path.as_deref(), Some(report.as_path()));
    assert_eq!(receipt.durability, DeliveryDurability::PlatformUnsupported);
    assert!(report.exists());
    let report_bytes = std::fs::read(&report).unwrap();
    assert_eq!(receipt.hash, pyo3_bindgen::stable_hash(&report_bytes));
    assert_eq!(receipt.bytes, report_bytes.len());
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(report_json["outputs"][0]["kind"], "stdout");
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn check_mode_report_only_platform_unsupported_is_typed_partial_success() {
    let directory = artifact_test_directory("typed_check_report_platform_unsupported");
    let output = directory.join("bindings.rs");
    let initial_report = directory.join("initial-report.json");
    let initial = crate::run_cli_detailed(external_ir_cli_args(&output, &initial_report));
    assert!(output.exists());
    drop(initial);

    let report = directory.join("check-report.json");
    inject_report_platform_unsupported_once();
    let outcome = crate::run_cli_detailed(external_ir_check_cli_args(&output, &report));

    assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary.code,
        OperationCode::ReportDurabilityFailed
    );
    assert!(matches!(
        outcome.state().output,
        DeliveryState::Verified(DeliveryReceipt {
            kind: DeliveryKind::OutputFile,
            durability: DeliveryDurability::NotApplicable,
            ..
        })
    ));
    let DeliveryState::Published(receipt) = &outcome.state().report else {
        panic!("published report identity must survive unsupported durability")
    };
    assert_eq!(receipt.kind, DeliveryKind::Report);
    assert_eq!(receipt.path.as_deref(), Some(report.as_path()));
    assert_eq!(receipt.durability, DeliveryDurability::PlatformUnsupported);
    assert!(output.exists());
    assert!(report.exists());
    let report_bytes = std::fs::read(&report).unwrap();
    assert_eq!(receipt.hash, pyo3_bindgen::stable_hash(&report_bytes));
    assert_eq!(receipt.bytes, report_bytes.len());
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(not(windows))]
fn replace_existing_test_file(staged: &Path, destination: &Path) {
    std::fs::rename(staged, destination).unwrap();
}

#[cfg(windows)]
fn replace_existing_test_file(staged: &Path, destination: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide_path = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>()
    };
    let staged = wide_path(staged);
    let destination = wide_path(destination);
    // SAFETY: both paths are NUL-terminated and live for the duration of the call.
    assert_ne!(
        unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                staged.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0,
        "failed to atomically replace test file: {}",
        io::Error::last_os_error()
    );
}

#[test]
fn ir_snapshot_rejects_atomic_same_path_file_replacement() {
    let directory = artifact_test_directory("ir_atomic_replacement");
    let ir_path = directory.join("schema.json");
    let replacement = directory.join("replacement.json");
    std::fs::write(&ir_path, "original").unwrap();
    std::fs::write(&replacement, "replacement").unwrap();
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();

    replace_existing_test_file(&replacement, &ir_path);
    assert_eq!(std::fs::read_to_string(&ir_path).unwrap(), "replacement");

    let error = snapshot
        .revalidate()
        .expect_err("revalidation must reject a replacement inode at the same pathname");
    assert!(
        error.contains("changed identity during generation"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn ir_open_rejects_atomic_replacement_after_path_revalidation_and_writes_report() {
    let directory = artifact_test_directory("ir_replacement_after_revalidation");
    let ir_path = directory.join("schema.json");
    let replacement = directory.join("replacement.json");
    let report_path = directory.join("report.json");
    std::fs::write(&ir_path, "original").unwrap();
    std::fs::write(&replacement, "replacement").unwrap();
    let mut publication = Request::new(Some(ir_path), None, Some(report_path.clone()), false)
        .start()
        .unwrap();
    let ir_target = publication.ir_target().unwrap();
    publication.revalidate().unwrap();

    replace_existing_test_file(&replacement, ir_target.requested_path());
    let open_error = publication
        .open_ir()
        .expect_err("the opened replacement must not pass the snapshot identity check");
    assert!(matches!(&open_error, IrArtifactOpenError::Revalidation(_)));
    assert!(
        open_error
            .to_string()
            .contains("changed identity during generation"),
        "unexpected error: {open_error}"
    );

    let failure = external_ir_open_failure(&mut publication, open_error);
    assert_eq!(
        failure.operation.code,
        OperationCode::ArtifactRevalidationFailed
    );
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert!(
        report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic["code"] == "artifact_revalidation_failed"),
        "unexpected report: {report}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn ir_snapshot_rejects_file_created_after_missing_snapshot() {
    let directory = artifact_test_directory("ir_created_after_snapshot");
    let ir_path = directory.join("schema.json");
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
    assert!(!snapshot.was_present_at_snapshot());

    std::fs::write(&ir_path, "{}").unwrap();
    let error = snapshot
        .revalidate()
        .expect_err("an IR missing at snapshot must not be accepted if it appears later");
    assert!(
        error.contains("changed identity during generation"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn artifact_revalidation_uses_exact_path_not_collision_key() {
    let lower = PathBuf::from("parent").join("target").join("bindings.rs");
    let upper = PathBuf::from("parent").join("TARGET").join("bindings.rs");

    assert!(
        !artifact_revalidation_identity_matches(&lower, &upper),
        "case-distinct resolved paths must not revalidate as the frozen destination",
    );
    #[cfg(any(unix, windows))]
    assert_eq!(
        artifact_identity_key(&lower).unwrap(),
        artifact_identity_key(&upper).unwrap(),
        "the broader collision/lock key must exercise the distinction",
    );
}

#[test]
fn windows_artifact_component_rejects_forbidden_characters() {
    for component in ["bad<name.rs", "bad/name.rs"] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("contains a Win32-forbidden character")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_control_characters() {
    for control in [0, 1, 0x1f] {
        let component = [u16::from(b'o'), u16::from(b'k'), control];

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("contains a control character")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_trailing_dot_or_space() {
    for component in ["bindings.rs.", "bindings.rs "] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("ends in a dot or space")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_leading_space() {
    for component in [" bindings.rs", " NUL.txt"] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("starts with a space")
        );
    }
}

#[test]
fn windows_artifact_component_rejects_reserved_device_names() {
    for component in [
        "CON",
        "prn.txt",
        "Aux.tar.gz",
        "NUL.json",
        "NUL .txt",
        "COM1.rs",
        "COM1 .rs",
        "com9",
        "COM¹.rs",
        "com²",
        "COM³.log",
        "LPT1.log",
        "lpt9",
        "LPT¹.rs",
        "LPT¹ .json",
        "lpt²",
        "LPT³.log",
        "CONIN$",
        "conout$.txt",
    ] {
        let component = component.encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("uses a reserved DOS device name")
        );
    }

    for component in ["console.rs", "COM0.rs", "COM10.rs", "LPT0", "LPT10"] {
        let component = component.encode_utf16().collect::<Vec<_>>();
        assert_eq!(validate_windows_artifact_component(&component), Ok(()));
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_validates_missing_parent_components() {
    assert!(validate_windows_artifact_path(Path::new(r"valid\invalid.\bindings.rs")).is_err());
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_rejects_non_filesystem_namespaces() {
    for path in [
        r"\\.\NUL",
        r"\\.\pipe\bindings.rs",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("unsupported Windows path namespace"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn ir_snapshot_rejects_non_filesystem_namespace_before_lookup() {
    let requested = Path::new(r"\\.\NUL");
    let invocation_directory = std::env::current_dir().unwrap();
    let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, requested, &invocation_directory)
        .expect_err("the device namespace must be rejected");

    assert!(
        error.contains("unsupported Windows path namespace"),
        "unexpected error: {error}"
    );
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_allows_absolute_disk_and_unc_namespaces() {
    for path in [
        r"C:\generated\bindings.rs",
        r"\\?\C:\generated\bindings.rs",
        r"\\server\share\generated\bindings.rs",
        r"\\?\UNC\server\share\generated\bindings.rs",
    ] {
        assert_eq!(
            validate_windows_artifact_path(Path::new(path)),
            Ok(()),
            "unexpected rejection for {path}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_verbatim_paths_reject_relative_components() {
    for path in [
        r"\\?\C:\generated\.\bindings.rs",
        r"\\?\C:\generated\..\bindings.rs",
        r"\\?\UNC\server\share\generated\.\bindings.rs",
        r"\\?\UNC\server\share\generated\..\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("relative component") && error.contains("verbatim"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_ordinary_paths_keep_relative_component_and_separator_semantics() {
    for path in [
        r"C:\generated\.\bindings.rs",
        r"C:\generated\..\bindings.rs",
        r"\\server\share\generated\.\bindings.rs",
        r"\\server\share\generated\..\bindings.rs",
        r"C:\generated/bindings.rs",
        r"\\server\share/generated/bindings.rs",
    ] {
        assert_eq!(
            validate_windows_artifact_path(Path::new(path)),
            Ok(()),
            "unexpected rejection for {path}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_verbatim_paths_reject_forward_slashes() {
    for path in [
        r"\\?\C:\generated/bindings.rs",
        r"\\?\UNC\server\share\generated/bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("Win32-forbidden character"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_rejects_drive_relative_names() {
    let error = validate_windows_artifact_path(Path::new(r"C:generated\bindings.rs")).unwrap_err();
    assert!(
        error.contains("drive-relative"),
        "unexpected error: {error}"
    );
}

#[cfg(windows)]
#[test]
fn windows_artifact_path_validates_unc_authority_components() {
    for path in [
        r"\\server.\share\bindings.rs",
        r"\\server\share.\bindings.rs",
    ] {
        let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
        assert!(
            error.contains("UNC") && error.contains("ends in a dot or space"),
            "unexpected error for {path}: {error}"
        );
    }
}

#[cfg(windows)]
#[test]
fn windows_artifact_identity_uses_ordinal_upcase_without_loss() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let sigma = Path::new(r"C:\generated\Σ.rs");
    let final_sigma = Path::new(r"C:\generated\ς.rs");
    assert_eq!(
        artifact_identity_key(sigma).unwrap(),
        artifact_identity_key(final_sigma).unwrap()
    );

    let dotted_capital_i = Path::new("C:\\generated\\İ.rs");
    let decomposed_lower_i = Path::new("C:\\generated\\i\u{307}.rs");
    assert_ne!(
        artifact_identity_key(dotted_capital_i).unwrap(),
        artifact_identity_key(decomposed_lower_i).unwrap()
    );

    let first = PathBuf::from(OsString::from_wide(&[
        u16::from(b'C'),
        u16::from(b':'),
        u16::from(b'\\'),
        0xd800,
        u16::from(b'.'),
        u16::from(b'r'),
        u16::from(b's'),
    ]));
    let second = PathBuf::from(OsString::from_wide(&[
        u16::from(b'C'),
        u16::from(b':'),
        u16::from(b'\\'),
        0xd801,
        u16::from(b'.'),
        u16::from(b'r'),
        u16::from(b's'),
    ]));
    assert_ne!(
        artifact_identity_key(&first).unwrap(),
        artifact_identity_key(&second).unwrap()
    );
}

#[cfg(windows)]
#[test]
fn windows_file_identity_preserves_the_full_128_bit_file_id() {
    let lower_half = 0x0123_4567_89ab_cdef_u64.to_le_bytes();
    let mut first = [0_u8; 16];
    first[..8].copy_from_slice(&lower_half);
    let mut second = first;
    second[15] = 1;

    assert_ne!(
        windows_file_id_identity(7, &first),
        windows_file_id_identity(7, &second),
        "ReFS file IDs that share their legacy 64-bit prefix must remain distinct"
    );
    assert_ne!(
        windows_file_id_identity(7, &first),
        windows_file_id_identity(8, &first),
        "the full 64-bit volume serial is part of the identity"
    );
    assert!(windows_legacy_file_identity_is_sound(
        &"NTFS".encode_utf16().collect::<Vec<_>>()
    ));
    assert!(
        !windows_legacy_file_identity_is_sound(&"ReFS".encode_utf16().collect::<Vec<_>>()),
        "the legacy 64-bit fallback must never be used for ReFS"
    );
}

#[cfg(windows)]
#[test]
fn windows_full_path_lexically_collapses_parent_components() {
    let directory = artifact_test_directory("windows_full_path_parent");
    let nested = directory.join("nested");
    std::fs::create_dir_all(&nested).unwrap();

    let normalized =
        windows_lexically_normalized_absolute_path(&nested.join("..").join("bindings.rs")).unwrap();
    assert_eq!(normalized, directory.join("bindings.rs"));

    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn windows_artifact_identity_folds_parent_before_following_reparse_points() {
    use std::os::windows::fs::symlink_dir;

    let directory = artifact_test_directory("windows_reparse_parent_identity");
    let work = directory.join("work");
    let deep = directory.join("target").join("deep");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&deep).unwrap();
    let link = work.join("link");
    if let Err(error) = symlink_dir(&deep, &link) {
        let _ = std::fs::remove_dir_all(directory);
        if error.kind() == io::ErrorKind::PermissionDenied {
            return;
        }
        panic!("failed to create Windows directory symlink fixture: {error}");
    }

    let through_reparse = artifact_identity_path(&link.join("..").join("bindings.rs")).unwrap();
    let lexical_target = artifact_identity_path(&work.join("bindings.rs")).unwrap();
    assert_eq!(
        through_reparse, lexical_target,
        "ordinary Win32 `..` must be consumed before the reparse point is traversed"
    );

    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn test_parser_all() {
    // Arrange
    let input = ["", "-m", "os", "--output", "bindings.rs"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert_eq!(args.module_names, ["os"]);
    assert_eq!(args.output, Some("bindings.rs".into()));
}

#[test]
fn test_parser_short() {
    // Arrange
    let input = ["", "-m", "sys"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert_eq!(args.module_names, ["sys"]);
}

#[test]
fn test_parser_long() {
    // Arrange
    let input = ["", "--module-name", "io"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert_eq!(args.module_names, ["io"]);
}

#[test]
fn test_parser_multiple() {
    // Arrange
    let input = ["", "-m", "os", "sys", "--module-name", "io"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert_eq!(args.module_names, ["os", "sys", "io"]);
}

#[test]
fn test_parser_ir_only() {
    // Arrange
    let input = ["", "--ir", "schema.json", "--output", "bindings.rs"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert_eq!(args.ir, Some("schema.json".into()));
    assert_eq!((args.module_names).len(), 0);
}

#[test]
fn test_parser_ir_and_module_conflict() {
    // Arrange
    let input = ["", "--ir", "schema.json", "-m", "os"];

    // Act
    let result = Args::try_parse_from(input);

    // Assert (`--ir` and `-m` are mutually exclusive)
    assert!(result.is_err());
}

#[test]
fn test_parser_neither_ir_nor_module_errors() {
    // Arrange
    let input = ["", "--output", "bindings.rs"];

    // Act
    let result = Args::try_parse_from(input);

    // Assert (one of `--ir` / `-m` is required)
    assert!(result.is_err());
}

#[test]
fn test_parser_no_inherent_forwarders_and_lenient_ir() {
    // Arrange
    let input = [
        "",
        "--ir",
        "schema.json",
        "--no-inherent-forwarders",
        "--lenient-ir",
    ];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert!(args.no_inherent_forwarders);
    assert!(args.lenient_ir);
}

#[test]
fn test_parser_lenient_ir_conflicts_with_live_modules() {
    // `--lenient-ir` is external-IR-only, so it cannot combine with live `-m` modules
    // (and without `-m` the `--ir`-less form is rejected by `required_unless_present`).
    let input = ["", "-m", "os", "--lenient-ir"];

    // Act
    let result = Args::try_parse_from(input);

    // Assert
    assert!(result.is_err());
}

#[test]
fn test_parser_enum_class_fallback() {
    // Arrange
    let input = ["", "--ir", "schema.json", "--enum-class-fallback"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert!(args.enum_class_fallback);
}

#[test]
fn test_parser_enum_class_fallback_conflicts_with_live_modules() {
    // `--enum-class-fallback` is external-IR-only, so it cannot combine with live `-m`
    // modules (the live path already falls back rather than aborting).
    let input = ["", "-m", "os", "--enum-class-fallback"];

    // Act
    let result = Args::try_parse_from(input);

    // Assert
    assert!(result.is_err());
}

#[test]
fn test_parser_enum_string_backed() {
    // Arrange
    let input = ["", "--ir", "schema.json", "--enum-string-backed"];

    // Act
    let args = Args::parse_from(input);

    // Assert
    assert!(args.enum_string_backed);
}

#[test]
fn test_parser_enum_string_backed_conflicts_with_live_modules() {
    // `--enum-string-backed` is external-IR-only (RNA enum properties are strings, and
    // the live path introspects real Python enum classes), so it cannot combine with
    // live `-m` modules.
    let input = ["", "-m", "os", "--enum-string-backed"];

    // Act
    let result = Args::try_parse_from(input);

    // Assert
    assert!(result.is_err());
}

#[test]
fn ir_snapshot_rejects_directories_and_revalidation_rechecks_file_type() {
    let directory = artifact_test_directory("ir_regular_file_test");
    let ir_path = directory.join("schema.json");

    let directory_error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &directory, &directory)
        .expect_err("a directory must not be accepted as IR");
    assert!(
        directory_error.contains("does not resolve to a regular file"),
        "unexpected error: {directory_error}"
    );

    std::fs::write(&ir_path, "{}").unwrap();
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
    std::fs::remove_file(&ir_path).unwrap();
    std::fs::create_dir(&ir_path).unwrap();

    let revalidation_error = snapshot
        .revalidate()
        .expect_err("revalidation must reject a non-file replacement");
    assert!(
        revalidation_error.contains("does not resolve to a regular file"),
        "unexpected error: {revalidation_error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn ir_snapshot_allows_file_symlinks_but_rejects_fifos_without_opening() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let directory = artifact_test_directory("ir_input_kind_test");
    let target = directory.join("schema.json");
    let alias = directory.join("schema-alias.json");
    let fifo = directory.join("schema.fifo");
    std::fs::write(&target, "{}").unwrap();
    symlink(&target, &alias).unwrap();

    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &alias, &directory).unwrap();
    assert_eq!(snapshot.resolved(), target.canonicalize().unwrap());
    snapshot.revalidate().unwrap();

    let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: `fifo_c` is a NUL-terminated path and the mode is valid.
    assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
    let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &fifo, &directory)
        .expect_err("a FIFO must not be accepted as IR");
    assert!(
        error.contains("does not resolve to a regular file"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn ir_revalidation_rejects_invalid_raw_traversal_with_unchanged_canonical_identity() {
    use std::os::unix::fs::symlink;

    let directory = artifact_test_directory("ir_raw_traversal_revalidation");
    let request = directory.join("request");
    let target = directory.join("target");
    let deep = target.join("deep");
    let link = request.join("link");
    std::fs::create_dir_all(&request).unwrap();
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(target.join("file"), "not a directory").unwrap();
    std::fs::write(target.join("schema.json"), "{}").unwrap();
    symlink(&deep, &link).unwrap();

    let requested_ir = link.join("..").join("schema.json");
    let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &requested_ir, &directory).unwrap();
    let original_identity = snapshot.resolved().to_owned();

    std::fs::remove_file(&link).unwrap();
    symlink(target.join("file"), &link).unwrap();
    assert_eq!(
        artifact_identity_path(&requested_ir).unwrap(),
        original_identity,
        "canonical identity alone cannot expose the invalid raw traversal"
    );

    let error = snapshot
        .revalidate()
        .expect_err("raw traversal through a regular file must be rejected");
    assert!(
        error.contains("Failed to inspect --ir path"),
        "unexpected error: {error}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(unix)]
#[test]
fn post_open_ir_revalidation_failure_writes_requested_report() {
    use std::os::unix::fs::symlink;

    let directory = artifact_test_directory("ir_post_open_revalidation_report");
    let request = directory.join("request");
    let target = directory.join("target");
    let deep = target.join("deep");
    let link = request.join("link");
    let report = directory.join("report.json");
    std::fs::create_dir_all(&request).unwrap();
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(target.join("file"), "not a directory").unwrap();
    std::fs::write(target.join("schema.json"), "{}").unwrap();
    symlink(&deep, &link).unwrap();

    let requested_ir = link.join("..").join("schema.json");
    let publication = PublicationPlan::snapshot(
        PublicationPolicy::cli(),
        Some(&requested_ir),
        None,
        Some(&report),
    )
    .unwrap()
    .acquire()
    .unwrap();
    let _opened = publication.open_ir().unwrap();

    // Model the path changing after the raw file was opened but before the
    // whole artifact set is revalidated. Canonical identity remains unchanged,
    // while actual OS traversal through a regular file now fails with ENOTDIR.
    std::fs::remove_file(&link).unwrap();
    symlink(target.join("file"), &link).unwrap();
    let error = revalidate_ir_artifacts_for_read(&publication)
        .expect_err("post-open raw-path failure must abort the IR read");
    assert!(
        error.contains("Failed to read IR file") && error.contains("Failed to inspect --ir"),
        "unexpected error: {error}"
    );
    let report =
        std::fs::read_to_string(&report).expect("the requested IR failure report must be written");
    assert!(
        report.contains("\"code\": \"artifact_revalidation_failed\"")
            && report.contains("Failed to read IR file"),
        "unexpected failure report: {report}"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn artifact_lock_filename_is_portable() {
    let path = artifact_lock_path(b"artifact identity").unwrap();
    let file_name = path.file_name().unwrap().to_string_lossy();
    assert!(!file_name.contains(':'));
    assert!(file_name.ends_with(".lock"));
}

#[cfg(any(unix, windows))]
#[test]
fn artifact_lock_keys_share_existing_file_identity_across_hardlinks() {
    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_hardlink_lock_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let first = directory.join("first.rs");
    let second = directory.join("second.rs");
    std::fs::write(&first, "same inode").unwrap();
    std::fs::hard_link(&first, &second).unwrap();
    let first = ArtifactPath::snapshot(ArtifactPathKind::Output, &first, &directory).unwrap();
    let second = ArtifactPath::snapshot(ArtifactPathKind::Output, &second, &directory).unwrap();

    let first_keys = artifact_lock_keys(&first).unwrap();
    let second_keys = artifact_lock_keys(&second).unwrap();
    assert!(
        first_keys
            .iter()
            .any(|first| second_keys.iter().any(|second| first == second)),
        "hardlink aliases must share at least one cross-process lock key"
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[test]
fn unix_artifact_identity_conservatively_folds_case_and_unicode_normalization() {
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/Bindings.rs")),
        conservative_casefold_identity_key(Path::new("/generated/bindings.rs"))
    );
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/\u{e9}.rs")),
        conservative_casefold_identity_key(Path::new("/generated/e\u{301}.rs"))
    );
    assert_eq!(
        conservative_casefold_identity_key(Path::new("/generated/\u{3a3}.rs")),
        conservative_casefold_identity_key(Path::new("/generated/\u{3c2}.rs"))
    );
}

#[cfg(unix)]
#[test]
fn artifact_lock_refuses_symlink_files() {
    use std::os::unix::fs::symlink;

    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_lock_symlink_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let target = directory.join("target");
    let lock = directory.join("lock");
    std::fs::write(&target, "must stay unchanged").unwrap();
    symlink(&target, &lock).unwrap();

    assert!(open_artifact_lock(&lock).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "must stay unchanged",
    );
    let _ = std::fs::remove_dir_all(directory);
}

#[cfg(windows)]
#[test]
fn artifact_lock_refuses_windows_reparse_points() {
    use std::os::windows::fs::symlink_file;

    let directory = std::env::temp_dir().join(format!(
        "pyo3_bindgen_lock_symlink_test_{}_{}",
        std::process::id(),
        LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let target = directory.join("target");
    let lock = directory.join("lock");
    std::fs::write(&target, "must stay unchanged").unwrap();
    if let Err(error) = symlink_file(&target, &lock) {
        let _ = std::fs::remove_dir_all(directory);
        if error.kind() == io::ErrorKind::PermissionDenied {
            return;
        }
        panic!("failed to create Windows symlink fixture: {error}");
    }

    assert!(open_artifact_lock(&lock).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "must stay unchanged",
    );
    let _ = std::fs::remove_dir_all(directory);
}
