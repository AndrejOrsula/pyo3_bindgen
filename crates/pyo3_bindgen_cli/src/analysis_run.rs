//! Opt-in command policy over the existing ordinary and paired facade sessions.

use crate::args::AnalysisArgs;
use crate::input::{self, ExternalIrSnapshot, IrInputSession};
use crate::{
    Args, CliOperationCode, CliOperationFailure, CliOutcome, OperationCode, OperationFailure,
    reports,
};
use pyo3_bindgen::analysis::{AnalysisOutput, AnalysisOutputOptions};
use pyo3_bindgen::publication::{
    AnalysisOperationCode, AnalysisSession, IrArtifactOpenError, IrTarget, Request,
    SemanticOperationCode, SemanticSession, Session,
};
use pyo3_bindgen::selection::{
    ProducerAssessment, SelectionOptions, SelectionOutput, SelectionOutputOptions,
};
use pyo3_bindgen::{
    ArtifactStatus, Codegen, DiagnosticSeverity, ExternalIrSourceContext, GeneratedArtifact,
    GenerationOptions, GenerationReport, OutputMetadata,
};
use std::fs::File;
use std::io;
use std::path::PathBuf;
use tracing::field::Empty;

enum Publication {
    Ordinary(Session),
    Analysis(AnalysisSession),
    Semantic(SemanticSession),
}

impl IrInputSession for Publication {
    fn ir_target(&self) -> Option<IrTarget> {
        match self {
            Self::Ordinary(session) => session.ir_target(),
            Self::Analysis(session) => session.ir_target(),
            Self::Semantic(session) => session.ir_target(),
        }
    }
    fn revalidate(&self) -> Result<(), String> {
        match self {
            Self::Ordinary(session) => session.revalidate(),
            Self::Analysis(session) => session.revalidate(),
            Self::Semantic(session) => session.revalidate(),
        }
    }
    fn open_ir(&self) -> Result<File, IrArtifactOpenError> {
        match self {
            Self::Ordinary(session) => session.open_ir(),
            Self::Analysis(session) => session.open_ir(),
            Self::Semantic(session) => session.open_ir(),
        }
    }
}

impl Publication {
    fn start(
        request: Request,
        analysis: Option<PathBuf>,
        semantic: Option<PathBuf>,
    ) -> Result<Self, CliOutcome> {
        if let Some(path) = semantic {
            let mut request = request.with_semantic_manifest(path);
            if let Some(path) = analysis {
                request = request.with_analysis(path);
            }
            return request.start().map(Self::Semantic).map_err(Into::into);
        }
        match analysis {
            Some(path) => request
                .with_analysis(path)
                .start()
                .map(Self::Analysis)
                .map_err(Into::into),
            None => request.start().map(Self::Ordinary).map_err(Into::into),
        }
    }
    fn observe_report(&mut self, report: &GenerationReport) {
        match self {
            Self::Ordinary(session) => session.observe_report(report),
            Self::Analysis(session) => session.observe_report(report),
            Self::Semantic(session) => session.observe_report(report),
        }
    }
    fn output_path(&self) -> Option<PathBuf> {
        match self {
            Self::Ordinary(session) => session.output_path(),
            Self::Analysis(session) => session.output_path(),
            Self::Semantic(session) => session.output_path(),
        }
    }
    fn analysis_path(&self) -> Option<PathBuf> {
        match self {
            Self::Ordinary(_) => None,
            Self::Analysis(session) => session.analysis_path(),
            Self::Semantic(session) => session.analysis_path(),
        }
    }
    fn semantic_path(&self) -> Option<PathBuf> {
        match self {
            Self::Semantic(session) => session.semantic_path(),
            _ => None,
        }
    }
    fn output_published(&self) -> bool {
        match self {
            Self::Ordinary(session) => session.output_published(),
            Self::Analysis(session) => session.output_published(),
            Self::Semantic(session) => session.output_published(),
        }
    }
    fn finish_failure(self, primary: CliOperationFailure, report: GenerationReport) -> CliOutcome {
        let outcome: CliOutcome = match self {
            Self::Ordinary(session) => session.finish_failure(primary.legacy(), report).into(),
            Self::Analysis(session) => session.finish_failure(primary.publication(), report).into(),
            Self::Semantic(session) => session
                .finish_failure(primary.semantic_publication(), report)
                .into(),
        };
        outcome.with_primary(primary)
    }
    fn fail(
        self,
        mut report: GenerationReport,
        primary: CliOperationFailure,
        diagnostic: &'static str,
        path: Option<String>,
    ) -> CliOutcome {
        if !report
            .diagnostics
            .iter()
            .any(|item| item.code == diagnostic && item.severity == DiagnosticSeverity::Error)
        {
            report.push_error(diagnostic, path, primary.message().to_owned());
        }
        self.finish_failure(primary, report)
    }
    fn finish(self) -> CliOutcome {
        match self {
            Self::Ordinary(session) => session.finish(Vec::new()).into(),
            Self::Analysis(session) => session.finish().into(),
            Self::Semantic(session) => session.finish().into(),
        }
    }
    fn publish_report(&mut self, report: &GenerationReport) -> Option<CliOperationFailure> {
        match self {
            Self::Ordinary(session) => session.publish_report(report).map(Into::into),
            Self::Analysis(session) => session.publish_report(report).map(Into::into),
            Self::Semantic(session) => session.publish_report(report).map(Into::into),
        }
    }
    fn check(
        &mut self,
        artifacts: &Artifacts,
    ) -> Result<
        (
            ArtifactStatus,
            Option<ArtifactStatus>,
            Option<ArtifactStatus>,
        ),
        CliOperationFailure,
    > {
        match (self, artifacts) {
            (Self::Ordinary(session), Artifacts::Rust(output)) => session
                .check_output(&output.artifact, true)
                .map(|status| (status, None, None))
                .map_err(Into::into),
            (Self::Analysis(session), Artifacts::Analysis(output)) => session
                .check_output(output, true)
                .map(|status| (status.output(), Some(status.analysis()), None))
                .map_err(Into::into),
            (Self::Semantic(session), Artifacts::Semantic(output)) => session
                .check_output(output, true)
                .map(|status| (status.output(), status.analysis(), Some(status.semantic())))
                .map_err(Into::into),
            _ => Err(mismatched_artifacts()),
        }
    }
    fn deliver(
        &mut self,
        artifacts: &Artifacts,
        write_if_changed: bool,
    ) -> Result<(), CliOperationFailure> {
        match (self, artifacts) {
            (Self::Ordinary(session), Artifacts::Rust(output)) => {
                if session.output_path().is_none() {
                    session.write_stdout(&output.artifact, &mut io::stdout())
                } else if write_if_changed {
                    session
                        .publish_output_if_changed(&output.artifact)
                        .map(|_| ())
                } else {
                    session.publish_output(&output.artifact)
                }
                .map_err(Into::into)
            }
            (Self::Analysis(session), Artifacts::Analysis(output)) => {
                if session.output_path().is_some() {
                    session.publish_output(output)
                } else {
                    session.write_stdout(output, &mut io::stdout())
                }
                .map_err(Into::into)
            }
            (Self::Semantic(session), Artifacts::Semantic(output)) => {
                if session.output_path().is_some() {
                    session.publish_output(output)
                } else {
                    session.write_stdout(output, &mut io::stdout())
                }
                .map_err(Into::into)
            }
            _ => Err(mismatched_artifacts()),
        }
    }
}

/// Generation and publication derive from the same sidecar request, so a mismatch is an
/// internal error rather than a user-visible mode.
fn mismatched_artifacts() -> CliOperationFailure {
    OperationFailure::new(
        OperationCode::GenerationFailed,
        "generation and publication use the same sidecar request".to_owned(),
    )
    .into()
}

enum Artifacts {
    Rust(Box<GeneratedArtifact>),
    Analysis(Box<AnalysisOutput>),
    Semantic(Box<SelectionOutput>),
}

impl Artifacts {
    fn generated(&self) -> &GeneratedArtifact {
        match self {
            Self::Rust(output) => output,
            Self::Analysis(output) => output.analyzed().generated(),
            Self::Semantic(output) => output.selected().generated(),
        }
    }
}

fn reject(
    request: Request,
    analysis: Option<PathBuf>,
    semantic: Option<PathBuf>,
    failure: CliOperationFailure,
) -> CliOutcome {
    let mut report = GenerationReport::empty();
    report.push_error(failure.code().as_str(), None, failure.message().to_owned());
    if let Some(path) = semantic {
        let mut request = request.with_semantic_manifest(path);
        if let Some(path) = analysis {
            request = request.with_analysis(path);
        }
        let outcome: CliOutcome = request
            .reject_with_report(failure.semantic_publication(), report)
            .into();
        return outcome.with_primary(failure);
    }
    let outcome: CliOutcome = match analysis {
        Some(path) => request
            .with_analysis(path)
            .reject_with_report(failure.publication(), report)
            .into(),
        None => request.reject_with_report(failure.legacy(), report).into(),
    };
    outcome.with_primary(failure)
}

struct InputContext {
    bytes: usize,
    sha256: String,
    byte_limit: usize,
    warnings: input::BareWarningSummary,
    capture_metadata: input::CaptureMetadata,
    stub_metadata: input::StubMetadata,
}

impl InputContext {
    fn producer_assessment(&self) -> Result<ProducerAssessment, String> {
        let capture = self.capture_metadata.producer_assessment()?;
        let stub = self.stub_metadata.producer_assessment()?;
        match (capture.status(), stub.status()) {
            ("recognized", "recognized") => {
                let capture_hash = capture
                    .schema_sha256()
                    .expect("recognized capture assessment has a schema hash");
                let stub_hash = stub
                    .schema_sha256()
                    .expect("recognized stub assessment has a schema hash");
                debug_assert_eq!(
                    capture_hash, stub_hash,
                    "recognized capture and stub assessments must share one schema hash"
                );
                ProducerAssessment::recognized(
                    capture.source_complete().unwrap_or(false)
                        && stub.source_complete().unwrap_or(false),
                    capture.representation_complete().unwrap_or(false)
                        && stub.representation_complete().unwrap_or(false),
                    capture_hash,
                )
                .map_err(|error| error.to_string())
            }
            ("recognized", _) => Ok(capture),
            (_, "recognized") => Ok(stub),
            _ if !matches!(self.capture_metadata, input::CaptureMetadata::Absent) => Ok(capture),
            _ => Ok(stub),
        }
    }
}

fn add_input_context(report: &mut GenerationReport, input: Option<&InputContext>) {
    if let Some(input) = input {
        reports::attach_external_ir_provenance(
            report,
            input.bytes,
            &input.sha256,
            input.byte_limit,
        );
        reports::attach_external_ir_warning_summary(report, &input.warnings);
        input.capture_metadata.attach(report);
        input.stub_metadata.attach(report);
    }
}

fn generation_failure(
    code: &str,
    report: &GenerationReport,
    message: String,
) -> CliOperationFailure {
    let code = if report
        .diagnostics
        .iter()
        .any(|item| item.code == "strict_completeness_failed")
    {
        OperationCode::StrictCompletenessFailed.into()
    } else {
        match code {
            "precision_empty_selection" => CliOperationCode::PrecisionEmptySelection,
            "precision_limit_exceeded" => CliOperationCode::PrecisionLimitExceeded,
            "analysis_byte_limit_exceeded" => CliOperationCode::AnalysisByteLimitExceeded,
            _ => OperationCode::GenerationFailed.into(),
        }
    };
    CliOperationFailure::new(code, message)
}

pub(crate) fn run(
    args: Args,
    max_ir_bytes: usize,
    strict: bool,
    write_if_changed: bool,
    analysis: AnalysisArgs,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> CliOutcome {
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.run",
        operation_id = Empty,
        source = if args.ir.is_some() {
            "external_ir"
        } else {
            "live"
        },
        check = args.check,
        output_requested = args.output.is_some() || args.output_dir.is_some(),
        report_requested = args.report.is_some(),
        analysis_requested = analysis.analysis.is_some(),
        semantic_requested = analysis.semantic_manifest.is_some(),
        precision_requested = analysis.precision_budget.is_some(),
    );
    let _entered = span.enter();
    tracing::info!(operation_id = "unavailable", "CLI run started");
    let outcome = run_inner(
        args,
        max_ir_bytes,
        strict,
        write_if_changed,
        analysis,
        options,
        selection,
    );
    span.record("operation_id", outcome.operation_id());
    let code = outcome
        .failure()
        .map_or("ok", |failure| failure.primary().code().as_str());
    tracing::info!(
        operation_id = outcome.operation_id(),
        exit_class = outcome.exit_class().code(),
        outcome = if outcome.failure().is_none() {
            "success"
        } else {
            "failure"
        },
        operation_code = code,
        "publication operation completed"
    );
    if let Some(failure) = outcome.failure() {
        tracing::error!(
            operation_id = outcome.operation_id(),
            exit_class = outcome.exit_class().code(),
            operation_code = code,
            "CLI run failed"
        );
        tracing::debug!(error = %failure.message(), "CLI failure detail");
    } else {
        tracing::info!(
            operation_id = outcome.operation_id(),
            exit_class = outcome.exit_class().code(),
            operation_code = code,
            "CLI run completed"
        );
    }
    outcome
}

fn run_inner(
    args: Args,
    max_ir_bytes: usize,
    strict: bool,
    write_if_changed: bool,
    analysis: AnalysisArgs,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> CliOutcome {
    let output = match args.output_target() {
        Ok(output) => output,
        Err(message) => {
            return reject(
                Request::new(args.ir, None, args.report, args.check),
                analysis.analysis,
                analysis.semantic_manifest,
                OperationFailure::new(OperationCode::InvalidArguments, message).into(),
            );
        }
    };
    let request = Request::new(
        args.ir.clone(),
        output.clone(),
        args.report.clone(),
        args.check,
    )
    .with_write_if_changed(write_if_changed);
    if (args.check || write_if_changed) && output.is_none() {
        let flag = if args.check {
            "--check"
        } else {
            "--write-if-changed"
        };
        return reject(
            request,
            analysis.analysis,
            analysis.semantic_manifest,
            OperationFailure::new(
                OperationCode::InvalidArguments,
                format!("{flag} requires --output or --output-dir"),
            )
            .into(),
        );
    }
    let policy = match analysis.policy(options.literal_unions()) {
        Ok(policy) => policy,
        Err(failure) => {
            return reject(
                request,
                analysis.analysis,
                analysis.semantic_manifest,
                failure,
            );
        }
    };
    let sidecar = analysis.analysis.is_some();
    let semantic = analysis.semantic_manifest.is_some();
    let mut publication =
        match Publication::start(request, analysis.analysis, analysis.semantic_manifest) {
            Ok(publication) => publication,
            Err(outcome) => return outcome,
        };
    let mut config = args.config();
    config.strict_completeness = strict;
    let mut codegen = Codegen::new(config).with_generation_options(options);
    if let Some(selection) = selection {
        codegen = match codegen.with_selection(selection) {
            Ok(codegen) => codegen,
            Err(error) => {
                return publication.fail(
                    GenerationReport::empty(),
                    OperationFailure::new(OperationCode::InvalidArguments, error.to_string())
                        .into(),
                    "invalid_arguments",
                    None,
                );
            }
        };
    }
    let mut input = None;
    if let Some(target) = publication.ir_target() {
        let snapshot = match input::read_external_schema_snapshot_with_policy(
            &publication,
            max_ir_bytes,
            args.deny_warnings,
        ) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                return publication.finish_failure(failure.operation.into(), *failure.report);
            }
        };
        tracing::debug!(input_bytes = snapshot.raw_bytes.len(), input_byte_limit = snapshot.byte_limit,
            input_sha256 = %snapshot.sha256, "bounded external IR source acquired");
        let metadata = input::external_ir_metadata(
            &snapshot.schema,
            &snapshot.raw_bytes,
            snapshot.accepted_envelope,
        );
        let context = ExternalIrSourceContext::bounded(
            snapshot.sha256.clone(),
            snapshot.raw_bytes.len(),
            snapshot.byte_limit,
            "cli:bounded_file_snapshot",
        );
        // Move the schema into generation; retain only transport/provenance facts afterward.
        let ExternalIrSnapshot {
            schema,
            raw_bytes,
            sha256,
            byte_limit,
            warning_summary,
            capture_metadata,
            stub_metadata,
            ..
        } = snapshot;
        input = Some(InputContext {
            bytes: raw_bytes.len(),
            sha256,
            byte_limit,
            warnings: warning_summary,
            capture_metadata,
            stub_metadata,
        });
        codegen = match metadata
            .and_then(|metadata| match metadata {
                Some(metadata) => codegen.with_external_ir_metadata(metadata),
                None => Ok(codegen),
            })
            .and_then(|codegen| {
                context.and_then(|context| {
                    codegen.modules_from_ir_with_source_context(schema, context)
                })
            }) {
            Ok(codegen) => codegen,
            Err(error) => {
                let mut report = GenerationReport::empty();
                add_input_context(&mut report, input.as_ref());
                return publication.fail(
                    report,
                    OperationFailure::new(
                        OperationCode::GenerationFailed,
                        format!(
                            "Failed to build bindings from IR file {}:\n{error}",
                            target.requested_path().display()
                        ),
                    )
                    .into(),
                    "ir_build_failed",
                    None,
                );
            }
        };
    } else {
        codegen = match codegen.with_analysis() {
            Ok(codegen) => codegen,
            Err(error) => {
                return publication.fail(
                    GenerationReport::empty(),
                    OperationFailure::new(OperationCode::GenerationFailed, error.to_string())
                        .into(),
                    "generation_failed",
                    None,
                );
            }
        };
        for module in &args.module_names {
            codegen =
                match codegen.module_name(module) {
                    Ok(codegen) => codegen,
                    Err(error) => return publication.fail(
                        GenerationReport::empty(),
                        OperationFailure::new(
                            OperationCode::ModuleParseFailed,
                            format!(
                                "Failed to parse the content of '{module}' Python module:\n{error}"
                            ),
                        )
                        .into(),
                        "module_parse_failed",
                        Some(module.clone()),
                    ),
                };
        }
    }
    let generated = if semantic {
        let mut options = SelectionOutputOptions::default();
        if sidecar {
            let mut analysis_options = AnalysisOutputOptions::default();
            if let Some(maximum) = analysis.max_analysis_bytes {
                analysis_options = analysis_options.with_max_bytes(maximum);
            }
            options = options.with_analysis(analysis_options);
        }
        if let Some(policy) = policy {
            options = options.with_precision(policy);
        }
        if let Some(input) = input.as_ref() {
            match input.producer_assessment() {
                Ok(producer) => options = options.with_producer(producer),
                Err(message) => {
                    return publication.fail(
                        GenerationReport::empty(),
                        OperationFailure::new(OperationCode::GenerationFailed, message).into(),
                        "generation_failed",
                        None,
                    );
                }
            }
        }
        codegen
            .generate_artifact_with_selection_output(options)
            .map(|output| Artifacts::Semantic(Box::new(output)))
            .map_err(|failure| {
                (
                    generation_failure(failure.code(), failure.report(), failure.to_string()),
                    failure.report().clone(),
                )
            })
    } else if sidecar {
        let mut options = AnalysisOutputOptions::default();
        if let Some(maximum) = analysis.max_analysis_bytes {
            options = options.with_max_bytes(maximum);
        }
        if let Some(policy) = policy {
            options = options.with_precision(policy);
        }
        codegen
            .generate_artifact_with_analysis_output(options)
            .map(|output| Artifacts::Analysis(Box::new(output)))
            .map_err(|failure| {
                (
                    generation_failure(failure.code(), failure.report(), failure.to_string()),
                    failure.report().clone(),
                )
            })
    } else {
        codegen
            .generate_artifact_with_precision(
                policy.expect("analysis mode without a sidecar requires precision"),
            )
            .map(|output| Artifacts::Rust(Box::new(output.into_parts().0.into_parts().0)))
            .map_err(|failure| {
                (
                    generation_failure(failure.code(), failure.report(), failure.to_string()),
                    failure.report().clone(),
                )
            })
    };
    let artifacts = match generated {
        Ok(artifacts) => artifacts,
        Err((failure, mut report)) => {
            report.outputs.clear();
            add_input_context(&mut report, input.as_ref());
            let code = failure.code().as_str();
            return publication.fail(report, failure, code, None);
        }
    };
    let generated = artifacts.generated();
    publication.observe_report(&generated.report);
    tracing::info!(
        operation_id = generated
            .report
            .operation_id
            .as_deref()
            .unwrap_or("unavailable"),
        modules = generated.report.modules.len(),
        diagnostics = generated.report.diagnostics.len(),
        "bindings generated"
    );
    let mut report = generated.report.clone();
    report.outputs.clear();
    add_input_context(&mut report, input.as_ref());
    let mut warning_failed = false;
    reports::apply_warning_policy(&args, &mut report, &mut warning_failed);
    if warning_failed {
        let message = report
            .diagnostics
            .iter()
            .filter(|item| {
                matches!(
                    item.code.as_str(),
                    "warning_policy" | "warning_budget_exceeded"
                )
            })
            .map(|item| item.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return publication.finish_failure(
            OperationFailure::new(OperationCode::WarningPolicyFailed, message).into(),
            report,
        );
    }
    let output = publication.output_path();
    let delivered = || {
        OutputMetadata::from_path_bytes(
            if output.is_some() { "file" } else { "stdout" },
            output.as_deref(),
            generated.artifact.bytes(),
        )
    };
    if args.check {
        match publication.check(&artifacts) {
            Ok((rust, sidecar, semantic)) => {
                if rust == ArtifactStatus::Drifted {
                    report.push_error(
                        "output_drift",
                        output.as_ref().map(|path| path.display().to_string()),
                        "generated Rust output drift detected",
                    );
                }
                if sidecar == Some(ArtifactStatus::Drifted) {
                    report.push_error(
                        "analysis_drift",
                        publication
                            .analysis_path()
                            .map(|path| path.display().to_string()),
                        "generated analysis output drift detected",
                    );
                }
                if semantic == Some(ArtifactStatus::Drifted) {
                    report.push_error(
                        "semantic_manifest_drift",
                        publication
                            .semantic_path()
                            .map(|path| path.display().to_string()),
                        "generated semantic manifest drift detected",
                    );
                }
                let code = if rust == ArtifactStatus::Drifted {
                    Some(OperationCode::OutputCheckFailed.into())
                } else if semantic == Some(ArtifactStatus::Drifted) {
                    Some(CliOperationCode::SemanticPublication(
                        SemanticOperationCode::CheckFailed,
                    ))
                } else if sidecar == Some(ArtifactStatus::Drifted) {
                    Some(CliOperationCode::Publication(
                        AnalysisOperationCode::CheckFailed,
                    ))
                } else {
                    None
                };
                if let Some(code) = code {
                    return publication.finish_failure(
                        CliOperationFailure::new(
                            code,
                            "generated artifacts differ from existing files",
                        ),
                        report,
                    );
                }
                report.outputs.push(delivered());
            }
            Err(failure) => {
                let code = failure.code().as_str();
                return publication.fail(report, failure, code, None);
            }
        }
    } else {
        let result = publication.deliver(&artifacts, write_if_changed);
        if publication.output_published() {
            report.outputs.push(delivered());
        }
        if let Err(failure) = result {
            let code = failure.code().as_str();
            return publication.fail(report, failure, code, None);
        }
        tracing::info!(
            operation_id = report.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = if output.is_some() {
                "output_file"
            } else {
                "stdout"
            },
            bytes = generated.artifact.len(),
            "bindings delivered"
        );
    }
    if let Some(failure) = publication.publish_report(&report) {
        if failure.code().legacy_code() == OperationCode::ArtifactRevalidationFailed {
            return publication.fail(report, failure, "artifact_revalidation_failed", None);
        }
    }
    publication.finish()
}
