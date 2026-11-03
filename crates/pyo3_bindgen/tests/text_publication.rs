use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use pyo3_bindgen::publication::{ExitClass, OperationCode, OperationFailure, Request};
use pyo3_bindgen::{
    ArtifactStatus, ArtifactUpdate, DeliveryDurability, DeliveryKind, DeliveryState, RunOutcome,
    RustArtifact, TextArtifact,
};

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

fn request(output: Option<PathBuf>, check: bool) -> Request {
    Request::new(None, output, None, check)
}

#[test]
fn text_stdout_preserves_exact_json_bytes_and_generic_receipt() {
    let text = TextArtifact::new("{\"message\":\"λ 🦀\"}\r\n");
    let mut session = request(None, false).start().unwrap();
    let mut stdout = Vec::new();
    session.write_text_stdout(&text, &mut stdout).unwrap();
    assert_eq!(stdout, text.bytes());
    let outcome: RunOutcome = session.finish(Vec::new()).into();
    assert_eq!(ExitClass::from(&outcome), ExitClass::Success);
    assert_eq!(outcome.operation_id(), "unavailable");
    assert!(matches!(
        &outcome.state().output,
        DeliveryState::Published(receipt)
            if receipt.kind == DeliveryKind::StandardOutput
                && receipt.path.is_none()
                && receipt.bytes == text.len()
                && receipt.hash == text.hash()
                && receipt.durability == DeliveryDurability::NotApplicable
    ));
}

#[test]
fn text_and_rust_share_one_attempt_and_immutable_bytes() {
    let rust = RustArtifact::from_tokens("pub fn shared() {}".parse().unwrap()).unwrap();
    assert_eq!(rust.as_ref().len(), rust.len());
    let text = rust.as_text();
    assert!(std::ptr::eq(text.bytes().as_ptr(), rust.bytes().as_ptr()));
    assert_eq!(text.hash(), rust.hash());
    for text_first in [false, true] {
        let mut session = request(None, false).start().unwrap();
        assert_eq!(
            session.check_text_output(text, true).unwrap_err().code,
            OperationCode::InvalidArguments
        );
        let mut stdout = Vec::new();
        let repeated = if text_first {
            session.write_text_stdout(text, &mut stdout).unwrap();
            session.write_stdout(&rust, &mut stdout).unwrap_err()
        } else {
            session.write_stdout(&rust, &mut stdout).unwrap();
            session.write_text_stdout(text, &mut stdout).unwrap_err()
        };
        assert_eq!(repeated.code, OperationCode::InvalidArguments);
        assert_eq!(stdout, rust.bytes());
        let outcome: RunOutcome = session.finish(vec![repeated]).into();
        assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
        assert!(matches!(
            outcome.state().output,
            DeliveryState::Published(_)
        ));
    }
}

#[test]
fn text_check_keeps_missing_drift_and_caller_acceptance_distinct() {
    let workspace = bounded_consumer::ConsumerWorkspace::new("text-check");
    let path = workspace.path().join("capture.json");
    let text = TextArtifact::new("{\"ok\":true}\n");
    let mut missing = request(Some(path.clone()), true).start().unwrap();
    let error = missing.check_text_output(&text, true).unwrap_err();
    assert_eq!(error.code, OperationCode::OutputCheckFailed);
    let outcome: RunOutcome = missing.finish(vec![error]).into();
    assert_eq!(ExitClass::from(&outcome), ExitClass::Failure);
    assert!(!path.exists());

    for (contents, accepted, status) in [
        (text.contents(), true, ArtifactStatus::Current),
        (text.contents(), false, ArtifactStatus::Current),
        ("{}\n", true, ArtifactStatus::Drifted),
    ] {
        fs::write(&path, contents).unwrap();
        let mut session = request(Some(path.clone()), true).start().unwrap();
        assert_eq!(session.check_text_output(&text, accepted).unwrap(), status);
        let verified = accepted && status == ArtifactStatus::Current;
        let failures = if verified {
            Vec::new()
        } else {
            vec![OperationFailure::new(
                OperationCode::OutputCheckFailed,
                "caller rejected",
            )]
        };
        let outcome: RunOutcome = session.finish(failures).into();
        assert_eq!(
            matches!(outcome.state().output, DeliveryState::Verified(_)),
            verified
        );
        assert_eq!(fs::read(&path).unwrap(), contents.as_bytes());
    }
}

#[test]
fn text_file_publication_preserves_bytes_and_conditional_identity() {
    let workspace = bounded_consumer::ConsumerWorkspace::new("text-file");
    let path = workspace.path().join("capture.json");
    let text = TextArtifact::new(format!("{{\"text\":\"{}\"}}\n", "λ".repeat(65_536)));
    let mut initial = request(Some(path.clone()), false).start().unwrap();
    assert_eq!(
        initial
            .publish_text_output_if_changed(&text)
            .unwrap_err()
            .code,
        OperationCode::InvalidArguments
    );
    let failures = initial
        .publish_text_output(&text)
        .err()
        .into_iter()
        .collect();
    let initial = initial.finish(failures);
    assert_eq!(initial.output_update(), Some(ArtifactUpdate::Replaced));
    let initial: RunOutcome = initial.into();
    assert_eq!(ExitClass::from(&initial), file_exit());
    assert!(
        matches!(&initial.state().output, DeliveryState::Published(receipt)
        if receipt.bytes == text.len() && receipt.hash == text.hash()
            && receipt.kind == DeliveryKind::OutputFile)
    );
    assert_eq!(fs::read(&path).unwrap(), text.bytes());
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(10)),
        )
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    }
    let before = fs::metadata(&path).unwrap();
    let mut equal = request(Some(path.clone()), false)
        .with_write_if_changed(true)
        .start()
        .unwrap();
    assert_eq!(
        equal.publish_text_output(&text).unwrap_err().code,
        OperationCode::InvalidArguments
    );
    let failures = equal
        .publish_text_output_if_changed(&text)
        .err()
        .into_iter()
        .collect();
    let equal = equal.finish(failures);
    assert_eq!(equal.output_update(), Some(ArtifactUpdate::Unchanged));
    assert_eq!(equal.exit_class(), file_exit());
    let after = fs::metadata(&path).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!((before.ino(), before.mode()), (after.ino(), after.mode()));
    }

    for missing in [false, true] {
        if missing {
            fs::remove_file(&path).unwrap();
        } else {
            let mut changed = text.bytes().to_vec();
            *changed.last_mut().expect("text fixture must be non-empty") = b'x';
            fs::write(&path, changed).unwrap();
        }
        let mut session = request(Some(path.clone()), false)
            .with_write_if_changed(true)
            .start()
            .unwrap();
        let failures = session
            .publish_text_output_if_changed(&text)
            .err()
            .into_iter()
            .collect();
        let outcome = session.finish(failures);
        assert_eq!(outcome.output_update(), Some(ArtifactUpdate::Replaced));
        assert_eq!(outcome.exit_class(), file_exit());
        assert_eq!(fs::read(&path).unwrap(), text.bytes());
    }
}

fn file_exit() -> ExitClass {
    if cfg!(unix) {
        ExitClass::Success
    } else {
        ExitClass::PartialPublication
    }
}

struct PrefixFailure(Vec<u8>);
impl Write for PrefixFailure {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.is_empty() {
            self.0.extend_from_slice(&bytes[..2]);
            Ok(2)
        } else {
            Err(io::Error::other("writer failed"))
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn text_stdout_failure_retains_uncertain_prefix_and_original_rust_wording() {
    let text = TextArtifact::new("{\"value\":1}\n");
    let rust = RustArtifact::from_tokens("pub fn failure() {}".parse().unwrap()).unwrap();
    for is_text in [false, true] {
        let mut session = request(None, false).start().unwrap();
        let mut writer = PrefixFailure(Vec::new());
        let failure = if is_text {
            session.write_text_stdout(&text, &mut writer).unwrap_err()
        } else {
            session.write_stdout(&rust, &mut writer).unwrap_err()
        };
        assert_eq!(failure.code, OperationCode::OutputPublicationUncertain);
        assert_eq!(
            writer.0,
            if is_text {
                &text.bytes()[..2]
            } else {
                &rust.bytes()[..2]
            }
        );
        let label = if is_text {
            "output"
        } else {
            "generated bindings"
        };
        assert_eq!(
            failure.message,
            format!(
                "Failed to write {label} to stdout; a prefix may have been delivered: writer failed"
            )
        );
        assert_eq!(
            session
                .write_text_stdout(&text, &mut Vec::new())
                .unwrap_err()
                .code,
            OperationCode::InvalidArguments
        );
        let outcome: RunOutcome = session.finish(vec![failure]).into();
        assert_eq!(ExitClass::from(&outcome), ExitClass::PartialPublication);
        assert!(matches!(
            outcome.state().output,
            DeliveryState::PossiblyPublished {
                kind: DeliveryKind::StandardOutput,
                ..
            }
        ));
    }
}

#[test]
fn text_session_retains_all_target_locks_until_drop() {
    let workspace = bounded_consumer::ConsumerWorkspace::new("text-lock");
    let path = workspace.path().join("capture.json");
    let text = TextArtifact::new("{}\n");
    let mut owner = request(Some(path.clone()), false).start().unwrap();
    let _delivery = owner.publish_text_output(&text);
    for report_role in [false, true] {
        let contender = if report_role {
            Request::new(None, None, Some(path.clone()), false)
        } else {
            request(Some(path.clone()), false)
        };
        let Err(outcome) = contender.start() else {
            panic!("text output lock did not exclude a competing writer")
        };
        assert_eq!(
            outcome.failure().unwrap().primary.code,
            OperationCode::ArtifactLockFailed
        );
    }
    drop(owner);
    let _next = request(Some(path), false).start().unwrap();
}

#[cfg(unix)]
#[test]
fn text_revalidates_late_aliases_symlinks_and_changed_parents() {
    use std::os::unix::fs::symlink;
    let workspace = bounded_consumer::ConsumerWorkspace::new("text-paths");
    let text = TextArtifact::new("{}\n");
    for attack in ["report_alias", "symlink", "parent"] {
        for conditional in [false, true] {
            let directory = workspace.path().join(format!("{attack}-{conditional}"));
            fs::create_dir(&directory).unwrap();
            let output = directory.join("capture.json");
            let report = workspace
                .path()
                .join(format!("report-{attack}-{conditional}.json"));
            fs::write(&output, text.bytes()).unwrap();
            let mut session = Request::new(None, Some(output.clone()), Some(report.clone()), false)
                .with_write_if_changed(conditional)
                .start()
                .unwrap();
            let retained = match attack {
                "report_alias" => {
                    fs::hard_link(&output, &report).unwrap();
                    output.clone()
                }
                "symlink" => {
                    let target = directory.join("target.json");
                    fs::rename(&output, &target).unwrap();
                    symlink(&target, &output).unwrap();
                    target
                }
                "parent" => {
                    let original = directory.with_extension("original");
                    fs::rename(&directory, &original).unwrap();
                    symlink(&original, &directory).unwrap();
                    original.join("capture.json")
                }
                _ => unreachable!(),
            };
            let failure = if conditional {
                session.publish_text_output_if_changed(&text).unwrap_err()
            } else {
                session.publish_text_output(&text).unwrap_err()
            };
            assert_eq!(
                failure.code,
                OperationCode::ArtifactRevalidationFailed,
                "{attack}"
            );
            let outcome: RunOutcome = session.finish(vec![failure]).into();
            assert_eq!(ExitClass::from(&outcome), ExitClass::Failure);
            assert!(matches!(
                outcome.state().output,
                DeliveryState::NotPublished { .. }
            ));
            assert_eq!(fs::read(retained).unwrap(), text.bytes());
        }
    }
}

#[cfg(feature = "__internal-test-hooks")]
#[test]
fn text_file_failures_preserve_actual_delivery_and_durability() {
    use pyo3_bindgen::{TestPublicationFailure, inject_output_publication_failure_once};
    let workspace = bounded_consumer::ConsumerWorkspace::new("text-failures");
    let text = TextArtifact::new("{}\n");
    for (index, injected) in [
        TestPublicationFailure::NotPublished,
        TestPublicationFailure::DirectorySyncFailed,
        TestPublicationFailure::PlatformUnsupported,
    ]
    .into_iter()
    .enumerate()
    {
        for conditional in [false, true] {
            let path = workspace.path().join(format!("{index}-{conditional}.json"));
            if conditional {
                fs::write(&path, text.bytes()).unwrap();
            }
            let mut session = request(Some(path.clone()), false)
                .with_write_if_changed(conditional)
                .start()
                .unwrap();
            inject_output_publication_failure_once(injected);
            let error = if conditional {
                session.publish_text_output_if_changed(&text).unwrap_err()
            } else {
                session.publish_text_output(&text).unwrap_err()
            };
            let delivered = injected != TestPublicationFailure::NotPublished;
            assert_eq!(
                error.code,
                if delivered {
                    OperationCode::OutputDurabilityFailed
                } else {
                    OperationCode::OutputWriteFailed
                }
            );
            assert_eq!(session.output_published(), delivered);
            let outcome: RunOutcome = session.finish(vec![error]).into();
            assert_eq!(
                ExitClass::from(&outcome),
                if delivered {
                    ExitClass::PartialPublication
                } else {
                    ExitClass::Failure
                }
            );
            if delivered {
                let DeliveryState::Published(receipt) = &outcome.state().output else {
                    panic!("missing delivered receipt")
                };
                assert_eq!(receipt.hash, text.hash());
                assert_eq!(receipt.bytes, text.len());
                assert_eq!(
                    matches!(receipt.durability, DeliveryDurability::PlatformUnsupported),
                    injected == TestPublicationFailure::PlatformUnsupported
                );
                assert_eq!(
                    matches!(
                        receipt.durability,
                        DeliveryDurability::DirectorySyncFailed { .. }
                    ),
                    injected == TestPublicationFailure::DirectorySyncFailed
                );
            } else {
                assert!(matches!(
                    outcome.state().output,
                    DeliveryState::NotPublished { .. }
                ));
            }
            assert_eq!(path.exists(), delivered || conditional);
            if path.exists() {
                assert_eq!(fs::read(path).unwrap(), text.bytes());
            }
        }
    }
}
