#[cfg(all(test, unix))]
use crate::artifacts::ArtifactPath;
use crate::{
    args::Args,
    artifacts::ArtifactPaths,
    outcome::{
        DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, OperationCode,
        OperationFailure,
    },
};
use pyo3_bindgen::{
    ArtifactDurability, ArtifactStatus, ArtifactWriteFailure, DiagnosticSeverity,
    GenerationDiagnostic, GenerationReport, RustArtifact, TextArtifact,
};

#[cfg(test)]
#[derive(Clone, Copy)]
enum InjectedReportWrite {
    NotPublished,
    DirectorySyncFailed,
}

#[cfg(test)]
thread_local! {
    static INJECT_REPORT_WRITE: std::cell::Cell<Option<InjectedReportWrite>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn inject_report_write_failure_once() {
    INJECT_REPORT_WRITE.with(|failure| failure.set(Some(InjectedReportWrite::NotPublished)));
}

#[cfg(test)]
pub(crate) fn inject_report_directory_sync_failure_once() {
    INJECT_REPORT_WRITE.with(|failure| {
        failure.set(Some(InjectedReportWrite::DirectorySyncFailed));
    });
}

pub(crate) struct ReportWriteAttempt {
    pub(crate) delivery: DeliveryState,
    pub(crate) failure: Option<OperationFailure>,
}

impl ReportWriteAttempt {
    fn not_requested() -> Self {
        Self {
            delivery: DeliveryState::NotRequested,
            failure: None,
        }
    }

    #[cfg(test)]
    fn into_legacy_result(self) -> Result<(), String> {
        self.failure.map_or(Ok(()), |failure| Err(failure.message))
    }
}

pub(crate) fn attach_external_ir_provenance(
    report: &mut GenerationReport,
    raw_bytes: usize,
    sha256: &str,
) {
    report.diagnostics.insert(
        0,
        GenerationDiagnostic {
            severity: DiagnosticSeverity::Info,
            code: "external_ir_input".to_owned(),
            path: Some(sha256.to_owned()),
            message: format!("captured {raw_bytes} bytes of authoritative external IR input"),
        },
    );
}

pub(crate) fn attach_external_ir_warnings(report: &mut GenerationReport, paths: &[String]) {
    report
        .diagnostics
        .extend(paths.iter().map(|path| GenerationDiagnostic {
            severity: DiagnosticSeverity::Warning,
            code: "ir_bare_unknown_field".to_owned(),
            path: Some(path.clone()),
            message: "bare external IR contains an unknown field; it was ignored".to_owned(),
        }));
}

pub(crate) fn apply_warning_policy(args: &Args, report: &mut GenerationReport, failed: &mut bool) {
    let warning_count = report.warning_count();
    if args.deny_warnings && warning_count > 0 {
        tracing::warn!(
            warning_count,
            policy = "deny_warnings",
            "generation warning policy rejected output"
        );
        report.push_error(
            "warning_policy",
            None,
            format!("generation produced {warning_count} warning(s), but --deny-warnings is set"),
        );
        *failed = true;
    }
    if let Some(warning_budget) = args.warning_budget {
        if warning_count > warning_budget {
            tracing::warn!(
                warning_count,
                warning_budget,
                policy = "warning_budget",
                "generation warning policy rejected output"
            );
            report.push_error(
                "warning_budget_exceeded",
                None,
                format!(
                    "generation produced {warning_count} warning(s), exceeding warning budget {warning_budget}"
                ),
            );
            *failed = true;
        }
    }
}

#[cfg(test)]
pub(crate) fn failure_with_ir_read_report(
    artifact_paths: &ArtifactPaths,
    message: String,
) -> String {
    let mut report = GenerationReport::empty();
    report.push_error("ir_read_failed", None, message.clone());
    match write_report_recovery(artifact_paths, &report) {
        Ok(()) => message,
        Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
    }
}

#[cfg(all(test, unix))]
pub(crate) fn revalidate_ir_artifacts_for_read(
    artifact_paths: &ArtifactPaths,
    ir_path: &ArtifactPath,
) -> Result<(), String> {
    artifact_paths.revalidate().map_err(|err| {
        let message = format!(
            "Failed to read IR file {}: {err}",
            ir_path.absolute().display()
        );
        let mut report = GenerationReport::empty();
        report.push_error("artifact_revalidation_failed", None, message.clone());
        match write_report_recovery(artifact_paths, &report) {
            Ok(()) => message,
            Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
        }
    })
}

pub(crate) fn check_output(
    output: &std::path::Path,
    artifact: &RustArtifact,
    report: &mut GenerationReport,
    failed: &mut bool,
) {
    match artifact.check(output) {
        Ok(ArtifactStatus::Current) => {
            tracing::info!(path = %output.display(), "generated output is current");
        }
        Ok(ArtifactStatus::Drifted) => {
            tracing::warn!(path = %output.display(), "generated output drift detected");
            report.push_error(
                "output_drift",
                Some(output.display().to_string()),
                format!("generated output drift detected for {}", output.display()),
            );
            *failed = true;
        }
        Err(err) => {
            tracing::error!(
                path = %output.display(),
                error = %err,
                "generated output check failed"
            );
            report.push_error(
                "output_missing",
                Some(output.display().to_string()),
                format!(
                    "failed to read existing generated output {}: {err}",
                    output.display()
                ),
            );
            *failed = true;
        }
    }
}

#[cfg(test)]
pub(crate) fn write_report_recovery(
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
) -> Result<(), String> {
    write_report_recovery_detailed(artifact_paths, report).into_legacy_result()
}

pub(crate) fn write_report_detailed(
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
) -> ReportWriteAttempt {
    write_report_inner_detailed(artifact_paths, report, false)
}

pub(crate) fn write_report_recovery_detailed(
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
) -> ReportWriteAttempt {
    write_report_inner_detailed(artifact_paths, report, true)
}

fn write_report_inner_detailed(
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
    recovery: bool,
) -> ReportWriteAttempt {
    let Some(path) = artifact_paths.report.as_ref() else {
        return ReportWriteAttempt::not_requested();
    };
    let pending = || DeliveryState::pending(DeliveryKind::Report, Some(path.resolved().to_owned()));
    let report_json = match serde_json::to_string_pretty(report) {
        Ok(report_json) => report_json,
        Err(error) => {
            return ReportWriteAttempt {
                delivery: pending(),
                failure: Some(OperationFailure::new(
                    OperationCode::ReportSerializationFailed,
                    format!("Failed to serialize generation report: {error}"),
                )),
            };
        }
    };
    let revalidation = if recovery {
        artifact_paths.revalidate_report_for_recovery()
    } else {
        artifact_paths.revalidate()
    };
    if let Err(error) = revalidation {
        return ReportWriteAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ArtifactRevalidationFailed,
                error,
            )),
        };
    }
    let path = path.resolved();
    tracing::debug!(
        path = %path.display(),
        diagnostics = report.diagnostics.len(),
        outputs = report.outputs.len(),
        "writing generation report"
    );
    let artifact = TextArtifact::new(report_json);
    let identity = || DeliveryReceipt {
        kind: DeliveryKind::Report,
        path: Some(path.to_owned()),
        hash: artifact.hash(),
        bytes: artifact.len(),
        durability: DeliveryDurability::NotApplicable,
    };
    #[cfg(test)]
    let write_result = match INJECT_REPORT_WRITE.with(std::cell::Cell::take) {
        Some(InjectedReportWrite::NotPublished) => Err(ArtifactWriteFailure::NotPublished(
            std::io::Error::other("injected report write failure"),
        )),
        Some(InjectedReportWrite::DirectorySyncFailed) => {
            artifact
                .write_detailed(path)
                .map(|_| pyo3_bindgen::ArtifactWriteReceipt {
                    durability: ArtifactDurability::DirectorySyncFailed(std::io::Error::other(
                        "injected report directory sync failure",
                    )),
                })
        }
        None => artifact.write_detailed(path),
    };
    #[cfg(not(test))]
    let write_result = artifact.write_detailed(path);
    match write_result {
        Ok(receipt) => match receipt.durability {
            ArtifactDurability::DirectorySynchronized => {
                let mut receipt = identity();
                receipt.durability = DeliveryDurability::DirectorySynchronized;
                ReportWriteAttempt {
                    delivery: DeliveryState::Published(receipt),
                    failure: None,
                }
            }
            ArtifactDurability::PlatformUnsupported => {
                let mut receipt = identity();
                receipt.durability = DeliveryDurability::PlatformUnsupported;
                ReportWriteAttempt {
                    delivery: DeliveryState::Published(receipt),
                    failure: None,
                }
            }
            ArtifactDurability::DirectorySyncFailed(error) => {
                let message = format!(
                    "Report {} was published, but parent directory synchronization failed: {error}",
                    path.display()
                );
                let mut receipt = identity();
                receipt.durability = DeliveryDurability::DirectorySyncFailed {
                    message: error.to_string(),
                };
                ReportWriteAttempt {
                    delivery: DeliveryState::Published(receipt),
                    failure: Some(OperationFailure::new(
                        OperationCode::ReportDurabilityFailed,
                        message,
                    )),
                }
            }
        },
        Err(ArtifactWriteFailure::NotPublished(error)) => ReportWriteAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ReportWriteFailed,
                format!("Failed to write report {}: {error}", path.display()),
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!("Report {} may have been published: {error}", path.display());
            ReportWriteAttempt {
                delivery: DeliveryState::PossiblyPublished {
                    kind: DeliveryKind::Report,
                    path: Some(path.to_owned()),
                    staged_path: Some(staged_path),
                    message: message.clone(),
                },
                failure: Some(OperationFailure::new(
                    OperationCode::ReportPublicationUncertain,
                    message,
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static TEST_DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_report_recovery_{name}_{}_{}",
            std::process::id(),
            TEST_DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn recovery_without_report_path_is_a_noop() {
        let directory = test_directory("no_report");
        let ir = directory.join("schema.json");
        std::fs::write(&ir, "schema").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, None).unwrap();

        write_report_recovery(&paths, &GenerationReport::empty()).unwrap();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn recovery_failure_report_keeps_shape_and_empty_outputs() {
        let directory = test_directory("shape");
        let ir = directory.join("schema.json");
        let report_path = directory.join("report.json");
        std::fs::write(&ir, "schema").unwrap();
        let paths = ArtifactPaths::snapshot(Some(&ir), None, Some(&report_path)).unwrap();

        let message = failure_with_ir_read_report(&paths, "failed to read schema".to_owned());
        assert_eq!(message, "failed to read schema");
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
        assert_eq!(report["outputs"], serde_json::json!([]));
        assert_eq!(report["diagnostics"][0]["code"], "ir_read_failed");
        let _ = std::fs::remove_dir_all(directory);
    }
}
