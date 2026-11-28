//! Opt-in command policy over the existing ordinary and paired facade sessions.

use crate::args::AnalysisArgs;
use crate::input::{self, ExternalIrProvenance, IrInputSession};
use crate::{
    Args, CliOperationCode, CliOperationFailure, CliOutcome, OperationCode, OperationFailure,
    reports,
};
use pyo3_bindgen::analysis::{AnalysisOutput, AnalysisOutputOptions, PrecisionPolicy};
use pyo3_bindgen::publication::{
    AnalysisOperationCode, AnalysisSession, IrArtifactOpenError, IrTarget, Request,
    SemanticOperationCode, SemanticSession, Session,
};
use pyo3_bindgen::selection::{
    ProducerAssessment, SelectionOptions, SelectionOutput, SelectionOutputOptions,
};
use pyo3_bindgen::{
    ArtifactStatus, Codegen, DiagnosticSeverity, GeneratedArtifact, GenerationOptions,
    GenerationReport, OutputMetadata,
};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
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

/// Generation and publication derive from the same analysis JSON request, so a mismatch is an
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

struct PreparedRequest {
    args: Args,
    publication: Publication,
    policy: Option<PrecisionPolicy>,
    sidecar: bool,
    semantic: bool,
    max_analysis_bytes: Option<usize>,
    write_if_changed: bool,
}

type ArtifactGeneration = Result<Artifacts, (CliOperationFailure, Box<GenerationReport>)>;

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

fn add_input_context(report: &mut GenerationReport, input: Option<&ExternalIrProvenance>) {
    if let Some(input) = input {
        input.attach(report);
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
    let (request, codegen) =
        match prepare_request(args, write_if_changed, analysis, options, selection, strict) {
            Ok(request) => request,
            Err(outcome) => return outcome,
        };
    acquire_input(request, codegen, max_ir_bytes)
}

fn prepare_request(
    args: Args,
    write_if_changed: bool,
    analysis: AnalysisArgs,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
    strict: bool,
) -> Result<(PreparedRequest, Codegen), CliOutcome> {
    let request = build_request(&args, &analysis, write_if_changed)?;
    let policy = match analysis.policy(options.literal_unions()) {
        Ok(policy) => policy,
        Err(failure) => {
            return Err(reject(
                request,
                analysis.analysis,
                analysis.semantic_manifest,
                failure,
            ));
        }
    };
    let sidecar = analysis.analysis.is_some();
    let semantic = analysis.semantic_manifest.is_some();
    let max_analysis_bytes = analysis.max_analysis_bytes;
    let publication = Publication::start(request, analysis.analysis, analysis.semantic_manifest)?;
    let codegen = match build_codegen(&args, strict, options, selection) {
        Ok(codegen) => codegen,
        Err(failure) => {
            return Err(publication.fail(
                GenerationReport::empty(),
                failure,
                "invalid_arguments",
                None,
            ));
        }
    };
    Ok((
        PreparedRequest {
            args,
            publication,
            policy,
            sidecar,
            semantic,
            max_analysis_bytes,
            write_if_changed,
        },
        codegen,
    ))
}

fn build_request(
    args: &Args,
    analysis: &AnalysisArgs,
    write_if_changed: bool,
) -> Result<Request, CliOutcome> {
    let output = match args.output_target() {
        Ok(output) => output,
        Err(message) => {
            return Err(reject(
                Request::new(args.ir.clone(), None, args.report.clone(), args.check),
                analysis.analysis.clone(),
                analysis.semantic_manifest.clone(),
                OperationFailure::new(OperationCode::InvalidArguments, message).into(),
            ));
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
        return Err(reject(
            request,
            analysis.analysis.clone(),
            analysis.semantic_manifest.clone(),
            OperationFailure::new(
                OperationCode::InvalidArguments,
                format!("{flag} requires --output or --output-dir"),
            )
            .into(),
        ));
    }
    Ok(request)
}

fn build_codegen(
    args: &Args,
    strict: bool,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> Result<Codegen, CliOperationFailure> {
    let mut config = args.config();
    config.strict_completeness = strict;
    let codegen = Codegen::new(config).with_generation_options(options);
    match selection {
        Some(selection) => codegen.with_selection(selection).map_err(|error| {
            OperationFailure::new(OperationCode::InvalidArguments, error.to_string()).into()
        }),
        None => Ok(codegen),
    }
}

fn acquire_input(request: PreparedRequest, codegen: Codegen, max_ir_bytes: usize) -> CliOutcome {
    let target = request.publication.ir_target();
    if let Some(target) = target {
        acquire_external_input(request, codegen, target, max_ir_bytes)
    } else {
        acquire_live_input(request, codegen)
    }
}

fn acquire_external_input(
    request: PreparedRequest,
    codegen: Codegen,
    target: IrTarget,
    max_ir_bytes: usize,
) -> CliOutcome {
    let snapshot = match input::read_external_schema_snapshot_with_policy(
        &request.publication,
        max_ir_bytes,
        request.args.deny_warnings,
    ) {
        Ok(snapshot) => snapshot,
        Err(failure) => {
            return request
                .publication
                .finish_failure(failure.operation.into(), *failure.report);
        }
    };
    tracing::debug!(input_bytes = snapshot.raw_bytes.len(), input_byte_limit = snapshot.byte_limit,
        input_sha256 = %snapshot.sha256, "bounded external IR source acquired");
    let (provenance, registration) = snapshot.into_codegen(codegen);
    let codegen = match registration {
        Ok(codegen) => codegen,
        Err(error) => {
            let mut report = GenerationReport::empty();
            add_input_context(&mut report, Some(&provenance));
            return request.publication.fail(
                report,
                OperationFailure::new(
                    OperationCode::GenerationFailed,
                    format!(
                        "Failed to build bindings from IR file {}:\n{}",
                        target.requested_path().display(),
                        error
                    ),
                )
                .into(),
                "ir_build_failed",
                None,
            );
        }
    };
    generate_artifacts(request, codegen, Some(provenance))
}

fn acquire_live_input(request: PreparedRequest, codegen: Codegen) -> CliOutcome {
    let mut codegen = match codegen.with_analysis() {
        Ok(codegen) => codegen,
        Err(error) => {
            return request.publication.fail(
                GenerationReport::empty(),
                OperationFailure::new(OperationCode::GenerationFailed, error.to_string()).into(),
                "generation_failed",
                None,
            );
        }
    };
    for module in &request.args.module_names {
        codegen = match codegen.module_name(module) {
            Ok(codegen) => codegen,
            Err(error) => {
                return request.publication.fail(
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
                );
            }
        };
    }
    generate_artifacts(request, codegen, None)
}

fn generate_artifacts(
    mut request: PreparedRequest,
    codegen: Codegen,
    provenance: Option<ExternalIrProvenance>,
) -> CliOutcome {
    let producer = if request.semantic {
        match provenance
            .as_ref()
            .map(ExternalIrProvenance::producer_assessment)
            .transpose()
        {
            Ok(producer) => producer,
            Err(message) => {
                return request.publication.fail(
                    GenerationReport::empty(),
                    OperationFailure::new(OperationCode::GenerationFailed, message).into(),
                    "generation_failed",
                    None,
                );
            }
        }
    } else {
        None
    };
    let generated = generate_for_request(&mut request, codegen, producer);
    let artifacts = match generated {
        Ok(artifacts) => artifacts,
        Err((failure, mut report)) => {
            report.outputs.clear();
            add_input_context(&mut report, provenance.as_ref());
            let code = failure.code().as_str();
            return request.publication.fail(*report, failure, code, None);
        }
    };
    publish_artifacts(request, provenance, artifacts)
}

fn generate_for_request(
    request: &mut PreparedRequest,
    codegen: Codegen,
    producer: Option<ProducerAssessment>,
) -> ArtifactGeneration {
    let policy = request.policy.take();
    if request.semantic {
        generate_semantic(codegen, request, producer, policy)
    } else if request.sidecar {
        generate_analysis(codegen, request.max_analysis_bytes, policy)
    } else {
        generate_precision_only(
            codegen,
            policy.expect("precision-only request has a policy"),
        )
    }
}

fn generate_semantic(
    codegen: Codegen,
    request: &PreparedRequest,
    producer: Option<ProducerAssessment>,
    policy: Option<PrecisionPolicy>,
) -> ArtifactGeneration {
    let mut options = SelectionOutputOptions::default();
    if request.sidecar {
        options = options.with_analysis(analysis_output_options(request.max_analysis_bytes));
    }
    if let Some(policy) = policy {
        options = options.with_precision(policy);
    }
    if let Some(producer) = producer {
        options = options.with_producer(producer);
    }
    codegen
        .generate_artifact_with_selection_output(options)
        .map(|output| Artifacts::Semantic(Box::new(output)))
        .map_err(|failure| generation_error(failure.code(), failure.report(), failure.to_string()))
}

fn generate_analysis(
    codegen: Codegen,
    max_analysis_bytes: Option<usize>,
    policy: Option<PrecisionPolicy>,
) -> ArtifactGeneration {
    let mut options = analysis_output_options(max_analysis_bytes);
    if let Some(policy) = policy {
        options = options.with_precision(policy);
    }
    codegen
        .generate_artifact_with_analysis_output(options)
        .map(|output| Artifacts::Analysis(Box::new(output)))
        .map_err(|failure| generation_error(failure.code(), failure.report(), failure.to_string()))
}

fn generate_precision_only(codegen: Codegen, policy: PrecisionPolicy) -> ArtifactGeneration {
    codegen
        .generate_artifact_with_precision(policy)
        .map(|output| Artifacts::Rust(Box::new(output.into_parts().0.into_parts().0)))
        .map_err(|failure| generation_error(failure.code(), failure.report(), failure.to_string()))
}

fn analysis_output_options(maximum: Option<usize>) -> AnalysisOutputOptions {
    maximum.map_or_else(AnalysisOutputOptions::default, |maximum| {
        AnalysisOutputOptions::default().with_max_bytes(maximum)
    })
}

fn generation_error(
    code: &str,
    report: &GenerationReport,
    message: String,
) -> (CliOperationFailure, Box<GenerationReport>) {
    (
        generation_failure(code, report, message),
        Box::new(report.clone()),
    )
}

fn publish_artifacts(
    request: PreparedRequest,
    provenance: Option<ExternalIrProvenance>,
    artifacts: Artifacts,
) -> CliOutcome {
    let generated = artifacts.generated();
    let check = request.args.check;
    let write_if_changed = request.write_if_changed;
    let mut publication = request.publication;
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
    add_input_context(&mut report, provenance.as_ref());
    if let Some(failure) = reports::apply_warning_policy(&request.args, &mut report) {
        return publication.finish_failure(failure.into(), report);
    }
    if check {
        check_outputs(publication, &artifacts, report)
    } else {
        deliver_outputs(publication, write_if_changed, &artifacts, report)
    }
}

fn check_outputs(
    mut publication: Publication,
    artifacts: &Artifacts,
    mut report: GenerationReport,
) -> CliOutcome {
    let output = publication.output_path();
    let statuses = match publication.check(artifacts) {
        Ok(statuses) => statuses,
        Err(failure) => {
            let code = failure.code().as_str();
            return publication.fail(report, failure, code, None);
        }
    };
    record_drift(&publication, statuses, output.as_deref(), &mut report);
    if let Some(code) = drift_failure_code(statuses) {
        return publication.finish_failure(
            CliOperationFailure::new(code, "generated artifacts differ from existing files"),
            report,
        );
    }
    report
        .outputs
        .push(output_metadata(output.as_deref(), artifacts));
    finish_report(publication, report)
}

fn deliver_outputs(
    mut publication: Publication,
    write_if_changed: bool,
    artifacts: &Artifacts,
    mut report: GenerationReport,
) -> CliOutcome {
    let output = publication.output_path();
    let result = publication.deliver(artifacts, write_if_changed);
    if publication.output_published() {
        report
            .outputs
            .push(output_metadata(output.as_deref(), artifacts));
    }
    if let Err(failure) = result {
        let code = failure.code().as_str();
        return publication.fail(report, failure, code, None);
    }
    let generated = artifacts.generated();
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
    finish_report(publication, report)
}

fn finish_report(mut publication: Publication, report: GenerationReport) -> CliOutcome {
    if let Some(failure) = publication.publish_report(&report) {
        if failure.code().legacy_code() == OperationCode::ArtifactRevalidationFailed {
            return publication.fail(report, failure, "artifact_revalidation_failed", None);
        }
    }
    publication.finish()
}

fn output_metadata(output: Option<&Path>, artifacts: &Artifacts) -> OutputMetadata {
    let generated = artifacts.generated();
    OutputMetadata::from_path_bytes(
        if output.is_some() { "file" } else { "stdout" },
        output,
        generated.artifact.bytes(),
    )
}

fn record_drift(
    publication: &Publication,
    statuses: (
        ArtifactStatus,
        Option<ArtifactStatus>,
        Option<ArtifactStatus>,
    ),
    output: Option<&Path>,
    report: &mut GenerationReport,
) {
    let (rust, sidecar, semantic) = statuses;
    if rust == ArtifactStatus::Drifted {
        report.push_error(
            "output_drift",
            output.map(|path| path.display().to_string()),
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
}

fn drift_failure_code(
    (rust, sidecar, semantic): (
        ArtifactStatus,
        Option<ArtifactStatus>,
        Option<ArtifactStatus>,
    ),
) -> Option<CliOperationCode> {
    if rust == ArtifactStatus::Drifted {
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
    }
}
