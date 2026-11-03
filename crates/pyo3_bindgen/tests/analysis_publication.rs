#![allow(clippy::unwrap_used)]
use pyo3_bindgen::analysis::{AnalysisOutput, AnalysisOutputOptions};
use pyo3_bindgen::publication::{AnalysisDeliveryState, ExitClass, Request};
use pyo3_bindgen::{ArtifactStatus, Codegen};
#[cfg(unix)]
use pyo3_bindgen::{ArtifactUpdate, DeliveryState};
use std::fs;

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

fn generated() -> AnalysisOutput {
    Codegen::default()
        .modules_from_ir(pyo3_bindgen::SchemaIr {
            modules: vec![pyo3_bindgen::ModuleIr {
                name: "paired".into(),
                docstring: None,
                is_package: false,
                classes: Vec::new(),
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: Vec::new(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            }],
        })
        .unwrap()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap()
}

#[cfg(unix)]
#[test]
fn paired_publication_retains_individual_receipts_and_legacy_state() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-pair");
    let rust = directory.path().join("bindings.rs");
    let report = directory.path().join("report.json");
    let analysis = directory.path().join("analysis.json");
    let generated = generated();
    let mut session = Request::new(None, Some(rust.clone()), Some(report.clone()), false)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    session.publish_output(&generated).unwrap();
    assert!(
        session
            .publish_report(&generated.analyzed().generated().report)
            .is_none()
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::Success);
    assert_eq!(outcome.output_update(), Some(ArtifactUpdate::Replaced));
    assert_eq!(
        outcome.operation_id(),
        generated.analyzed().analysis().operation_id()
    );
    let AnalysisDeliveryState::Published(receipt) = outcome.analysis_delivery() else {
        panic!("missing analysis receipt")
    };
    assert_eq!(receipt.path(), analysis);
    assert_eq!(receipt.hash(), generated.sidecar().hash());
    assert_eq!(
        fs::read(&rust).unwrap(),
        generated.analyzed().generated().artifact.bytes()
    );
    assert_eq!(fs::read(&analysis).unwrap(), generated.sidecar().bytes());
    let legacy = outcome.into_legacy_outcome();
    assert_eq!(ExitClass::from(&legacy), ExitClass::Success);
    assert!(matches!(legacy.state().output, DeliveryState::Published(_)));
    let DeliveryState::Published(receipt) = &legacy.state().report else {
        panic!("missing report receipt")
    };
    assert_eq!(receipt.path.as_ref(), Some(&report));
}

#[test]
fn paired_check_cannot_accept_only_current_rust() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-check");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    let generated = generated();
    fs::write(&rust, generated.analyzed().generated().artifact.bytes()).unwrap();
    fs::write(&analysis, b"drift").unwrap();
    let mut session = Request::new(None, Some(rust.clone()), None, true)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    let status = session.check_output(&generated, true).unwrap();
    assert_eq!(status.output(), ArtifactStatus::Current);
    assert_eq!(status.analysis(), ArtifactStatus::Drifted);
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::Usage);
    assert!(outcome.failure().is_some());
    assert_eq!(fs::read(&analysis).unwrap(), b"drift");
    assert_eq!(
        fs::read(&rust).unwrap(),
        generated.analyzed().generated().artifact.bytes()
    );
}

#[cfg(all(unix, feature = "__internal-test-hooks"))]
#[test]
fn sidecar_failure_after_rust_is_retained_without_repeating_the_returned_error() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-partial");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    fs::write(&analysis, b"retained").unwrap();
    let generated = generated();
    let mut session = Request::new(None, Some(rust.clone()), None, false)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    pyo3_bindgen::inject_analysis_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::NotPublished,
    );
    assert_eq!(
        session
            .publish_output(&generated)
            .unwrap_err()
            .code()
            .as_str(),
        "analysis_write_failed"
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary().code().as_str(),
        "analysis_write_failed"
    );
    assert_eq!(
        fs::read(&rust).unwrap(),
        generated.analyzed().generated().artifact.bytes()
    );
    assert_eq!(fs::read(&analysis).unwrap(), b"retained");
    let legacy = outcome.into_legacy_outcome();
    assert_eq!(ExitClass::from(&legacy), ExitClass::PartialPublication);
    assert_eq!(
        legacy.failure().unwrap().primary.code.as_str(),
        "output_write_failed"
    );
    assert!(matches!(legacy.state().report, DeliveryState::NotRequested));
}

#[test]
fn stdout_prefix_failure_prevents_analysis_delivery() {
    use std::io::{self, Write};

    struct Prefix(Vec<u8>);
    impl Write for Prefix {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                let count = bytes.len().min(3);
                self.0.extend_from_slice(&bytes[..count]);
                Ok(count)
            } else {
                Err(io::Error::other("writer failed after prefix"))
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-stdout");
    let analysis = directory.path().join("analysis.json");
    let generated = generated();
    let mut session = Request::new(None, None, None, false)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    let mut writer = Prefix(Vec::new());
    let failure = session.write_stdout(&generated, &mut writer).unwrap_err();
    assert_eq!(failure.code().as_str(), "output_publication_uncertain");
    assert_eq!(
        writer.0,
        &generated.analyzed().generated().artifact.bytes()[..3]
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
    assert!(!analysis.exists());
    assert!(matches!(
        outcome.analysis_delivery(),
        AnalysisDeliveryState::NotPublished { .. }
    ));
}

#[cfg(all(unix, feature = "__internal-test-hooks"))]
#[test]
fn recovering_an_attempt_failure_reports_it_once() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-recovery");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    let report = directory.path().join("report.json");
    let generated = generated();
    let mut session = Request::new(None, Some(rust), Some(report.clone()), false)
        .with_analysis(analysis)
        .start()
        .unwrap();
    pyo3_bindgen::inject_analysis_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::NotPublished,
    );
    let failure = session.publish_output(&generated).unwrap_err();
    let outcome = session.finish_failure(failure, generated.analyzed().generated().report.clone());
    assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
    let failure = outcome.failure().unwrap();
    assert_eq!(failure.primary().code().as_str(), "analysis_write_failed");
    assert!(
        failure.related().is_empty(),
        "same attempt failure was recorded twice"
    );
    let legacy = outcome.into_legacy_outcome();
    assert_eq!((legacy.failure().unwrap().related).len(), 0);
    assert!(matches!(legacy.state().report, DeliveryState::Published(_)));
    assert!(report.is_file());
}

#[cfg(unix)]
#[test]
fn unchanged_rust_still_delivers_analysis_and_guards_preserve_receipts() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-unchanged");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    let generated = generated();
    fs::write(&rust, generated.analyzed().generated().artifact.bytes()).unwrap();
    fs::write(&analysis, b"old sidecar").unwrap();
    fs::set_permissions(&analysis, fs::Permissions::from_mode(0o640)).unwrap();
    let before = fs::metadata(&rust).unwrap();
    let mut session = Request::new(None, Some(rust.clone()), None, false)
        .with_write_if_changed(true)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    assert_eq!(
        session
            .write_stdout(&generated, &mut Vec::new())
            .unwrap_err()
            .code()
            .as_str(),
        "invalid_arguments"
    );
    session.publish_output(&generated).unwrap();
    assert_eq!(
        session
            .publish_output(&generated)
            .unwrap_err()
            .code()
            .as_str(),
        "invalid_arguments"
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::Success);
    assert_eq!(outcome.output_update(), Some(ArtifactUpdate::Unchanged));
    assert!(matches!(
        outcome.analysis_delivery(),
        AnalysisDeliveryState::Published(_)
    ));
    assert_eq!(fs::read(&analysis).unwrap(), generated.sidecar().bytes());
    assert_eq!(fs::metadata(&analysis).unwrap().mode() & 0o777, 0o640);
    let after = fs::metadata(&rust).unwrap();
    assert_eq!(before.ino(), after.ino());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(before.mode(), after.mode());
}

#[test]
fn paired_checks_require_acceptance_and_both_existing_files() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-current-check");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    let generated = generated();
    fs::write(&rust, generated.analyzed().generated().artifact.bytes()).unwrap();
    fs::write(&analysis, generated.sidecar().bytes()).unwrap();
    for accepted in [false, true] {
        let mut session = Request::new(None, Some(rust.clone()), None, true)
            .with_analysis(analysis.clone())
            .start()
            .unwrap();
        let checked = session.check_output(&generated, accepted).unwrap();
        assert_eq!(checked.output(), ArtifactStatus::Current);
        assert_eq!(checked.analysis(), ArtifactStatus::Current);
        let outcome = session.finish();
        assert_eq!(
            outcome.exit_class(),
            if accepted {
                ExitClass::Success
            } else {
                ExitClass::Usage
            }
        );
        assert_eq!(
            matches!(
                outcome.analysis_delivery(),
                AnalysisDeliveryState::Verified(_)
            ),
            accepted
        );
    }
    fs::remove_file(&analysis).unwrap();
    let mut session = Request::new(None, Some(rust), None, true)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    assert_eq!(
        session
            .check_output(&generated, true)
            .unwrap_err()
            .code()
            .as_str(),
        "analysis_check_failed"
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::Failure);
    assert_eq!(
        outcome.failure().unwrap().primary().code().as_str(),
        "analysis_check_failed"
    );
    assert!(!analysis.exists());
}

#[cfg(unix)]
#[test]
fn rejection_recovery_preserves_correlation_and_respects_analysis_aliases() {
    use pyo3_bindgen::GenerationReport;
    use pyo3_bindgen::publication::{OperationCode, OperationFailure};
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-rejected-request");
    let report = directory.path().join("report.json");
    let analysis = directory.path().join("analysis.json");
    let report_data = GenerationReport {
        operation_id: Some("rejected-operation".into()),
        ..GenerationReport::empty()
    };
    let failure = OperationFailure::new(OperationCode::InvalidArguments, "check requires output");
    let outcome = Request::new(None, None, Some(report.clone()), true)
        .with_analysis(analysis.clone())
        .reject_with_report(failure.clone().into(), report_data.clone());
    assert_eq!(outcome.exit_class(), ExitClass::Usage);
    assert_eq!(outcome.operation_id(), "rejected-operation");
    assert!(report.is_file());
    assert!(!analysis.exists());
    let retained = fs::read(&report).unwrap();
    let outcome = Request::new(None, None, Some(report.clone()), true)
        .with_analysis(report.clone())
        .reject_with_report(failure.into(), report_data);
    assert_eq!(outcome.exit_class(), ExitClass::Usage);
    assert_eq!(outcome.operation_id(), "rejected-operation");
    assert_eq!((outcome.failure().unwrap().related()).len(), 0);
    assert_eq!(fs::read(&report).unwrap(), retained);

    let request = Request::new(None, None, None, true).with_analysis(analysis.clone());
    let Err(outcome) = request.start() else {
        panic!("check without Rust target accepted")
    };
    assert_eq!(
        outcome.failure().unwrap().primary().code().as_str(),
        "invalid_arguments"
    );
    let outcome = Request::new(None, None, None, false)
        .with_analysis(analysis)
        .start()
        .unwrap()
        .finish();
    assert_eq!(outcome.exit_class(), ExitClass::Usage);
    assert_eq!(
        outcome.failure().unwrap().primary().code().as_str(),
        "invalid_arguments"
    );
}

#[cfg(all(unix, feature = "__internal-test-hooks"))]
#[test]
fn primary_and_sidecar_durability_failures_keep_distinct_receipts() {
    use pyo3_bindgen::{DeliveryDurability, TestPublicationFailure};
    let generated = generated();
    for primary in [false, true] {
        let directory = bounded_consumer::ConsumerWorkspace::new("analysis-durability");
        let rust = directory.path().join("bindings.rs");
        let analysis = directory.path().join("analysis.json");
        let mut session = Request::new(None, Some(rust.clone()), None, false)
            .with_analysis(analysis.clone())
            .start()
            .unwrap();
        if primary {
            pyo3_bindgen::inject_output_publication_failure_once(
                TestPublicationFailure::DirectorySyncFailed,
            );
        } else {
            pyo3_bindgen::inject_analysis_publication_failure_once(
                TestPublicationFailure::PlatformUnsupported,
            );
        }
        let failure = session.publish_output(&generated).unwrap_err();
        assert_eq!(
            failure.code().as_str(),
            if primary {
                "output_durability_failed"
            } else {
                "analysis_durability_failed"
            }
        );
        // An invalid retry cannot erase the retained failure, correlation or receipt.
        assert!(
            session.publish_output(&generated).is_err(),
            "a failed sidecar publication must reject retries"
        );
        let outcome = session.finish();
        assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
        assert_eq!(
            outcome.operation_id(),
            generated.analyzed().analysis().operation_id()
        );
        assert_eq!(
            fs::read(&rust).unwrap(),
            generated.analyzed().generated().artifact.bytes()
        );
        if primary {
            assert!(!analysis.exists());
            assert!(matches!(
                outcome.analysis_delivery(),
                AnalysisDeliveryState::NotPublished { .. }
            ));
        } else {
            assert_eq!(fs::read(&analysis).unwrap(), generated.sidecar().bytes());
            let AnalysisDeliveryState::Published(receipt) = outcome.analysis_delivery() else {
                panic!("lost sidecar receipt")
            };
            assert_eq!(
                receipt.durability(),
                &DeliveryDurability::PlatformUnsupported
            );
        }
        assert_eq!(
            ExitClass::from(&outcome.into_legacy_outcome()),
            ExitClass::PartialPublication
        );
    }
}

#[cfg(all(unix, feature = "__internal-test-hooks"))]
#[test]
fn report_failure_preserves_both_published_artifacts() {
    let directory = bounded_consumer::ConsumerWorkspace::new("analysis-report-failure");
    let rust = directory.path().join("bindings.rs");
    let analysis = directory.path().join("analysis.json");
    let report = directory.path().join("report.json");
    let generated = generated();
    let mut session = Request::new(None, Some(rust.clone()), Some(report.clone()), false)
        .with_analysis(analysis.clone())
        .start()
        .unwrap();
    session.publish_output(&generated).unwrap();
    pyo3_bindgen::inject_report_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::NotPublished,
    );
    assert!(
        session
            .publish_report(&generated.analyzed().generated().report)
            .is_some()
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
    assert_eq!(
        outcome.failure().unwrap().primary().code().as_str(),
        "report_write_failed"
    );
    assert!(matches!(
        outcome.analysis_delivery(),
        AnalysisDeliveryState::Published(_)
    ));
    assert_eq!(
        fs::read(&rust).unwrap(),
        generated.analyzed().generated().artifact.bytes()
    );
    assert_eq!(fs::read(&analysis).unwrap(), generated.sidecar().bytes());
    assert!(!report.exists());
    assert_eq!(
        ExitClass::from(&outcome.into_legacy_outcome()),
        ExitClass::PartialPublication
    );
}
