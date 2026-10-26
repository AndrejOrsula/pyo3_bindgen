#[cfg(test)]
use crate::CliArgs;
use crate::{Args, OperationCode, OperationFailure, args, input, reports};
#[cfg(test)]
use crate::{DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, ExitClass};
use pyo3_bindgen::publication::{Outcome, Request, Session};
use pyo3_bindgen::{DiagnosticSeverity, GenerationReport, OutputMetadata};
use std::io;
use std::path::Path;

#[cfg(test)]
use crate::artifacts::{
    ArtifactPath, ArtifactPathKind, IrArtifactOpenError, artifact_identity_key,
    artifact_identity_path, artifact_revalidation_identity_matches,
    conservative_casefold_identity_key, validate_windows_artifact_component,
};
#[cfg(all(test, windows))]
use crate::artifacts::{
    validate_windows_artifact_path, windows_file_id_identity,
    windows_legacy_file_identity_is_sound, windows_lexically_normalized_absolute_path,
};
#[cfg(test)]
use crate::input::external_ir_open_failure;
#[cfg(test)]
use crate::locking::{
    LOCK_OWNER_COUNTER, artifact_lock_keys, artifact_lock_path, open_artifact_lock,
};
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
use pyo3_bindgen::{PublicationPlan, PublicationPolicy};
#[cfg(test)]
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::Ordering;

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
        pyo3_bindgen::GenerationOptions::new(),
        None,
    )
    .into_legacy_result()
}

pub(super) fn run_with_process_policy(
    args: Args,
    max_ir_bytes: usize,
    strict_completeness: bool,
    write_if_changed: bool,
    options: pyo3_bindgen::GenerationOptions,
    selection: Option<pyo3_bindgen::selection::SelectionOptions>,
) -> Outcome {
    let source = if args.ir.is_some() {
        "external_ir"
    } else {
        "live"
    };
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.run",
        operation_id = tracing::field::Empty,
        source,
        check = args.check,
        output_requested = args.output.is_some() || args.output_dir.is_some(),
        report_requested = args.report.is_some(),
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
    options: pyo3_bindgen::GenerationOptions,
    selection: Option<pyo3_bindgen::selection::SelectionOptions>,
) -> Outcome {
    let requested_output = match args.output_target() {
        Ok(output) => output,
        Err(message) => {
            return Request::new(args.ir.clone(), None, args.report.clone(), args.check).reject(
                OperationFailure::new(OperationCode::InvalidArguments, message),
            );
        }
    };
    if args
        .ir
        .as_deref()
        .is_some_and(|path| path == Path::new("-"))
        || args
            .output
            .as_deref()
            .is_some_and(|path| path == Path::new("-"))
        || args
            .output_dir
            .as_deref()
            .is_some_and(|path| path == Path::new("-"))
        || args
            .report
            .as_deref()
            .is_some_and(|path| path == Path::new("-"))
        || requested_output
            .as_deref()
            .is_some_and(|path| path == Path::new("-"))
    {
        return Request::new(
            args.ir.clone(),
            requested_output,
            args.report.clone(),
            args.check,
        )
        .reject(OperationFailure::new(
            OperationCode::InvalidArguments,
            "the path '-' is not supported for file inputs or outputs",
        ));
    }
    let request = Request::new(
        args.ir.clone(),
        requested_output.clone(),
        args.report.clone(),
        args.check,
    )
    .with_write_if_changed(write_if_changed);
    if args.check && requested_output.is_none() {
        let primary = OperationFailure::new(
            OperationCode::InvalidArguments,
            "--check requires --output or --output-dir",
        );
        let mut report = GenerationReport::empty();
        report.push_error("invalid_arguments", None, primary.message.clone());
        return request.reject_with_report(primary, report);
    }
    if write_if_changed && requested_output.is_none() {
        let primary = OperationFailure::new(
            OperationCode::InvalidArguments,
            "--write-if-changed requires --output or --output-dir",
        );
        let mut report = GenerationReport::empty();
        report.push_error("invalid_arguments", None, primary.message.clone());
        return request.reject_with_report(primary, report);
    }
    let mut publication = match request.start() {
        Ok(publication) => publication,
        Err(outcome) => return outcome,
    };
    tracing::debug!("artifact locks acquired");
    // The reusable engine policy returns an error before exposing its successful candidate
    // report. The CLI enforces the same strictness after generation so `--report` can retain
    // every per-origin discovery fact while still failing before artifact publication.
    let cfg = args.config();
    let mut external_ir_source = None;

    // Generate the bindings either from a pre-built IR file (`--ir`) or by live
    // introspection of the modules specified by `--module-name`.
    let mut codegen = pyo3_bindgen::Codegen::new(cfg).with_generation_options(options);
    if let Some(selection) = selection {
        codegen = match codegen.with_selection(selection) {
            Ok(codegen) => codegen,
            Err(error) => {
                return finish_failure_report(
                    publication,
                    GenerationReport::empty(),
                    OperationFailure::new(OperationCode::InvalidArguments, error.to_string()),
                    "invalid_arguments",
                    None,
                );
            }
        };
    }
    if let Some(ir_target) = publication.ir_target() {
        let input::ExternalIrSnapshot {
            schema,
            raw_bytes,
            sha256,
            byte_limit,
            warning_summary,
            capture_metadata,
            stub_metadata,
            accepted_envelope,
            ..
        } = match input::load_external_schema_snapshot(
            &mut publication,
            max_ir_bytes,
            args.deny_warnings,
        ) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                return publication.finish(vec![failure.operation]);
            }
        };
        tracing::debug!(
            input_bytes = raw_bytes.len(),
            input_byte_limit = byte_limit,
            input_sha256 = %sha256,
            "bounded external IR source acquired"
        );
        let metadata = input::external_ir_metadata(&schema, &raw_bytes, accepted_envelope);
        external_ir_source = Some((
            raw_bytes,
            sha256,
            byte_limit,
            warning_summary,
            capture_metadata,
            stub_metadata,
        ));
        let source_context = {
            let (raw_bytes, sha256, byte_limit, _, _, _) = external_ir_source
                .as_ref()
                .expect("bounded external IR facts were just retained");
            pyo3_bindgen::ExternalIrSourceContext::bounded(
                sha256.clone(),
                raw_bytes.len(),
                *byte_limit,
                "cli:bounded_file_snapshot",
            )
        };
        codegen = match metadata
            .and_then(|metadata| match metadata {
                Some(metadata) => codegen.with_external_ir_metadata(metadata),
                None => Ok(codegen),
            })
            .and_then(|codegen| {
                source_context.and_then(|source_context| {
                    codegen.modules_from_ir_with_source_context(schema, source_context)
                })
            }) {
            Ok(codegen) => codegen,
            Err(err) => {
                let message = format!(
                    "Failed to build bindings from IR file {}:\n{err}",
                    ir_target.requested_path().display()
                );
                let (
                    raw_bytes,
                    sha256,
                    byte_limit,
                    warning_summary,
                    capture_metadata,
                    stub_metadata,
                ) = external_ir_source
                    .as_ref()
                    .expect("external IR provenance is retained before lowering");
                let mut failure_report = GenerationReport::empty();
                reports::attach_external_ir_provenance(
                    &mut failure_report,
                    raw_bytes.len(),
                    sha256,
                    *byte_limit,
                );
                reports::attach_external_ir_warning_summary(&mut failure_report, warning_summary);
                capture_metadata.attach(&mut failure_report);
                stub_metadata.attach(&mut failure_report);
                return finish_failure_report(
                    publication,
                    failure_report,
                    OperationFailure::new(OperationCode::GenerationFailed, message),
                    "ir_build_failed",
                    None,
                );
            }
        };
    } else {
        for module_name in &args.module_names {
            codegen = match codegen.module_name(module_name) {
                Ok(codegen) => codegen,
                Err(err) => {
                    let message = format!(
                        "Failed to parse the content of '{module_name}' Python module:\n{err}"
                    );
                    return finish_failure_report(
                        publication,
                        GenerationReport::empty(),
                        OperationFailure::new(OperationCode::ModuleParseFailed, message),
                        "module_parse_failed",
                        Some(module_name.clone()),
                    );
                }
            };
        }
    }
    let generated = match codegen.generate_artifact_with_report_detailed() {
        Ok(generated) => generated,
        Err(failure) => {
            let (err, mut failure_report) = failure.into_parts();
            let message = format!("Failed to generate bindings for Python modules:\n{err}");
            if let Some((
                raw_bytes,
                sha256,
                byte_limit,
                warning_summary,
                capture_metadata,
                stub_metadata,
            )) = external_ir_source.as_ref()
            {
                reports::attach_external_ir_provenance(
                    &mut failure_report,
                    raw_bytes.len(),
                    sha256,
                    *byte_limit,
                );
                reports::attach_external_ir_warning_summary(&mut failure_report, warning_summary);
                capture_metadata.attach(&mut failure_report);
                stub_metadata.attach(&mut failure_report);
            }
            publication.observe_report(&failure_report);
            return finish_failure_report(
                publication,
                failure_report,
                OperationFailure::new(OperationCode::GenerationFailed, message),
                "generation_failed",
                None,
            );
        }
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
    if let Some((raw_bytes, sha256, byte_limit, warning_summary, capture_metadata, stub_metadata)) =
        external_ir_source.as_ref()
    {
        reports::attach_external_ir_provenance(&mut report, raw_bytes.len(), sha256, *byte_limit);
        reports::attach_external_ir_warning_summary(&mut report, warning_summary);
        capture_metadata.attach(&mut report);
        stub_metadata.attach(&mut report);
        tracing::debug!(bytes = raw_bytes.len(), sha256 = %sha256, "external IR provenance attached");
    }
    // CLI reports describe delivered artifacts, not internal generation stages.
    // Clear token-stream metadata before canonicalization so every later failure
    // report remains explicit that nothing reached its destination.
    report.outputs.clear();
    if strict_completeness {
        let summary = |code: &str| {
            report
                .diagnostics
                .iter()
                .find(|diagnostic| diagnostic.code == code)
                .map_or(
                    "attempted=0;emitted=0;skipped=0;failed=0;truncated=0",
                    |diagnostic| diagnostic.message.as_str(),
                )
        };
        let incomplete = report.diagnostics.iter().any(|diagnostic| {
            matches!(
                diagnostic.code.as_str(),
                "discovery_submodule_skipped"
                    | "discovery_submodule_failed"
                    | "discovery_submodule_truncated"
                    | "discovery_dependency_skipped"
                    | "discovery_dependency_failed"
                    | "discovery_dependency_truncated"
            )
        });
        if incomplete {
            let message = format!(
                "strict completeness failed: submodule={};dependency={}",
                summary("discovery_submodule_summary"),
                summary("discovery_dependency_summary"),
            );
            return finish_failure_report(
                publication,
                report,
                OperationFailure::new(OperationCode::StrictCompletenessFailed, message),
                "strict_completeness_failed",
                None,
            );
        }
    }
    let artifact = generated.artifact;
    let output_path = publication.output_path();
    let output_target = output_path.as_deref();
    let delivered_output = || {
        OutputMetadata::from_path_bytes(
            output_target.map_or("stdout", |_| "file"),
            output_target,
            artifact.bytes(),
        )
    };

    let mut failed = false;
    reports::apply_warning_policy(&args, &mut report, &mut failed);
    let warning_failed = failed;
    let mut operation_failures = Vec::new();
    if warning_failed {
        let message = report
            .diagnostics
            .iter()
            .filter(|diagnostic| {
                matches!(
                    diagnostic.code.as_str(),
                    "warning_policy" | "warning_budget_exceeded"
                )
            })
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        operation_failures.push(OperationFailure::new(
            OperationCode::WarningPolicyFailed,
            message,
        ));
    }

    if args.check {
        if let Err(error) = publication.revalidate() {
            let message = format!("Artifact revalidation failed before output check: {error}");
            return finish_failure_report(
                publication,
                report,
                OperationFailure::new(OperationCode::ArtifactRevalidationFailed, message),
                "artifact_revalidation_failed",
                None,
            );
        }
        let diagnostics_before_check = report.diagnostics.len();
        reports::check_output(&mut publication, &artifact, &mut report, &mut failed);
        if report.diagnostics.len() > diagnostics_before_check {
            let message = report.diagnostics[diagnostics_before_check..]
                .iter()
                .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            operation_failures.push(OperationFailure::new(
                OperationCode::OutputCheckFailed,
                message,
            ));
        }
        if !failed {
            report.outputs.push(delivered_output());
        }
    }

    if !args.check && !failed {
        if let Err(error) = publication.revalidate() {
            let message =
                format!("Artifact revalidation failed before output publication: {error}");
            return finish_failure_report(
                publication,
                report,
                OperationFailure::new(OperationCode::ArtifactRevalidationFailed, message),
                "artifact_revalidation_failed",
                None,
            );
        }
        // Write the bindings to a file if the `--output` argument is provided
        if let Some(output) = output_target {
            let delivered = if write_if_changed {
                publication.publish_output_if_changed(&artifact).map(|_| ())
            } else {
                publication.publish_output(&artifact)
            };
            if let Err(failure) = delivered {
                match failure.code {
                    OperationCode::OutputDurabilityFailed => {
                        report.push_error(
                            "output_durability_failed",
                            Some(output.display().to_string()),
                            failure.message.clone(),
                        );
                        operation_failures.push(failure);
                        failed = true;
                    }
                    OperationCode::ArtifactRevalidationFailed => {
                        return finish_failure_report(
                            publication,
                            report,
                            failure,
                            "artifact_revalidation_failed",
                            Some(output.display().to_string()),
                        );
                    }
                    OperationCode::OutputCheckFailed => {
                        return finish_failure_report(
                            publication,
                            report,
                            failure,
                            "output_check_failed",
                            Some(output.display().to_string()),
                        );
                    }
                    OperationCode::OutputPublicationUncertain => {
                        return finish_failure_report(
                            publication,
                            report,
                            failure,
                            "output_publication_uncertain",
                            Some(output.display().to_string()),
                        );
                    }
                    _ => {
                        return finish_failure_report(
                            publication,
                            report,
                            failure,
                            "output_write_failed",
                            Some(output.display().to_string()),
                        );
                    }
                }
            }
            if publication.output_published() {
                report.outputs.push(delivered_output());
            }
        } else {
            if let Err(failure) = publication.write_stdout(&artifact, &mut io::stdout()) {
                let diagnostic = if failure.code == OperationCode::ArtifactRevalidationFailed {
                    "artifact_revalidation_failed"
                } else {
                    "output_publication_uncertain"
                };
                return finish_failure_report(publication, report, failure, diagnostic, None);
            }
            report.outputs.push(delivered_output());
        }
        tracing::info!(
            operation_id = report.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = if output_target.is_some() {
                "output_file"
            } else {
                "stdout"
            },
            bytes = artifact.len(),
            "bindings delivered"
        );
    }

    debug_assert_eq!(failed, !operation_failures.is_empty());
    let report_failure = if operation_failures.is_empty() {
        publication.publish_report(&report)
    } else {
        publication.publish_report_recovery(&report)
    };
    if operation_failures.is_empty() {
        if let Some(failure) = report_failure
            .filter(|failure| failure.code == OperationCode::ArtifactRevalidationFailed)
        {
            report.push_error(
                "artifact_revalidation_failed",
                None,
                failure.message.clone(),
            );
            operation_failures.push(failure);
            publication.publish_report_recovery(&report);
        }
    }

    publication.finish(operation_failures)
}

#[cfg(test)]
#[path = "generation/tests.rs"]
mod tests;
