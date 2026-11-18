#![allow(clippy::unwrap_used)]
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(unix, feature = "__internal-test-hooks"))]
use pyo3_bindgen_engine::OperationCode;
use pyo3_bindgen_engine::analysis::{AnalysisOutput, AnalysisOutputOptions};
use pyo3_bindgen_engine::{
    AnalysisDeliveryState, ArtifactStatus, Codegen, DeliveryDurability, PublicationPlan,
    PublicationPolicy,
};
#[cfg(unix)]
use std::os::unix;
use std::time::SystemTime;
use std::{env, process, time};

struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = env::temp_dir().join(format!(
            "pyo3_bindgen_analysis_publication_{}_{}_{}",
            process::id(),
            SystemTime::now()
                .duration_since(time::UNIX_EPOCH)
                .expect("system clock should be after UNIX_EPOCH")
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).expect("temporary publication directory should be created");
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn generated() -> AnalysisOutput {
    Codegen::default()
        .modules_from_ir(
            serde_json::from_str(r#"{"modules":[{"name":"delivery","is_package":false}]}"#)
                .expect("analysis publication schema fixture should deserialize"),
        )
        .expect("analysis publication schema IR should load")
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("analysis publication output should generate")
}

#[test]
fn engine_session_owns_all_four_targets_and_analysis_receipt() {
    let directory = Directory::new();
    let input = directory.0.join("schema.json");
    let rust = directory.0.join("bindings.rs");
    let report = directory.0.join("report.json");
    let analysis = directory.0.join("analysis.json");
    fs::write(&input, "{}").expect("publication fixture file should be written");
    let plan = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        Some(&input),
        Some(&rust),
        Some(&report),
        &analysis,
    )
    .expect("analysis publication target plan should be valid");
    assert_eq!(plan.targets().analysis(), Some(analysis.as_path()));
    let mut session = plan
        .acquire()
        .expect("publication target locks should be acquired");
    let generated = generated();
    session.set_operation_id(Some(generated.analyzed().analysis().operation_id()));
    let output = session.publish_output(&generated.analyzed().generated().artifact);
    if cfg!(unix) {
        assert!(
            output.failure.is_none(),
            "output publication unexpectedly failed"
        );
    }
    let sidecar = session.publish_analysis(generated.sidecar());
    if cfg!(unix) {
        assert!(
            sidecar.failure().is_none(),
            "analysis publication unexpectedly failed"
        );
    }
    let AnalysisDeliveryState::Published(receipt) = sidecar.delivery() else {
        panic!("analysis delivery did not retain a visible receipt");
    };
    assert_eq!(receipt.path(), analysis);
    assert_eq!(receipt.bytes(), generated.sidecar().len());
    assert_eq!(receipt.hash(), generated.sidecar().hash());
    assert_eq!(
        fs::read(&analysis).expect("published fixture file should be readable"),
        generated.sidecar().bytes()
    );
    assert_eq!(
        fs::read(&rust).expect("published fixture file should be readable"),
        generated.analyzed().generated().artifact.bytes()
    );
    let report_attempt = session.publish_report(&generated.analyzed().generated().report);
    if cfg!(unix) {
        assert!(report_attempt.failure.is_none());
    }
    assert!(report.is_file());
    assert_eq!(
        fs::read(&input).expect("published fixture file should be readable"),
        b"{}"
    );
}

#[test]
fn analysis_aliases_each_other_target_and_rejects_codegen_policy() {
    let directory = Directory::new();
    let input = directory.0.join("schema.json");
    let rust = directory.0.join("bindings.rs");
    let report = directory.0.join("report.json");
    fs::write(&input, "{}").expect("publication fixture file should be written");
    let analysis = directory.0.join("analysis.json");
    let original = [&input, &rust, &report, &analysis];
    for left in 0..original.len() {
        for right in left + 1..original.len() {
            let mut paths = original;
            paths[right] = paths[left];
            assert!(
                PublicationPlan::snapshot_with_analysis(
                    PublicationPolicy::cli(),
                    Some(paths[0]),
                    Some(paths[1]),
                    Some(paths[2]),
                    paths[3],
                )
                .is_err(),
                "accepted aliased roles {left}/{right}"
            );
        }
    }
    assert!(
        PublicationPlan::snapshot_with_analysis(
            PublicationPolicy::codegen(),
            None,
            Some(&rust),
            None,
            &directory.0.join("analysis.json"),
        )
        .is_err()
    );
    assert_eq!(
        fs::read(&input).expect("published fixture file should be readable"),
        b"{}"
    );
    assert!(!rust.exists());
    assert!(!report.exists());
}

#[cfg(unix)]
#[test]
fn late_analysis_alias_blocks_primary_and_recovery_report() {
    let directory = Directory::new();
    let rust = directory.0.join("bindings.rs");
    let report = directory.0.join("report.json");
    let analysis = directory.0.join("analysis.json");
    fs::write(&rust, b"retained").expect("publication fixture file should be written");
    let session = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        Some(&rust),
        Some(&report),
        &analysis,
    )
    .expect("analysis publication target plan should be valid")
    .acquire()
    .expect("publication target locks should be acquired");
    fs::hard_link(&rust, &analysis).expect("publication alias fixture should be created");
    let generated = generated();
    let attempt = session.publish_output(&generated.analyzed().generated().artifact);
    assert_eq!(
        attempt
            .failure
            .expect("publication operation should retain its expected failure")
            .code,
        OperationCode::ArtifactRevalidationFailed
    );
    assert_eq!(
        fs::read(&rust).expect("published fixture file should be readable"),
        b"retained"
    );
    // The report remains independently safe even though Rust and analysis now alias.
    assert!(
        session
            .publish_report_recovery(&generated.analyzed().generated().report)
            .failure
            .is_none()
    );
    let recovered: serde_json::Value = serde_json::from_slice(
        &fs::read(&report).expect("published fixture file should be readable"),
    )
    .expect("recovered publication report should contain valid JSON");
    assert_eq!(
        recovered["operation_id"],
        generated.analyzed().analysis().operation_id()
    );
    fs::remove_file(&analysis).expect("publication alias fixture should be removed");
    fs::write(&report, b"diagnostic retained").expect("publication fixture file should be written");
    fs::hard_link(&report, &analysis).expect("publication alias fixture should be created");
    let recovery = session.publish_report_recovery(&generated.analyzed().generated().report);
    assert!(recovery.failure.is_some());
    assert_eq!(
        fs::read(&report).expect("published fixture file should be readable"),
        b"diagnostic retained"
    );
}

#[test]
fn analysis_check_requires_current_bytes_and_acceptance_without_replacement() {
    let directory = Directory::new();
    let analysis = directory.0.join("analysis.json");
    let session = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        None,
        None,
        &analysis,
    )
    .expect("analysis publication target plan should be valid")
    .acquire()
    .expect("publication target locks should be acquired");
    let generated = generated();
    let missing = session
        .check_analysis(generated.sidecar(), true)
        .unwrap_err();
    assert_eq!(missing.code().as_str(), "analysis_check_failed");
    assert!(!analysis.exists());
    fs::write(&analysis, b"drift").expect("publication fixture file should be written");
    let (status, state) = session
        .check_analysis(generated.sidecar(), true)
        .expect("analysis check should succeed for the expected bytes");
    assert_eq!(status, ArtifactStatus::Drifted);
    assert!(matches!(state, AnalysisDeliveryState::NotPublished { .. }));
    assert_eq!(
        fs::read(&analysis).expect("published fixture file should be readable"),
        b"drift"
    );
    fs::write(&analysis, generated.sidecar().bytes())
        .expect("publication fixture file should be written");
    let modified = fs::metadata(&analysis)
        .expect("analysis output metadata should be available")
        .modified()
        .expect("analysis output modification time should be available");
    for accepted in [false, true] {
        let (status, state) = session
            .check_analysis(generated.sidecar(), accepted)
            .expect("analysis check should succeed for the expected bytes");
        assert_eq!(status, ArtifactStatus::Current);
        if accepted {
            let AnalysisDeliveryState::Verified(receipt) = state else {
                panic!("accepted analysis check did not produce a verification receipt")
            };
            assert_eq!(receipt.durability(), &DeliveryDurability::NotApplicable);
            assert_eq!(receipt.path(), analysis);
            assert_eq!(receipt.hash(), generated.sidecar().hash());
        } else {
            assert!(matches!(state, AnalysisDeliveryState::NotPublished { .. }));
        }
        assert_eq!(
            fs::metadata(&analysis)
                .expect("analysis output metadata should be available")
                .modified()
                .expect("analysis output modification time should be available"),
            modified
        );
    }
}

#[test]
fn analysis_lock_contends_with_every_write_role_and_releases() {
    let directory = Directory::new();
    let analysis = directory.0.join("analysis.json");
    let held = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        None,
        None,
        &analysis,
    )
    .expect("analysis publication target plan should be valid")
    .acquire()
    .expect("publication target locks should be acquired");
    for report_role in [false, true] {
        let plan = PublicationPlan::snapshot(
            PublicationPolicy::cli(),
            None,
            (!report_role).then_some(analysis.as_path()),
            report_role.then_some(analysis.as_path()),
        )
        .expect("publication target plan should be valid");
        assert!(
            plan.acquire().is_err(),
            "analysis lock did not exclude role {report_role}"
        );
    }
    let plan = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        None,
        None,
        &analysis,
    )
    .expect("analysis publication target plan should be valid");
    assert!(plan.acquire().is_err());
    drop(held);
    assert!(
        PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&analysis), None,)
            .expect("publication target plan should be valid")
            .acquire()
            .is_ok()
    );
}

#[cfg(feature = "__internal-test-hooks")]
#[test]
fn analysis_write_and_durability_failures_keep_actual_delivery_evidence() {
    use pyo3_bindgen_engine::{TestPublicationFailure, inject_analysis_publication_failure_once};
    let directory = Directory::new();
    let generated = generated();
    for (index, failure) in [
        TestPublicationFailure::NotPublished,
        TestPublicationFailure::DirectorySyncFailed,
        TestPublicationFailure::PlatformUnsupported,
    ]
    .into_iter()
    .enumerate()
    {
        let path = directory.0.join(format!("analysis-{index}.json"));
        fs::write(&path, b"retained").expect("publication fixture file should be written");
        let session = PublicationPlan::snapshot_with_analysis(
            PublicationPolicy::cli(),
            None,
            None,
            None,
            &path,
        )
        .expect("analysis publication target plan should be valid")
        .acquire()
        .expect("publication target locks should be acquired");
        inject_analysis_publication_failure_once(failure);
        let attempt = session.publish_analysis(generated.sidecar());
        let code = attempt
            .failure()
            .expect("publication operation should retain its expected failure")
            .code();
        if failure == TestPublicationFailure::NotPublished {
            assert_eq!(code.as_str(), "analysis_write_failed");
            assert_eq!(code.legacy_code(), OperationCode::OutputWriteFailed);
            assert!(matches!(
                attempt.delivery(),
                AnalysisDeliveryState::NotPublished { .. }
            ));
            assert_eq!(
                fs::read(&path).expect("published fixture file should be readable"),
                b"retained"
            );
        } else {
            assert_eq!(code.as_str(), "analysis_durability_failed");
            assert_eq!(code.legacy_code(), OperationCode::OutputDurabilityFailed);
            let AnalysisDeliveryState::Published(receipt) = attempt.delivery() else {
                panic!("durability failure lost the published analysis receipt")
            };
            assert_eq!(receipt.path(), path);
            assert_eq!(receipt.bytes(), generated.sidecar().len());
            assert_eq!(
                fs::read(&path).expect("published fixture file should be readable"),
                generated.sidecar().bytes()
            );
            if failure == TestPublicationFailure::PlatformUnsupported {
                assert_eq!(
                    receipt.durability(),
                    &DeliveryDurability::PlatformUnsupported
                );
            } else {
                assert!(matches!(
                    receipt.durability(),
                    DeliveryDurability::DirectorySyncFailed { .. }
                ));
            }
        }
        // The injected failure is consumed once and cannot taint a later real attempt.
        let retried = session.publish_analysis(generated.sidecar());
        assert!(matches!(
            retried.delivery(),
            AnalysisDeliveryState::Published(_)
        ));
        if cfg!(unix) {
            assert!(retried.failure().is_none());
        }
    }
}

#[cfg(unix)]
#[test]
fn analysis_rejects_hardlinks_and_conservative_case_aliases() {
    let directory = Directory::new();
    let input = directory.0.join("schema.json");
    let rust = directory.0.join("bindings.rs");
    let report = directory.0.join("report.json");
    let analysis = directory.0.join("analysis.json");
    for path in [&input, &rust, &report] {
        fs::write(path, b"retained").expect("publication fixture file should be written");
    }
    for path in [&input, &rust, &report] {
        fs::hard_link(path, &analysis).expect("publication alias fixture should be created");
        assert!(
            PublicationPlan::snapshot_with_analysis(
                PublicationPolicy::cli(),
                Some(&input),
                Some(&rust),
                Some(&report),
                &analysis,
            )
            .is_err()
        );
        fs::remove_file(&analysis).expect("publication alias fixture should be removed");
        let case_alias = directory.0.join(
            path.file_name()
                .expect("publication fixture path should have a file name")
                .to_str()
                .expect("publication fixture file name should be valid UTF-8")
                .to_uppercase(),
        );
        assert!(
            PublicationPlan::snapshot_with_analysis(
                PublicationPolicy::cli(),
                Some(&input),
                Some(&rust),
                Some(&report),
                &case_alias,
            )
            .is_err()
        );
        assert_eq!(
            fs::read(path).expect("published fixture file should be readable"),
            b"retained"
        );
    }
}

#[cfg(unix)]
#[test]
fn analysis_symlink_and_parent_changes_block_both_publication_paths() {
    let directory = Directory::new();
    let rust = directory.0.join("bindings.rs");
    let analysis = directory.0.join("analysis.json");
    fs::write(&rust, b"retained").expect("publication fixture file should be written");
    unix::fs::symlink(&rust, &analysis).expect("analysis symlink fixture should be created");
    assert!(
        PublicationPlan::snapshot_with_analysis(
            PublicationPolicy::cli(),
            None,
            Some(&rust),
            None,
            &analysis,
        )
        .is_err()
    );
    fs::remove_file(&analysis).expect("publication alias fixture should be removed");
    let session = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        Some(&rust),
        None,
        &analysis,
    )
    .expect("analysis publication target plan should be valid")
    .acquire()
    .expect("publication target locks should be acquired");
    unix::fs::symlink(&rust, &analysis).expect("analysis symlink fixture should be recreated");
    let generated = generated();
    let primary = session.publish_output(&generated.analyzed().generated().artifact);
    assert_eq!(
        primary
            .failure
            .expect("primary output revalidation failure should be reported")
            .code,
        OperationCode::ArtifactRevalidationFailed
    );
    let sidecar = session.publish_analysis(generated.sidecar());
    assert_eq!(
        sidecar
            .failure()
            .expect("analysis revalidation failure should be reported")
            .code()
            .as_str(),
        "artifact_revalidation_failed"
    );
    assert_eq!(
        fs::read(&rust).expect("published fixture file should be readable"),
        b"retained"
    );
    drop(session);

    let parent = directory.0.join("first");
    let replacement = directory.0.join("second");
    fs::create_dir(&parent).expect("temporary publication directory should be created");
    fs::create_dir(&replacement).expect("temporary publication directory should be created");
    let nested_analysis = parent.join("analysis.json");
    let session = PublicationPlan::snapshot_with_analysis(
        PublicationPolicy::cli(),
        None,
        Some(&rust),
        None,
        &nested_analysis,
    )
    .expect("analysis publication target plan should be valid")
    .acquire()
    .expect("publication target locks should be acquired");
    fs::remove_dir(&parent).expect("publication parent fixture should be removed");
    unix::fs::symlink(&replacement, &parent)
        .expect("replacement parent symlink fixture should be created");
    assert!(session.check_analysis(generated.sidecar(), true).is_err());
    assert!(
        session
            .publish_analysis(generated.sidecar())
            .failure()
            .is_some()
    );
    assert!(!replacement.join("analysis.json").exists());
}
