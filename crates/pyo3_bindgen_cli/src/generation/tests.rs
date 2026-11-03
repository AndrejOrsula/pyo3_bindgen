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
