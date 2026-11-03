#![allow(clippy::unwrap_used)]
use pyo3_bindgen::analysis::AnalysisOutputOptions;
use pyo3_bindgen::publication::{
    AnalysisDeliveryState, Request, SemanticDeliveryState, SemanticRequest,
};
use pyo3_bindgen::selection::{SelectionOptions, SelectionOutput, SelectionOutputOptions};
use pyo3_bindgen::{ArtifactStatus, Codegen, DeliveryState, ExitClass};
use std::fs;
use std::io::{self, Write};
use std::path::Path;

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

fn generated(analysis: bool) -> SelectionOutput {
    let mut options = SelectionOutputOptions::default();
    if analysis {
        options = options.with_analysis(AnalysisOutputOptions::default());
    }
    Codegen::default()
        .with_selection(SelectionOptions::new(["paired"]))
        .unwrap()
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
        .generate_artifact_with_selection_output(options)
        .unwrap()
}

fn request(root: &Path, check: bool) -> SemanticRequest {
    Request::new(None, Some(root.join("bindings.rs")), None, check)
        .with_semantic_manifest(root.join("semantic.json"))
        .with_analysis(root.join("analysis.json"))
}

fn write_bundle(root: &Path, output: &SelectionOutput) {
    fs::write(
        root.join("bindings.rs"),
        output.selected().generated().artifact.bytes(),
    )
    .unwrap();
    fs::write(
        root.join("semantic.json"),
        output.selected().manifest_artifact().bytes(),
    )
    .unwrap();
    fs::write(
        root.join("analysis.json"),
        output.analysis_artifact().unwrap().bytes(),
    )
    .unwrap();
}

#[test]
fn every_requested_role_must_be_distinct() {
    for left in 0..5 {
        for right in left + 1..5 {
            let directory = bounded_consumer::ConsumerWorkspace::new("semantic-path-pair");
            let mut paths: Vec<_> = (0..5)
                .map(|index| directory.path().join(format!("role-{index}")))
                .collect();
            paths[right] = paths[left].clone();
            let result = Request::new(
                Some(paths[0].clone()),
                Some(paths[1].clone()),
                Some(paths[2].clone()),
                false,
            )
            .with_semantic_manifest(paths[3].clone())
            .with_analysis(paths[4].clone())
            .start();
            let error = result.expect_err("aliased roles were accepted");
            assert_eq!(
                error.failure().unwrap().primary().code().as_str(),
                "unsafe_artifact_path"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn hard_links_and_symlinks_cannot_alias_the_manifest() {
    use std::os::unix::fs::symlink;
    for other in ["input.json", "bindings.rs", "report.json", "analysis.json"] {
        let directory = bounded_consumer::ConsumerWorkspace::new("semantic-hardlink");
        let root = directory.path();
        fs::write(root.join(other), b"sentinel").unwrap();
        fs::hard_link(root.join(other), root.join("semantic.json")).unwrap();
        let result = Request::new(
            Some(root.join("input.json")),
            Some(root.join("bindings.rs")),
            Some(root.join("report.json")),
            false,
        )
        .with_semantic_manifest(root.join("semantic.json"))
        .with_analysis(root.join("analysis.json"))
        .start();
        assert!(result.is_err());
        assert_eq!(fs::read(root.join(other)).unwrap(), b"sentinel");
    }
    let directory = bounded_consumer::ConsumerWorkspace::new("semantic-symlink");
    fs::write(directory.path().join("target"), b"sentinel").unwrap();
    symlink(
        directory.path().join("target"),
        directory.path().join("semantic.json"),
    )
    .unwrap();
    assert!(request(directory.path(), false).start().is_err());
    assert_eq!(
        fs::read(directory.path().join("target")).unwrap(),
        b"sentinel"
    );
}

#[test]
fn combined_checks_never_verify_an_incomplete_set() {
    let output = generated(true);
    for changed in ["bindings.rs", "semantic.json", "analysis.json"] {
        for missing in [false, true] {
            let directory = bounded_consumer::ConsumerWorkspace::new("semantic-check");
            let root = directory.path();
            write_bundle(root, &output);
            if missing {
                fs::remove_file(root.join(changed)).unwrap();
            } else {
                fs::write(root.join(changed), b"drift").unwrap();
            }
            let mut session = request(root, true).start().unwrap();
            let comparison = session.check_output(&output, true);
            if !missing {
                let comparison = comparison.unwrap();
                assert_eq!(
                    comparison.output() == ArtifactStatus::Drifted,
                    changed == "bindings.rs"
                );
                assert_eq!(
                    comparison.semantic() == ArtifactStatus::Drifted,
                    changed == "semantic.json"
                );
                assert_eq!(
                    comparison.analysis() == Some(ArtifactStatus::Drifted),
                    changed == "analysis.json"
                );
            }
            let outcome = session.finish();
            assert_eq!(
                outcome.exit_class(),
                if missing {
                    ExitClass::Failure
                } else {
                    // Finishing an unaccepted drifted check is an interface misuse.
                    ExitClass::Usage
                }
            );
            assert!(matches!(
                outcome.semantic_delivery(),
                SemanticDeliveryState::NotPublished { .. }
            ));
            assert!(matches!(
                outcome.analysis_delivery(),
                AnalysisDeliveryState::NotPublished { .. }
            ));
            assert!(!matches!(
                outcome.into_legacy_outcome().state().output,
                DeliveryState::Verified(_)
            ));
            if missing {
                assert!(!root.join(changed).exists());
            } else {
                assert_eq!(fs::read(root.join(changed)).unwrap(), b"drift");
            }
        }
    }
    for accepted in [false, true] {
        let directory = bounded_consumer::ConsumerWorkspace::new("semantic-acceptance");
        write_bundle(directory.path(), &output);
        let mut session = request(directory.path(), true).start().unwrap();
        session.check_output(&output, accepted).unwrap();
        let outcome = session.finish();
        assert_eq!(
            outcome.exit_class(),
            if accepted {
                ExitClass::Success
            } else {
                // An unaccepted check finished without caller failures is session misuse.
                ExitClass::Usage
            }
        );
        assert_eq!(
            matches!(
                outcome.semantic_delivery(),
                SemanticDeliveryState::Verified(_)
            ),
            accepted
        );
        assert_eq!(
            matches!(
                outcome.analysis_delivery(),
                AnalysisDeliveryState::Verified(_)
            ),
            accepted
        );
    }
}

#[cfg(unix)]
#[test]
fn unchanged_rust_retains_identity_and_all_receipts_are_available() {
    use std::os::unix::fs::MetadataExt;
    let directory = bounded_consumer::ConsumerWorkspace::new("semantic-unchanged");
    let root = directory.path();
    let output = generated(true);
    write_bundle(root, &output);
    let original = fs::metadata(root.join("bindings.rs")).unwrap();
    fs::write(root.join("semantic.json"), b"old manifest").unwrap();
    fs::write(root.join("analysis.json"), b"old analysis").unwrap();
    let mut session = Request::new(
        None,
        Some(root.join("bindings.rs")),
        Some(root.join("report.json")),
        false,
    )
    .with_write_if_changed(true)
    .with_semantic_manifest(root.join("semantic.json"))
    .with_analysis(root.join("analysis.json"))
    .start()
    .unwrap();
    session.publish_output(&output).unwrap();
    assert!(
        session
            .publish_report(&output.selected().generated().report)
            .is_none()
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::Success);
    assert_eq!(
        outcome.output_update(),
        Some(pyo3_bindgen::ArtifactUpdate::Unchanged)
    );
    let SemanticDeliveryState::Published(receipt) = outcome.semantic_delivery() else {
        panic!("missing semantic receipt")
    };
    assert_eq!(receipt.hash(), output.selected().manifest_artifact().hash());
    assert!(matches!(
        outcome.analysis_delivery(),
        AnalysisDeliveryState::Published(_)
    ));
    let current = fs::metadata(root.join("bindings.rs")).unwrap();
    assert_eq!(current.ino(), original.ino());
    assert_eq!(current.modified().unwrap(), original.modified().unwrap());
    assert_eq!(
        fs::read(root.join("semantic.json")).unwrap(),
        output.selected().manifest_artifact().bytes()
    );
    assert_eq!(
        fs::read(root.join("analysis.json")).unwrap(),
        output.analysis_artifact().unwrap().bytes()
    );
    assert!(matches!(
        outcome.into_legacy_outcome().state().report,
        DeliveryState::Published(_)
    ));
}

#[cfg(unix)]
#[test]
fn late_manifest_alias_rejects_delivery_and_unsafe_report_recovery() {
    use std::os::unix::fs::symlink;
    for target in ["bindings.rs", "analysis.json", "report.json"] {
        let directory = bounded_consumer::ConsumerWorkspace::new("semantic-late-alias");
        let root = directory.path();
        let output = generated(true);
        for file in ["bindings.rs", "analysis.json", "report.json"] {
            fs::write(root.join(file), file).unwrap();
        }
        let mut session = Request::new(
            None,
            Some(root.join("bindings.rs")),
            Some(root.join("report.json")),
            false,
        )
        .with_semantic_manifest(root.join("semantic.json"))
        .with_analysis(root.join("analysis.json"))
        .start()
        .unwrap();
        symlink(root.join(target), root.join("semantic.json")).unwrap();
        let failure = session.publish_output(&output).unwrap_err();
        assert_eq!(failure.code().as_str(), "artifact_revalidation_failed");
        let outcome = session.finish_failure(failure, output.selected().generated().report.clone());
        assert_eq!(outcome.exit_class(), ExitClass::Failure);
        if target == "report.json" {
            assert_eq!(fs::read(root.join("report.json")).unwrap(), b"report.json");
        }
        for file in ["bindings.rs", "analysis.json"] {
            assert_eq!(fs::read(root.join(file)).unwrap(), file.as_bytes());
        }
    }
}

#[test]
fn wrong_mode_does_not_consume_the_valid_check_attempt() {
    let directory = bounded_consumer::ConsumerWorkspace::new("semantic-mode");
    let output = generated(true);
    write_bundle(directory.path(), &output);
    let mut session = request(directory.path(), true).start().unwrap();
    assert!(
        session.publish_output(&output).is_err(),
        "file publication is invalid for a check request"
    );
    assert!(
        session.write_stdout(&output, &mut Vec::new()).is_err(),
        "stdout publication is invalid for a check request"
    );
    assert!(session.check_output(&output, true).is_ok());
    assert_eq!(session.finish().exit_class(), ExitClass::Success);
}

#[cfg(all(unix, feature = "__internal-test-hooks"))]
#[test]
fn sidecar_failures_stop_later_delivery_and_preserve_prior_receipts() {
    use pyo3_bindgen::TestPublicationFailure;
    for semantic in [true, false] {
        for fault in [
            TestPublicationFailure::NotPublished,
            TestPublicationFailure::DirectorySyncFailed,
            TestPublicationFailure::PlatformUnsupported,
        ] {
            let directory = bounded_consumer::ConsumerWorkspace::new("semantic-fault");
            let output = generated(true);
            let mut session = request(directory.path(), false).start().unwrap();
            if semantic {
                pyo3_bindgen::inject_semantic_publication_failure_once(fault);
            } else {
                pyo3_bindgen::inject_analysis_publication_failure_once(fault);
            }
            let failure = session.publish_output(&output).unwrap_err();
            let expected = match (semantic, fault) {
                (true, TestPublicationFailure::NotPublished) => "semantic_manifest_write_failed",
                (true, _) => "semantic_manifest_durability_failed",
                (false, TestPublicationFailure::NotPublished) => "analysis_write_failed",
                (false, _) => "analysis_durability_failed",
            };
            assert_eq!(failure.code().as_str(), expected);
            assert!(
                session.publish_output(&output).is_err(),
                "a failed sidecar publication must reject retries"
            );
            let outcome = session.finish();
            assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
            assert_eq!(
                outcome.failure().unwrap().primary().code().as_str(),
                expected
            );
            assert_eq!((outcome.failure().unwrap().related()).len(), 0);
            assert!(directory.path().join("bindings.rs").is_file());
            if semantic {
                assert!(!directory.path().join("analysis.json").exists());
            } else {
                assert!(matches!(
                    outcome.semantic_delivery(),
                    SemanticDeliveryState::Published(_)
                ));
            }
            assert_eq!(
                ExitClass::from(&outcome.into_legacy_outcome()),
                ExitClass::PartialPublication
            );
        }
    }
}

struct Prefix(bool);
impl Write for Prefix {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0 {
            return Err(io::Error::other("prefix failure"));
        }
        self.0 = true;
        Ok(bytes.len().min(3))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn mismatched_bundle_and_stdout_prefix_failure_publish_no_sidecars() {
    let directory = bounded_consumer::ConsumerWorkspace::new("semantic-bundle-shape");
    let mut session = request(directory.path(), false).start().unwrap();
    assert!(
        session.publish_output(&generated(false)).is_err(),
        "a bundle without the configured semantic manifest must be rejected"
    );
    assert!(!directory.path().join("bindings.rs").exists());
    assert_eq!(session.finish().exit_class(), ExitClass::Usage);
    let mut session = Request::new(None, None, None, false)
        .with_semantic_manifest(directory.path().join("semantic.json"))
        .with_analysis(directory.path().join("analysis.json"))
        .start()
        .unwrap();
    assert!(
        session
            .write_stdout(&generated(true), &mut Prefix(false))
            .is_err()
    );
    let outcome = session.finish();
    assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
    assert!(!directory.path().join("semantic.json").exists());
    assert!(!directory.path().join("analysis.json").exists());
}

#[test]
fn sharing_only_the_manifest_still_contends_until_the_session_drops() {
    let directory = bounded_consumer::ConsumerWorkspace::new("semantic-lock");
    let first = request(directory.path(), false).start().unwrap();
    let second = || {
        Request::new(
            None,
            Some(directory.path().join("different.rs")),
            None,
            false,
        )
        .with_semantic_manifest(directory.path().join("semantic.json"))
    };
    let failure = second()
        .start()
        .expect_err("shared manifest lock was ignored");
    assert_eq!(
        failure.failure().unwrap().primary().code().as_str(),
        "artifact_lock_failed"
    );
    drop(first);
    assert!(second().start().is_ok());
}
