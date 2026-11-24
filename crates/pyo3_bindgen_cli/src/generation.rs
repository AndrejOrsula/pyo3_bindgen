#[cfg(test)]
use crate::CliArgs;
use crate::{Args, OperationCode, OperationFailure, args, input, reports};
#[cfg(test)]
use crate::{DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, ExitClass};
use pyo3_bindgen::publication::{Outcome, Request, Session};
use pyo3_bindgen::{
    Codegen, GeneratedArtifact, GeneratedArtifactFailure, GenerationOptions, GenerationReport,
    OutputMetadata, RustArtifact,
};
use std::io;
use std::path::Path;

#[cfg(test)]
use crate::input::external_ir_open_failure;
#[cfg(test)]
use crate::locking::LOCK_OWNER_COUNTER;
#[cfg(all(test, unix))]
use crate::reports::revalidate_ir_artifacts_for_read;
#[cfg(test)]
use crate::reports::{
    inject_report_directory_sync_failure_once, inject_report_platform_unsupported_once,
    inject_report_write_failure_once,
};
#[cfg(test)]
use clap::Parser;
#[cfg(test)]
use pyo3_bindgen::publication::IrArtifactOpenError;
use pyo3_bindgen::selection::SelectionOptions;
#[cfg(test)]
use pyo3_bindgen::{PublicationPlan, PublicationPolicy};
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::Ordering;
use tracing::field::Empty;

/// Runs the CLI with process level defaults.
///
/// # Errors
///
/// Returns an error when argument processing, generation, or output publication fails.
pub fn run(args: Args) -> Result<(), String> {
    run_with_process_policy(
        args,
        args::DEFAULT_MAX_IR_BYTES,
        false,
        false,
        GenerationOptions::new(),
        None,
    )
    .into_legacy_result()
}

pub(super) fn run_with_process_policy(
    args: Args,
    max_ir_bytes: usize,
    strict_completeness: bool,
    write_if_changed: bool,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> Outcome {
    let source = if args.ir.is_some() {
        "external_ir"
    } else {
        "live"
    };
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.run",
        operation_id = Empty,
        source,
        check = args.check,
        output_requested = args.output.is_some() || args.output_dir.is_some(),
        report_requested = args.report.is_some(),
        // The analysis path records these from its arguments; an ordinary run requests none.
        analysis_requested = false,
        semantic_requested = false,
        precision_requested = false,
    );
    let _entered = span.enter();
    tracing::info!(operation_id = "unavailable", "CLI run started");
    let outcome = run_inner(
        args,
        max_ir_bytes,
        strict_completeness,
        write_if_changed,
        options,
        selection,
    );
    span.record("operation_id", outcome.operation_id());
    let (result, operation_code) = match outcome.failure() {
        None => ("success", "ok"),
        Some(failure) => ("failure", failure.primary.code.as_str()),
    };
    tracing::info!(
        operation_id = outcome.operation_id(),
        exit_class = outcome.exit_class().code(),
        outcome = result,
        operation_code,
        "publication operation completed"
    );
    match outcome.failure() {
        None => tracing::info!(
            operation_id = outcome.operation_id(),
            exit_class = outcome.exit_class().code(),
            operation_code = "ok",
            "CLI run completed"
        ),
        Some(failure) => {
            tracing::error!(
                operation_id = outcome.operation_id(),
                exit_class = outcome.exit_class().code(),
                operation_code = failure.primary.code.as_str(),
                "CLI run failed"
            );
            tracing::debug!(error = %failure.message(), "CLI failure detail");
        }
    }
    outcome
}

fn finish_failure_report(
    publication: Session,
    mut report: GenerationReport,
    primary: OperationFailure,
    diagnostic_code: &'static str,
    path: Option<String>,
) -> Outcome {
    report.outputs.clear();
    report.push_error(diagnostic_code, path, primary.message.clone());
    publication.finish_failure(primary, report)
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum InjectedOutputWrite {
    NotPublished,
    DirectorySyncFailed,
    PlatformUnsupported,
}

#[cfg(test)]
fn inject_output_write_once(failure: InjectedOutputWrite) {
    let failure = match failure {
        InjectedOutputWrite::NotPublished => pyo3_bindgen::TestPublicationFailure::NotPublished,
        InjectedOutputWrite::DirectorySyncFailed => {
            pyo3_bindgen::TestPublicationFailure::DirectorySyncFailed
        }
        InjectedOutputWrite::PlatformUnsupported => {
            pyo3_bindgen::TestPublicationFailure::PlatformUnsupported
        }
    };
    pyo3_bindgen::inject_output_publication_failure_once(failure);
}

fn run_inner(
    args: Args,
    max_ir_bytes: usize,
    strict_completeness: bool,
    write_if_changed: bool,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> Outcome {
    let request = match build_request(&args, write_if_changed) {
        Ok(request) => request,
        Err(outcome) => return outcome,
    };
    let mut publication = match request.start() {
        Ok(publication) => publication,
        Err(outcome) => return outcome,
    };
    tracing::debug!("artifact locks acquired");
    let (generated, external_ir_source) =
        match generate_bindings(&args, &mut publication, max_ir_bytes, options, selection) {
            Ok(result) => result,
            Err(failure) => return failure.finish(publication),
        };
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

    let mut report = generated.report;
    if let Some(provenance) = external_ir_source.as_ref() {
        provenance.attach(&mut report);
        tracing::debug!(bytes = provenance.bytes(), sha256 = %provenance.sha256(), "external IR provenance attached");
    }
    report.outputs.clear();
    // The engine's strict policy hides its accepted report on failure. Apply it here so the
    // CLI can preserve every discovery fact in `--report` before rejecting publication.
    if let Some(message) = strict_completeness_failure(&report, strict_completeness) {
        return finish_failure_report(
            publication,
            report,
            OperationFailure::new(OperationCode::StrictCompletenessFailed, message),
            "strict_completeness_failed",
            None,
        );
    }
    publish_generated(
        publication,
        &args,
        generated.artifact,
        report,
        write_if_changed,
    )
}

enum GenerationFailure {
    Operation(OperationFailure),
    Report {
        report: Box<GenerationReport>,
        primary: OperationFailure,
        diagnostic: &'static str,
        path: Option<String>,
    },
}

impl GenerationFailure {
    fn finish(self, publication: Session) -> Outcome {
        match self {
            Self::Operation(failure) => publication.finish(vec![failure]),
            Self::Report {
                report,
                primary,
                diagnostic,
                path,
            } => finish_failure_report(publication, *report, primary, diagnostic, path),
        }
    }
}

fn build_request(args: &Args, write_if_changed: bool) -> Result<Request, Outcome> {
    let requested_output = args.output_target().map_err(|message| {
        Request::new(args.ir.clone(), None, args.report.clone(), args.check).reject(
            OperationFailure::new(OperationCode::InvalidArguments, message),
        )
    })?;
    if has_dash_path(args, requested_output.as_deref()) {
        return Err(Request::new(
            args.ir.clone(),
            requested_output,
            args.report.clone(),
            args.check,
        )
        .reject(OperationFailure::new(
            OperationCode::InvalidArguments,
            "the path '-' is not supported for file inputs or outputs",
        )));
    }
    let request = Request::new(
        args.ir.clone(),
        requested_output.clone(),
        args.report.clone(),
        args.check,
    )
    .with_write_if_changed(write_if_changed);
    if args.check && requested_output.is_none() {
        return Err(invalid_mode_request(
            request,
            "--check requires --output or --output-dir",
        ));
    }
    if write_if_changed && requested_output.is_none() {
        return Err(invalid_mode_request(
            request,
            "--write-if-changed requires --output or --output-dir",
        ));
    }
    Ok(request)
}

fn has_dash_path(args: &Args, requested_output: Option<&Path>) -> bool {
    [
        args.ir.as_deref(),
        args.output.as_deref(),
        args.output_dir.as_deref(),
        args.report.as_deref(),
        requested_output,
    ]
    .into_iter()
    .flatten()
    .any(|path| path == Path::new("-"))
}

fn invalid_mode_request(request: Request, message: &str) -> Outcome {
    let primary = OperationFailure::new(OperationCode::InvalidArguments, message);
    let mut report = GenerationReport::empty();
    report.push_error("invalid_arguments", None, primary.message.clone());
    request.reject_with_report(primary, report)
}

fn generate_bindings(
    args: &Args,
    publication: &mut Session,
    max_ir_bytes: usize,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> Result<(GeneratedArtifact, Option<input::ExternalIrProvenance>), GenerationFailure> {
    let codegen = configured_codegen(args, options, selection)?;
    let (codegen, provenance) = register_source(args, publication, max_ir_bytes, codegen)?;
    let generated = codegen
        .generate_artifact_with_report_detailed()
        .map_err(|failure| generation_failure(publication, failure, provenance.as_ref()))?;
    Ok((generated, provenance))
}

fn configured_codegen(
    args: &Args,
    options: GenerationOptions,
    selection: Option<SelectionOptions>,
) -> Result<Codegen, GenerationFailure> {
    let mut codegen = Codegen::new(args.config()).with_generation_options(options);
    if let Some(selection) = selection {
        codegen = codegen
            .with_selection(selection)
            .map_err(|error| GenerationFailure::Report {
                report: Box::new(GenerationReport::empty()),
                primary: OperationFailure::new(OperationCode::InvalidArguments, error.to_string()),
                diagnostic: "invalid_arguments",
                path: None,
            })?;
    }
    Ok(codegen)
}

fn register_source(
    args: &Args,
    publication: &mut Session,
    max_ir_bytes: usize,
    mut codegen: Codegen,
) -> Result<(Codegen, Option<input::ExternalIrProvenance>), GenerationFailure> {
    if let Some(ir_target) = publication.ir_target() {
        let snapshot =
            input::load_external_schema_snapshot(publication, max_ir_bytes, args.deny_warnings)
                .map_err(|failure| GenerationFailure::Operation(failure.operation))?;
        tracing::debug!(input_bytes = snapshot.raw_bytes.len(), input_byte_limit = snapshot.byte_limit,
            input_sha256 = %snapshot.sha256, "bounded external IR source acquired");
        let (provenance, registration) = snapshot.into_codegen(codegen);
        codegen = registration.map_err(|error| {
            let mut report = GenerationReport::empty();
            provenance.attach(&mut report);
            GenerationFailure::Report {
                report: Box::new(report),
                primary: OperationFailure::new(
                    OperationCode::GenerationFailed,
                    format!(
                        "Failed to build bindings from IR file {}:\n{error}",
                        ir_target.requested_path().display()
                    ),
                ),
                diagnostic: "ir_build_failed",
                path: None,
            }
        })?;
        return Ok((codegen, Some(provenance)));
    }
    register_modules(args, codegen).map(|codegen| (codegen, None))
}

fn register_modules(args: &Args, mut codegen: Codegen) -> Result<Codegen, GenerationFailure> {
    for module_name in &args.module_names {
        codegen = codegen
            .module_name(module_name)
            .map_err(|error| GenerationFailure::Report {
                report: Box::new(GenerationReport::empty()),
                primary: OperationFailure::new(
                    OperationCode::ModuleParseFailed,
                    format!(
                        "Failed to parse the content of '{module_name}' Python module:\n{error}"
                    ),
                ),
                diagnostic: "module_parse_failed",
                path: Some(module_name.clone()),
            })?;
    }
    Ok(codegen)
}

fn generation_failure(
    publication: &mut Session,
    failure: GeneratedArtifactFailure,
    provenance: Option<&input::ExternalIrProvenance>,
) -> GenerationFailure {
    let (error, mut report) = failure.into_parts();
    if let Some(provenance) = provenance {
        provenance.attach(&mut report);
    }
    publication.observe_report(&report);
    GenerationFailure::Report {
        report: Box::new(report),
        primary: OperationFailure::new(
            OperationCode::GenerationFailed,
            format!("Failed to generate bindings for Python modules:\n{error}"),
        ),
        diagnostic: "generation_failed",
        path: None,
    }
}

fn strict_completeness_failure(report: &GenerationReport, strict: bool) -> Option<String> {
    if !strict || !has_incomplete_discovery(report) {
        return None;
    }
    let submodule = discovery_summary(report, "discovery_submodule_summary");
    let dependency = discovery_summary(report, "discovery_dependency_summary");
    Some(format!(
        "strict completeness failed: submodule={submodule};dependency={dependency}"
    ))
}

fn has_incomplete_discovery(report: &GenerationReport) -> bool {
    report.diagnostics.iter().any(|diagnostic| {
        matches!(
            diagnostic.code.as_str(),
            "discovery_submodule_skipped"
                | "discovery_submodule_failed"
                | "discovery_submodule_truncated"
                | "discovery_dependency_skipped"
                | "discovery_dependency_failed"
                | "discovery_dependency_truncated"
        )
    })
}

fn discovery_summary<'a>(report: &'a GenerationReport, code: &str) -> &'a str {
    report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == code)
        .map_or(
            "attempted=0;emitted=0;skipped=0;failed=0;truncated=0",
            |diagnostic| diagnostic.message.as_str(),
        )
}

fn publish_generated(
    publication: Session,
    args: &Args,
    artifact: RustArtifact,
    mut report: GenerationReport,
    write_if_changed: bool,
) -> Outcome {
    let mut failures = Vec::new();
    failures.extend(reports::apply_warning_policy(args, &mut report));
    if args.check {
        return check_generated(publication, &artifact, report, failures);
    }
    deliver_generated(publication, &artifact, report, failures, write_if_changed)
}

fn output_metadata(publication: &Session, artifact: &RustArtifact) -> OutputMetadata {
    let output_path = publication.output_path();
    OutputMetadata::from_path_bytes(
        output_path.as_deref().map_or("stdout", |_| "file"),
        output_path.as_deref(),
        artifact.bytes(),
    )
}

fn revalidate_output(publication: &mut Session, action: &str) -> Result<(), DeliveryFailure> {
    publication.revalidate().map_err(|error| DeliveryFailure {
        failure: OperationFailure::new(
            OperationCode::ArtifactRevalidationFailed,
            format!("Artifact revalidation failed before {action}: {error}"),
        ),
        diagnostic: "artifact_revalidation_failed",
        path: None,
    })
}

struct DeliveryFailure {
    failure: OperationFailure,
    diagnostic: &'static str,
    path: Option<String>,
}

impl DeliveryFailure {
    fn finish(self, publication: Session, report: GenerationReport) -> Outcome {
        finish_failure_report(
            publication,
            report,
            self.failure,
            self.diagnostic,
            self.path,
        )
    }
}

fn check_generated(
    mut publication: Session,
    artifact: &RustArtifact,
    mut report: GenerationReport,
    mut failures: Vec<OperationFailure>,
) -> Outcome {
    if let Err(error) = revalidate_output(&mut publication, "output check") {
        return error.finish(publication, report);
    }
    failures.extend(reports::check_output(
        &mut publication,
        artifact,
        &mut report,
        failures.is_empty(),
    ));
    if failures.is_empty() {
        report.outputs.push(output_metadata(&publication, artifact));
    }
    finish_delivery(publication, report, failures)
}

fn deliver_generated(
    mut publication: Session,
    artifact: &RustArtifact,
    mut report: GenerationReport,
    mut failures: Vec<OperationFailure>,
    write_if_changed: bool,
) -> Outcome {
    if failures.is_empty() {
        if let Err(error) = revalidate_output(&mut publication, "output publication") {
            return error.finish(publication, report);
        }
        if let Err(error) =
            publish_artifact(&mut publication, artifact, &mut report, write_if_changed)
        {
            if error.failure.code == OperationCode::OutputDurabilityFailed {
                failures.push(error.failure);
            } else {
                return error.finish(publication, report);
            }
        }
        if publication.output_path().is_none() || publication.output_published() {
            report.outputs.push(output_metadata(&publication, artifact));
        }
        tracing::info!(
            operation_id = report.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = if publication.output_path().is_some() {
                "output_file"
            } else {
                "stdout"
            },
            bytes = artifact.len(),
            "bindings delivered"
        );
    }
    finish_delivery(publication, report, failures)
}

fn publish_artifact(
    publication: &mut Session,
    artifact: &RustArtifact,
    report: &mut GenerationReport,
    write_if_changed: bool,
) -> Result<(), DeliveryFailure> {
    if let Some(output) = publication.output_path() {
        publish_file(publication, artifact, report, &output, write_if_changed)
    } else {
        publication
            .write_stdout(artifact, &mut io::stdout())
            .map_err(|failure| DeliveryFailure {
                diagnostic: if failure.code == OperationCode::ArtifactRevalidationFailed {
                    "artifact_revalidation_failed"
                } else {
                    "output_publication_uncertain"
                },
                failure,
                path: None,
            })
    }
}

fn publish_file(
    publication: &mut Session,
    artifact: &RustArtifact,
    report: &mut GenerationReport,
    output: &Path,
    write_if_changed: bool,
) -> Result<(), DeliveryFailure> {
    let result = if write_if_changed {
        publication.publish_output_if_changed(artifact).map(|_| ())
    } else {
        publication.publish_output(artifact)
    };
    result.map_err(|failure| file_delivery_failure(failure, output, report))
}

fn file_delivery_failure(
    failure: OperationFailure,
    output: &Path,
    report: &mut GenerationReport,
) -> DeliveryFailure {
    let durability_failed = failure.code == OperationCode::OutputDurabilityFailed;
    let diagnostic = match failure.code {
        OperationCode::ArtifactRevalidationFailed => "artifact_revalidation_failed",
        OperationCode::OutputCheckFailed => "output_check_failed",
        OperationCode::OutputPublicationUncertain => "output_publication_uncertain",
        OperationCode::OutputDurabilityFailed => "output_durability_failed",
        _ => "output_write_failed",
    };
    let mut path = Some(output.display().to_string());
    if durability_failed {
        report.push_error(diagnostic, path.take(), failure.message.clone());
    }
    DeliveryFailure {
        failure,
        diagnostic,
        path,
    }
}

fn finish_delivery(
    mut publication: Session,
    mut report: GenerationReport,
    mut failures: Vec<OperationFailure>,
) -> Outcome {
    let report_failure = if failures.is_empty() {
        publication.publish_report(&report)
    } else {
        publication.publish_report_recovery(&report)
    };
    if failures.is_empty() {
        if let Some(failure) = report_failure
            .filter(|failure| failure.code == OperationCode::ArtifactRevalidationFailed)
        {
            report.push_error(
                "artifact_revalidation_failed",
                None,
                failure.message.clone(),
            );
            failures.push(failure);
            publication.publish_report_recovery(&report);
        }
    }
    publication.finish(failures)
}

#[cfg(test)]
#[path = "generation/tests.rs"]
mod tests;
