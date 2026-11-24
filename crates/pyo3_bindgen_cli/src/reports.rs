use crate::args::Args;
use crate::input::BareWarningSummary;
use pyo3_bindgen::publication::{OperationCode, OperationFailure, Session};
use pyo3_bindgen::{
    ArtifactStatus, DiagnosticSeverity, GenerationDiagnostic, GenerationReport, RustArtifact,
};
#[cfg(test)]
use pyo3_bindgen::{PublicationPlan, PublicationPolicy, PublicationSession};

pub(crate) fn attach_external_ir_provenance(
    report: &mut GenerationReport,
    raw_bytes: usize,
    sha256: &str,
    byte_limit: usize,
) {
    report.diagnostics.insert(
        0,
        GenerationDiagnostic::new(DiagnosticSeverity::Info, "external_ir_input", Some(sha256.to_owned()), format!(
                "captured {raw_bytes} bytes of authoritative external IR input under a {byte_limit}-byte acquisition limit"
            )),
    );
}

pub(crate) fn attach_external_ir_warnings(report: &mut GenerationReport, paths: &[String]) {
    report.diagnostics.extend(paths.iter().map(|path| {
        GenerationDiagnostic::new(
            DiagnosticSeverity::Warning,
            "ir_bare_unknown_field",
            Some(path.clone()),
            "bare external IR contains an unknown field; it was ignored",
        )
    }));
}

const BARE_WARNING_SUMMARY_CODE: &str = "ir_bare_unknown_field_summary";

pub(crate) fn attach_external_ir_warning_summary(
    report: &mut GenerationReport,
    summary: &BareWarningSummary,
) {
    attach_external_ir_warnings(report, &summary.paths);
    // Untruncated inputs keep their pre-cap report bytes; only a truncated warning set
    // records the exact count beside the retained prefix.
    if summary.truncated {
        report.diagnostics.push(GenerationDiagnostic::new(
            DiagnosticSeverity::Info,
            BARE_WARNING_SUMMARY_CODE,
            None,
            format!(
                "count={};retained={};truncated={}",
                summary.count,
                summary.paths.len(),
                summary.truncated
            ),
        ));
    }
}

/// Bare unknown-field warnings counted but not retained, read back from the one summary
/// diagnostic [`attach_external_ir_warning_summary`] writes for a truncated warning set.
fn untracked_bare_warnings(report: &GenerationReport) -> usize {
    report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == BARE_WARNING_SUMMARY_CODE)
        .filter_map(|diagnostic| {
            let mut fields = diagnostic.message.split(';');
            let count = fields
                .next()?
                .strip_prefix("count=")?
                .parse::<usize>()
                .ok()?;
            let retained = fields
                .next()?
                .strip_prefix("retained=")?
                .parse::<usize>()
                .ok()?;
            Some(count.saturating_sub(retained))
        })
        .fold(0, usize::saturating_add)
}

pub(crate) fn apply_warning_policy(
    args: &Args,
    report: &mut GenerationReport,
) -> Option<OperationFailure> {
    let warning_count = report
        .warning_count()
        .saturating_add(untracked_bare_warnings(report));
    let before = report.diagnostics.len();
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
        }
    }
    let policy_errors = &report.diagnostics[before..];
    if policy_errors.is_empty() {
        return None;
    }
    let message = policy_errors
        .iter()
        .map(|item| item.message.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    Some(OperationFailure::new(
        OperationCode::WarningPolicyFailed,
        message,
    ))
}

#[cfg(test)]
pub(crate) fn inject_report_write_failure_once() {
    pyo3_bindgen::inject_report_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::NotPublished,
    );
}

#[cfg(test)]
pub(crate) fn inject_report_directory_sync_failure_once() {
    pyo3_bindgen::inject_report_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::DirectorySyncFailed,
    );
}

#[cfg(test)]
pub(crate) fn inject_report_platform_unsupported_once() {
    pyo3_bindgen::inject_report_publication_failure_once(
        pyo3_bindgen::TestPublicationFailure::PlatformUnsupported,
    );
}

#[cfg(test)]
pub(crate) fn failure_with_ir_read_report(
    publication: &PublicationSession,
    message: String,
) -> String {
    let mut report = GenerationReport::empty();
    report.push_error("ir_read_failed", None, message.clone());
    match write_report_recovery(publication, &report) {
        Ok(()) => message,
        Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
    }
}

#[cfg(all(test, unix))]
pub(crate) fn revalidate_ir_artifacts_for_read(
    publication: &PublicationSession,
) -> Result<(), String> {
    publication.revalidate().map_err(|err| {
        let ir_path = publication
            .targets()
            .ir()
            .expect("IR revalidation test requires an IR target");
        let message = format!(
            "Failed to read IR file {}: {err}",
            ir_path.requested_path().display()
        );
        let mut report = GenerationReport::empty();
        report.push_error("artifact_revalidation_failed", None, message.clone());
        match write_report_recovery(publication, &report) {
            Ok(()) => message,
            Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
        }
    })
}

pub(crate) fn check_output(
    publication: &mut Session,
    artifact: &RustArtifact,
    report: &mut GenerationReport,
    accepted: bool,
) -> Option<OperationFailure> {
    let output = publication.output_path();
    let output_display = output.map_or_else(
        || "<unspecified>".to_owned(),
        |path| path.display().to_string(),
    );
    let (code, message) = match publication.check_output(artifact, accepted) {
        Ok(ArtifactStatus::Current) => {
            tracing::info!("generated output is current");
            return None;
        }
        Ok(ArtifactStatus::Drifted) => {
            tracing::warn!("generated output drift detected");
            (
                "output_drift",
                format!("generated output drift detected for {output_display}"),
            )
        }
        Err(err) => {
            let err = err.message;
            tracing::error!(
                error = %err,
                "generated output check failed"
            );
            (
                "output_missing",
                format!("failed to read existing generated output {output_display}: {err}"),
            )
        }
    };
    report.push_error(code, Some(output_display), message.clone());
    Some(OperationFailure::new(
        OperationCode::OutputCheckFailed,
        message,
    ))
}

#[cfg(test)]
pub(crate) fn write_report_recovery(
    publication: &PublicationSession,
    report: &GenerationReport,
) -> Result<(), String> {
    let attempt = publication.publish_report_recovery(report);
    attempt
        .failure
        .map_or(Ok(()), |failure| Err(failure.message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{env, fs, process};

    static TEST_DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_directory(name: &str) -> PathBuf {
        let directory = env::temp_dir().join(format!(
            "pyo3_bindgen_report_recovery_{name}_{}_{}",
            process::id(),
            TEST_DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("create report recovery test directory");
        directory
    }

    #[test]
    fn recovery_without_report_path_is_a_noop() {
        let directory = test_directory("no_report");
        let ir = directory.join("schema.json");
        fs::write(&ir, "schema").expect("write report recovery IR fixture");
        let publication =
            PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&ir), None, None)
                .expect("snapshot report recovery publication targets")
                .acquire()
                .expect("acquire report recovery publication targets");

        write_report_recovery(&publication, &GenerationReport::empty())
            .expect("report recovery without a path succeeds");
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn recovery_failure_report_keeps_shape_and_empty_outputs() {
        let directory = test_directory("shape");
        let ir = directory.join("schema.json");
        let report_path = directory.join("report.json");
        fs::write(&ir, "schema").expect("write report recovery IR fixture");
        let publication = PublicationPlan::snapshot(
            PublicationPolicy::cli(),
            Some(&ir),
            None,
            Some(&report_path),
        )
        .expect("snapshot report recovery publication targets")
        .acquire()
        .expect("acquire report recovery publication targets");

        let resolved_report_path = publication
            .targets()
            .report()
            .expect("report target exists in recovery publication plan")
            .path()
            .display()
            .to_string();
        let message = failure_with_ir_read_report(&publication, "failed to read schema".to_owned());
        if cfg!(unix) {
            assert_eq!(message, "failed to read schema");
        } else {
            assert_eq!(
                message,
                format!(
                    "failed to read schema\nAdditionally, Report {resolved_report_path} was published, but parent directory synchronization is unsupported on this platform"
                )
            );
        }
        let report_text = fs::read_to_string(&report_path)
            .expect("recovery report is written to the requested path");
        let report: serde_json::Value =
            serde_json::from_str(&report_text).expect("recovery report is valid JSON");
        assert_eq!(report["outputs"], serde_json::json!([]));
        assert_eq!(report["diagnostics"][0]["code"], "ir_read_failed");
        let _ = fs::remove_dir_all(directory);
    }
}
