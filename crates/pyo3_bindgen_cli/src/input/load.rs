//! Publication-session coordination and CLI error classification for external IR.

use super::{ExternalIrInputError, ExternalIrSnapshot, read_external_ir_snapshot_with_policy};
use crate::outcome::{OperationCode, OperationFailure};
use pyo3_bindgen::GenerationReport;
use pyo3_bindgen::publication::{self, IrArtifactOpenError};
use std::fs::File;
use std::{fs, io};

pub(crate) struct ExternalIrLoadFailure {
    pub(crate) operation: OperationFailure,
    pub(crate) report: Box<GenerationReport>,
}

fn external_ir_failure(
    operation_code: OperationCode,
    diagnostic_code: &'static str,
    path: Option<String>,
    message: String,
) -> ExternalIrLoadFailure {
    let mut report = GenerationReport::empty();
    report.push_error(diagnostic_code, path, message.clone());
    ExternalIrLoadFailure {
        operation: OperationFailure::new(operation_code, message),
        report: Box::new(report),
    }
}

/// The shared transport needs only the facade's captured target and guarded open.
pub(crate) trait IrInputSession {
    fn ir_target(&self) -> Option<publication::IrTarget>;
    fn revalidate(&self) -> Result<(), String>;
    fn open_ir(&self) -> Result<File, IrArtifactOpenError>;
}

impl IrInputSession for publication::Session {
    fn ir_target(&self) -> Option<publication::IrTarget> {
        self.ir_target()
    }
    fn revalidate(&self) -> Result<(), String> {
        self.revalidate()
    }
    fn open_ir(&self) -> Result<File, IrArtifactOpenError> {
        self.open_ir()
    }
}

#[cfg(test)]
pub(crate) fn external_ir_open_failure(
    publication: &mut publication::Session,
    error: IrArtifactOpenError,
) -> ExternalIrLoadFailure {
    let failure = ir_open_failure(publication, error);
    publication.publish_report_recovery(&failure.report);
    failure
}

fn ir_open_failure(
    publication: &impl IrInputSession,
    error: IrArtifactOpenError,
) -> ExternalIrLoadFailure {
    let (operation_code, diagnostic_code) = match &error {
        IrArtifactOpenError::NoPath | IrArtifactOpenError::Read(_) => {
            (OperationCode::InputReadFailed, "ir_read_failed")
        }
        IrArtifactOpenError::Revalidation(_) => (
            OperationCode::ArtifactRevalidationFailed,
            "artifact_revalidation_failed",
        ),
    };
    external_ir_failure(
        operation_code,
        diagnostic_code,
        None,
        format!(
            "Failed to read IR file {}: {error}",
            publication.ir_target().map_or_else(
                || "<unspecified>".to_owned(),
                |target| target.requested_path().display().to_string()
            )
        ),
    )
}

pub(crate) fn load_external_schema_snapshot(
    publication: &mut publication::Session,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrLoadFailure> {
    let result = read_external_schema_snapshot_with_policy(publication, limit, deny_warnings);
    if let Err(failure) = &result {
        publication.publish_report_recovery(&failure.report);
    }
    result
}

pub(crate) fn read_external_schema_snapshot_with_policy(
    publication: &impl IrInputSession,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrLoadFailure> {
    let Some(ir_target) = publication.ir_target() else {
        let message = "publication request has no IR path".to_owned();
        return Err(external_ir_failure(
            OperationCode::InputReadFailed,
            "ir_read_failed",
            None,
            message,
        ));
    };
    let ir_path = ir_target.requested_path().to_owned();
    let was_present_at_snapshot = ir_target.was_present_at_snapshot();
    let span = tracing::info_span!("pyo3_bindgen.cli.ir.read",);
    let _entered = span.enter();

    if let Err(error) = publication.revalidate() {
        let operation_code = match fs::metadata(&ir_path) {
            Err(error)
                if !was_present_at_snapshot
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
            {
                OperationCode::InputReadFailed
            }
            _ => OperationCode::ArtifactRevalidationFailed,
        };
        let diagnostic_code = if operation_code == OperationCode::InputReadFailed {
            "ir_read_failed"
        } else {
            "artifact_revalidation_failed"
        };
        let message = format!("Failed to read IR file {}: {error}", ir_path.display());
        return Err(external_ir_failure(
            operation_code,
            diagnostic_code,
            None,
            message,
        ));
    }
    let ir_file = publication
        .open_ir()
        .map_err(|error| ir_open_failure(publication, error))?;
    if let Err(error) = publication.revalidate() {
        let message = format!("Failed to read IR file {}: {error}", ir_path.display());
        return Err(external_ir_failure(
            OperationCode::ArtifactRevalidationFailed,
            "artifact_revalidation_failed",
            None,
            message,
        ));
    }

    let absolute_path = ir_path;
    let snapshot =
        read_external_ir_snapshot_with_policy(ir_file, limit, deny_warnings).map_err(|error| {
            let (operation_code, diagnostic_code, path, message) = match error {
                ExternalIrInputError::Read(error) => (
                    OperationCode::InputReadFailed,
                    "ir_read_failed",
                    None,
                    format!(
                        "Failed to read IR file {}: {error}",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::TooLarge { limit } => (
                    OperationCode::InputLimitExceeded,
                    "ir_input_too_large",
                    None,
                    format!(
                        "IR file {} exceeds the configured limit of {limit} bytes",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::Parse(error) => (
                    OperationCode::InputParseFailed,
                    "ir_parse_failed",
                    None,
                    format!(
                        "Failed to parse IR file {}: {error}",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::BareWarningPolicy { path } => (
                    OperationCode::WarningPolicyFailed,
                    "warning_policy",
                    Some(path),
                    "bare external IR contains unknown fields, but --deny-warnings is set"
                        .to_owned(),
                ),
                error => {
                    let code = error.code();
                    let path = error.report_path();
                    (
                        OperationCode::InputContractFailed,
                        code,
                        path,
                        format!(
                            "Failed to decode IR file {}: {error}",
                            absolute_path.display()
                        ),
                    )
                }
            };
            external_ir_failure(operation_code, diagnostic_code, path, message)
        })?;
    for _ in snapshot.warnings() {
        tracing::warn!(
            code = "ir_bare_unknown_field",
            "bare external IR contains an unknown field"
        );
    }
    snapshot.capture_metadata.emit_events();
    snapshot.stub_metadata.emit_events();
    tracing::debug!(
        bytes = snapshot.raw_bytes.len(),
        sha256 = %snapshot.sha256,
        "external IR read"
    );

    Ok(snapshot)
}
