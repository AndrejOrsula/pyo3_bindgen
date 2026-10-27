#[cfg(test)]
use super::SEMANTIC_MANIFEST_BUILDS;
use super::{Codegen, GeneratedArtifact, GeneratedArtifactFailure, GeneratedBindings, SourceMode};
use crate::emission::{EmissionPolicy, TokenStreamMetadata};
use crate::normalized::{AcquisitionFacts, NormalizationInput, SourceKind};
use crate::report::DomainDiagnostic;
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::{PyBindgenError, Result};

impl Codegen {
    /// Generate the Rust FFI bindings for all modules added to the engine.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate(self) -> Result<proc_macro2::TokenStream> {
        // The report is dropped wholesale here (this is also the `import_python!` path),
        // so do not pay for the token-stream hash nobody will read.
        let policy = EmissionPolicy::new(TokenStreamMetadata::Omitted);
        let tokens = self
            .generate_with_report_inner_tracking(policy, None)?
            .generated
            .tokens;
        Ok(crate::emission::strip_safety_comment_markers(tokens))
    }

    /// Generate the Rust FFI bindings and return a structured report describing the generated output.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_with_report(self) -> Result<GeneratedBindings> {
        let policy = EmissionPolicy::new(TokenStreamMetadata::Included);
        let mut generated = self
            .generate_with_report_inner_tracking(policy, None)?
            .generated;
        generated.tokens = crate::emission::strip_safety_comment_markers(generated.tokens);
        Ok(generated)
    }

    /// Generate one canonical artifact and its report without requiring callers to re-render the
    /// selected token candidate. The report's output list is empty until a caller delivers it.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_report(self) -> Result<GeneratedArtifact> {
        self.generate_artifact_with_report_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate selected Rust and its bounded semantic manifest in memory.
    ///
    /// Requires [`Self::with_selection`] before source registration. Does not publish
    /// files. Missing/disabled roots and dependencies fail without a successful artifact.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_selection(self) -> Result<crate::selection::SelectedArtifact> {
        self.generate_artifact_with_selection_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate a semantic result while retaining established operation correlation on failure.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_selection_detailed(
        self,
    ) -> std::result::Result<crate::selection::SelectedArtifact, GeneratedArtifactFailure> {
        if self.selection_request.is_none() {
            return Err(GeneratedArtifactFailure::new(
                PyBindgenError::CodegenError(
                    "semantic generation requires with_selection before source registration".into(),
                ),
                None,
            ));
        }
        let mut operation_id = None;
        let emitted = self
            .generate_with_report_unemitted_policy(
                EmissionPolicy::new(TokenStreamMetadata::Omitted),
                Some(&mut operation_id),
                None,
                None,
                true,
            )
            .map_err(|error| GeneratedArtifactFailure::new(error, operation_id.clone()))?;
        let work = emitted.work();
        let (manifest, bytes) = emitted
            .semantic
            .zip(emitted.semantic_bytes)
            .ok_or_else(|| {
                GeneratedArtifactFailure::new(
                    PyBindgenError::CodegenError(
                        "selected generation did not retain its semantic manifest".into(),
                    ),
                    operation_id.clone(),
                )
            })?;
        let contents = String::from_utf8(bytes).map_err(|error| {
            GeneratedArtifactFailure::new(
                PyBindgenError::CodegenError(format!("invalid semantic manifest UTF-8: {error}")),
                operation_id,
            )
        })?;
        crate::report::emit_warnings(&emitted.generated.report);
        Ok(crate::selection::SelectedArtifact {
            generated: GeneratedArtifact {
                artifact: emitted.artifact,
                report: emitted.generated.report,
                work,
            },
            manifest: crate::selection::SemanticManifest(manifest),
            manifest_artifact: crate::TextArtifact::new(contents),
        })
    }

    /// Generate a semantic manifest and optional analysis from one selected emission.
    ///
    /// Requires selection before registration. Producer assessments remain separate from
    /// graph completeness. All serialization and precision checks precede returning this
    /// immutable bundle; no files are written.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_selection_output(
        self,
        options: crate::selection::SelectionOutputOptions,
    ) -> std::result::Result<
        crate::selection::SelectionOutput,
        crate::selection::SelectionOutputFailure,
    > {
        use crate::analysis::AnalysisOutputFailure;
        use crate::selection::{
            SelectedArtifact, SelectionOutput, SelectionOutputFailure, SemanticManifest,
        };

        if self.selection_request.is_none() {
            return Err(SelectionOutputFailure(AnalysisOutputFailure::generation(
                GeneratedArtifactFailure::new(
                    PyBindgenError::CodegenError(
                        "semantic generation requires with_selection before source registration"
                            .into(),
                    ),
                    None,
                ),
            )));
        }
        let (maximum, precision, producer) = options.into_parts();
        let mut policy =
            EmissionPolicy::new(TokenStreamMetadata::Omitted).with_semantic_producer(producer);
        if let Some(maximum) = maximum {
            policy = policy.with_analysis_output(
                crate::analysis::AnalysisOutputOptions::default().with_max_bytes(maximum),
            );
        }
        if let Some(precision) = precision {
            policy = policy.with_precision(precision);
        }
        let mut operation_id = None;
        let mut precision_failure = None;
        let mut analysis_failure = None;
        let emitted = self
            .generate_with_report_unemitted_policy(
                policy,
                Some(&mut operation_id),
                Some(&mut precision_failure),
                Some(&mut analysis_failure),
                true,
            )
            .map_err(|error| {
                SelectionOutputFailure(
                    analysis_failure
                        .or_else(|| precision_failure.map(AnalysisOutputFailure::precision))
                        .unwrap_or_else(|| {
                            AnalysisOutputFailure::generation(GeneratedArtifactFailure::new(
                                error,
                                operation_id.clone(),
                            ))
                        }),
                )
            })?;
        let work = emitted.work();
        let failure = |message: String| {
            SelectionOutputFailure(AnalysisOutputFailure::generation(
                GeneratedArtifactFailure::new(
                    PyBindgenError::CodegenError(message),
                    operation_id.clone(),
                ),
            ))
        };
        let (manifest, bytes) = emitted
            .semantic
            .zip(emitted.semantic_bytes)
            .ok_or_else(|| {
                failure("selected generation did not retain its semantic manifest".into())
            })?;
        let contents = String::from_utf8(bytes)
            .map_err(|error| failure(format!("invalid semantic manifest UTF-8: {error}")))?;
        if maximum.is_some() != emitted.analysis_output.is_some() {
            return Err(failure(
                "selected generation did not retain requested analysis bytes".into(),
            ));
        }
        crate::report::emit_warnings(&emitted.generated.report);
        Ok(SelectionOutput {
            selected: SelectedArtifact {
                generated: GeneratedArtifact {
                    artifact: emitted.artifact,
                    report: emitted.generated.report,
                    work,
                },
                manifest: SemanticManifest(manifest),
                manifest_artifact: crate::TextArtifact::new(contents),
            },
            analysis: emitted.analysis,
            assessment: emitted.precision,
            analysis_artifact: emitted.analysis_output,
        })
    }

    /// Generate one canonical artifact while preserving report correlation on failure.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_report_detailed(
        self,
    ) -> std::result::Result<GeneratedArtifact, GeneratedArtifactFailure> {
        let mut operation_id = None;
        let emitted = self
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(TokenStreamMetadata::Omitted),
                Some(&mut operation_id),
            )
            .map_err(|error| GeneratedArtifactFailure::new(error, operation_id))?;
        let work = emitted.work();
        Ok(GeneratedArtifact {
            artifact: emitted.artifact,
            report: emitted.generated.report,
            work,
        })
    }

    /// Generate canonical Rust with explanations of its selected type mappings.
    ///
    /// Uses already-acquired observations without additional Python reads. The ordinary
    /// report retains its shape and uses the analysis operation identity. Analysis runs
    /// within the terminal generation budget; no artifact is published by this method.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_analysis(self) -> Result<crate::analysis::AnalyzedArtifact> {
        self.generate_artifact_with_analysis_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate observed analysis while preserving the established correlation on failure.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_analysis_detailed(
        self,
    ) -> std::result::Result<crate::analysis::AnalyzedArtifact, GeneratedArtifactFailure> {
        let mut operation_id = None;
        let emitted = self
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(TokenStreamMetadata::Omitted).with_analysis(),
                Some(&mut operation_id),
            )
            .map_err(|error| GeneratedArtifactFailure::new(error, operation_id.clone()))?;
        let work = emitted.work();
        let analysis = emitted.analysis.ok_or_else(|| {
            GeneratedArtifactFailure::new(
                PyBindgenError::CodegenError(
                    "selected generation did not retain requested analysis".into(),
                ),
                operation_id,
            )
        })?;
        Ok(crate::analysis::AnalyzedArtifact::new(
            GeneratedArtifact {
                artifact: emitted.artifact,
                report: emitted.generated.report,
                work,
            },
            analysis,
        ))
    }

    /// Generate scoped explanations and reject positions exceeding a precision policy.
    ///
    /// Selection uses canonical source symbols and never changes generated Rust or Python
    /// acquisition. Strict completeness precedes precision. A rejection returns the report,
    /// assessment and explanations without a publishable artifact. No files are written.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_precision(
        self,
        precision: crate::analysis::PrecisionPolicy,
    ) -> std::result::Result<crate::analysis::PrecisionArtifact, crate::analysis::PrecisionFailure>
    {
        use crate::analysis::{AnalyzedArtifact, PrecisionArtifact, PrecisionFailure};

        let mut operation_id = None;
        let mut precision_failure = None;
        let emitted = self
            .generate_with_report_unemitted_policy(
                EmissionPolicy::new(TokenStreamMetadata::Omitted).with_precision(precision),
                Some(&mut operation_id),
                Some(&mut precision_failure),
                None,
                false,
            )
            .map_err(|error| {
                precision_failure.unwrap_or_else(|| {
                    PrecisionFailure::generation(GeneratedArtifactFailure::new(
                        error,
                        operation_id.clone(),
                    ))
                })
            })?;
        let work = emitted.work();
        let (analysis, assessment) = emitted.analysis.zip(emitted.precision).ok_or_else(|| {
            PrecisionFailure::generation(GeneratedArtifactFailure::new(
                PyBindgenError::CodegenError(
                    "selected generation did not retain requested precision assessment".into(),
                ),
                operation_id,
            ))
        })?;
        crate::report::emit_warnings(&emitted.generated.report);
        Ok(PrecisionArtifact::new(
            AnalyzedArtifact::new(
                GeneratedArtifact {
                    artifact: emitted.artifact,
                    report: emitted.generated.report,
                    work,
                },
                analysis,
            ),
            assessment,
        ))
    }

    /// Generate analyzed Rust and a bounded JSON sidecar in memory.
    ///
    /// Optional precision rejection precedes serialization. Both use the existing operation
    /// budget and finish before warnings or successful completion. Delivery options do not
    /// alter the corresponding analysis/precision operation identity. No files are written.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn generate_artifact_with_analysis_output(
        self,
        options: crate::analysis::AnalysisOutputOptions,
    ) -> std::result::Result<crate::analysis::AnalysisOutput, crate::analysis::AnalysisOutputFailure>
    {
        use crate::analysis::{AnalysisOutput, AnalysisOutputFailure, AnalyzedArtifact};

        let mut operation_id = None;
        let mut precision_failure = None;
        let mut analysis_failure = None;
        let emitted = self
            .generate_with_report_unemitted_policy(
                EmissionPolicy::new(TokenStreamMetadata::Omitted).with_analysis_output(options),
                Some(&mut operation_id),
                Some(&mut precision_failure),
                Some(&mut analysis_failure),
                false,
            )
            .map_err(|error| {
                analysis_failure
                    .or_else(|| precision_failure.map(AnalysisOutputFailure::precision))
                    .unwrap_or_else(|| {
                        AnalysisOutputFailure::generation(GeneratedArtifactFailure::new(
                            error,
                            operation_id.clone(),
                        ))
                    })
            })?;
        let work = emitted.work();
        let (analysis, sidecar) =
            emitted
                .analysis
                .zip(emitted.analysis_output)
                .ok_or_else(|| {
                    AnalysisOutputFailure::generation(GeneratedArtifactFailure::new(
                        PyBindgenError::CodegenError(
                            "selected generation did not retain requested analysis output".into(),
                        ),
                        operation_id,
                    ))
                })?;
        crate::report::emit_warnings(&emitted.generated.report);
        Ok(AnalysisOutput::new(
            AnalyzedArtifact::new(
                GeneratedArtifact {
                    artifact: emitted.artifact,
                    report: emitted.generated.report,
                    work,
                },
                analysis,
            ),
            emitted.precision,
            sidecar,
        ))
    }

    pub(super) fn generate_with_report_inner_tracking(
        self,
        policy: EmissionPolicy,
        operation_id: Option<&mut Option<String>>,
    ) -> Result<crate::emission::EmittedBindings> {
        let emitted = self.generate_with_report_unemitted(policy, operation_id)?;
        crate::report::emit_warnings(&emitted.generated.report);
        Ok(emitted)
    }

    /// Build and select the final result without exposing diagnostics from speculative
    /// candidates. The public generation entry points emit the selected warnings exactly
    /// once after this returns.
    pub(super) fn generate_with_report_unemitted(
        self,
        policy: EmissionPolicy,
        operation_id_out: Option<&mut Option<String>>,
    ) -> Result<crate::emission::EmittedBindings> {
        self.generate_with_report_unemitted_policy(policy, operation_id_out, None, None, false)
    }

    // Keep typed precision failures out of the established public error enum. Both
    // terminal APIs still share selection, metering and completion-event ordering.
    pub(super) fn generate_with_report_unemitted_policy(
        mut self,
        policy: EmissionPolicy,
        operation_id_out: Option<&mut Option<String>>,
        mut precision_failure_out: Option<&mut Option<crate::analysis::PrecisionFailure>>,
        mut analysis_failure_out: Option<&mut Option<crate::analysis::AnalysisOutputFailure>>,
        semantic_manifest: bool,
    ) -> Result<crate::emission::EmittedBindings> {
        self.validate_generation_option_timing()?;
        let policy = policy.with_generation_options(self.generation_options.clone());
        let mut policy = match policy.resolve_precision_for_options() {
            Ok(policy) => policy,
            Err(error) => {
                let failure = crate::analysis::PrecisionFailure::invalid_policy(error);
                let message = failure.to_string();
                if let Some(destination) = analysis_failure_out.as_deref_mut() {
                    *destination = Some(crate::analysis::AnalysisOutputFailure::precision(failure));
                } else if let Some(destination) = precision_failure_out.as_deref_mut() {
                    *destination = Some(failure);
                }
                return Err(PyBindgenError::CodegenError(message));
            }
        };
        let mut enum_value_entries = std::mem::take(&mut self.enum_value_entries);
        if let Some(selection) = &self.selection_request {
            policy = policy.with_selection(selection.clone());
        }
        if policy.analysis()
            && self.source_mode == SourceMode::Live
            && !self.cfg.deduplicate_inherited_members
            && !self.annotation_facts.captures_ownership()
        {
            return Err(PyBindgenError::CodegenError(
                "live analysis with deduplicate_inherited_members=false requires Codegen::with_analysis before source registration".into(),
            ));
        }
        let budget = BudgetTracker::new(self.budget);
        let source = self.source_mode.as_str();
        let pending_external_modules = self
            .external_ir_state
            .as_ref()
            .map_or(0, crate::external_ir::ExternalIrState::pending_module_count);
        let input_modules = if self.source_mode == SourceMode::ExternalIr {
            pending_external_modules
        } else {
            self.modules.len()
        };
        let span = tracing::info_span!(
            "pyo3_bindgen.generate",
            operation_id = tracing::field::Empty,
            source,
            input_modules,
            pending_external_modules,
            generate_dependencies = self.cfg.generate_dependencies,
            deduplicate_inherited_members = self.cfg.deduplicate_inherited_members,
        );
        let _entered = span.enter();
        tracing::info!(operation_id = "unavailable", "generation started");

        let mut validation_lowering_passes = 0;
        let mut selection_inventory = None;
        let mut selection_enum_sources = Vec::new();
        let mut selection_overload_groups = Vec::new();
        let mut async_metadata_facts = None;
        if self.source_mode == SourceMode::ExternalIr {
            if let Some(state) = self.external_ir_state.take() {
                let pending_modules = state.pending_module_count();
                let registrations = state.registration_count();
                let phase = tracing::debug_span!(
                    "pyo3_bindgen.generate.phase",
                    phase = "external_ir_validation_lowering",
                    pending_modules,
                    registrations,
                );
                let _entered = phase.enter();
                let nested_owner_validation = self
                    .generation_options
                    .nested_classes()
                    .then(|| {
                        crate::nested_metadata::derive_owner_map(state.schema()).map_err(|error| {
                            PyBindgenError::CodegenError(format!(
                                "external IR nested class ownership is invalid: {error}"
                            ))
                        })
                    })
                    .transpose()?;
                budget.check_structure(
                    ResourcePhase::Validation,
                    state.resources_with_nested(nested_owner_validation.as_ref()),
                )?;
                budget.checkpoint_wall(ResourcePhase::Validation)?;
                budget.checkpoint_peak_rss_delta(ResourcePhase::Validation)?;
                let derived_nested_owner_nodes = nested_owner_validation
                    .as_ref()
                    .map_or(0, |validation| validation.model_nodes);
                if let Some(metadata) = self.external_ir_metadata.take() {
                    let enabled = self.generation_options.overloads();
                    let matches_schema = metadata.matches_schema(state.schema());
                    let status = if matches_schema {
                        metadata.status(crate::MetadataFamily::Overloads)
                    } else {
                        crate::MetadataStatus::SchemaMismatch
                    };
                    let async_enabled = self.generation_options.async_adapters();
                    let async_status = if matches_schema {
                        metadata.status(crate::MetadataFamily::Async)
                    } else {
                        crate::MetadataStatus::SchemaMismatch
                    };
                    let enum_values_status = if matches_schema {
                        metadata.status(crate::MetadataFamily::EnumValues)
                    } else {
                        crate::MetadataStatus::SchemaMismatch
                    };
                    let enum_values_enabled = self.generation_options.flag_enum_values()
                        || self.generation_options.open_enum_values();
                    if enum_values_enabled
                        && !matches!(
                            enum_values_status,
                            crate::MetadataStatus::Absent | crate::MetadataStatus::Recognized
                        )
                    {
                        return Err(PyBindgenError::CodegenError(format!(
                            "requested enum-value metadata is {enum_values_status:?} for the terminal SchemaIr"
                        )));
                    }
                    if !enum_values_enabled
                        && !matches!(
                            enum_values_status,
                            crate::MetadataStatus::Absent | crate::MetadataStatus::Recognized
                        )
                    {
                        self.dependency_diagnostics.push(DomainDiagnostic::warning(
                            "enum_values_unconsumed",
                            "pyo3_bindgen.enum_values",
                            format!(
                                "enum-value metadata is {enum_values_status:?} and was not consumed because enum-value generation is disabled"
                            ),
                        ));
                    }
                    if matches_schema {
                        if let Some(facts) = metadata.enum_facts() {
                            for entry in &facts.entries {
                                let enabled = match &entry.family {
                                    crate::enum_metadata::EnumFamily::FlagBits { .. } => {
                                        self.generation_options.flag_enum_values()
                                    }
                                    crate::enum_metadata::EnumFamily::OpenInteger
                                    | crate::enum_metadata::EnumFamily::OpenString => {
                                        self.generation_options.open_enum_values()
                                    }
                                };
                                if enabled {
                                    enum_value_entries.insert(entry.path.clone(), entry.clone());
                                }
                            }
                        }
                    }
                    if enabled
                        && matches!(
                            status,
                            crate::MetadataStatus::Invalid | crate::MetadataStatus::SchemaMismatch
                        )
                    {
                        return Err(PyBindgenError::CodegenError(format!(
                            "requested overload metadata is {status:?} for the terminal SchemaIr"
                        )));
                    }
                    if async_enabled
                        && matches!(
                            async_status,
                            crate::MetadataStatus::Invalid | crate::MetadataStatus::SchemaMismatch
                        )
                    {
                        return Err(PyBindgenError::CodegenError(format!(
                            "requested async metadata is {async_status:?} for the terminal SchemaIr"
                        )));
                    }
                    if !async_enabled
                        && matches!(
                            async_status,
                            crate::MetadataStatus::Invalid | crate::MetadataStatus::SchemaMismatch
                        )
                    {
                        self.dependency_diagnostics.push(DomainDiagnostic::warning(
                            "async_metadata_unconsumed",
                            "pyo3_bindgen.async",
                            format!(
                                "async metadata is {async_status:?} and was not consumed because async adapters are disabled"
                            ),
                        ));
                    }
                    if async_enabled && async_status == crate::MetadataStatus::Recognized {
                        async_metadata_facts = metadata.async_facts().cloned();
                    }
                    let nested_enabled = self.generation_options.nested_classes();
                    let nested_status = if matches_schema {
                        metadata.status(crate::MetadataFamily::NestedClasses)
                    } else {
                        crate::MetadataStatus::SchemaMismatch
                    };
                    if nested_enabled
                        && !matches!(
                            nested_status,
                            crate::MetadataStatus::Absent | crate::MetadataStatus::Recognized
                        )
                    {
                        return Err(PyBindgenError::CodegenError(format!(
                            "requested nested-class metadata is {nested_status:?} for the terminal SchemaIr"
                        )));
                    }
                    if !nested_enabled && nested_status != crate::MetadataStatus::Absent {
                        self.dependency_diagnostics.push(DomainDiagnostic::warning(
                            "nested_metadata_unconsumed",
                            crate::nested_metadata::EXTENSION_NAME,
                            format!(
                                "nested-class metadata was not consumed because nested classes are disabled (status {nested_status:?})"
                            ),
                        ));
                    }
                    let merged_overloads =
                        if status == crate::MetadataStatus::Recognized {
                            if let Some(facts) = metadata.overload_facts() {
                                Some(match (&facts.universal, &facts.stub) {
                                (Some(universal), Some(stub)) => universal.union(stub),
                                (Some(universal), None) => Ok(universal.clone()),
                                (None, Some(stub)) => Ok(stub.clone()),
                                (None, None) => {
                                    return Err(PyBindgenError::CodegenError(
                                        "recognized overload metadata has no family facts".into(),
                                    ));
                                }
                            }
                            .map_err(|error| {
                                PyBindgenError::CodegenError(format!(
                                    "recognized overload metadata could not be merged: {error}"
                                ))
                            })?)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                    let source_metadata_nodes = metadata.model_nodes().ok_or_else(|| {
                        PyBindgenError::CodegenError(
                            "external metadata model node count overflow".into(),
                        )
                    })?;
                    let merged_overload_nodes = match &merged_overloads {
                        Some(overloads) => overloads.model_nodes().ok_or_else(|| {
                            PyBindgenError::CodegenError(
                                "merged overload metadata model node count overflow".into(),
                            )
                        })?,
                        None => 0,
                    };
                    let derived_nested_nodes =
                        if nested_enabled && nested_status != crate::MetadataStatus::Recognized {
                            derived_nested_owner_nodes
                        } else {
                            0
                        };
                    let metadata_nodes = source_metadata_nodes
                        .checked_add(merged_overload_nodes)
                        .and_then(|nodes| nodes.checked_add(derived_nested_nodes))
                        .ok_or_else(|| {
                            PyBindgenError::CodegenError(
                                "external metadata model node count overflow".into(),
                            )
                        })?;
                    let metadata_total = state
                        .resources()
                        .model_nodes
                        .checked_add(metadata_nodes)
                        .ok_or_else(|| {
                            PyBindgenError::CodegenError(
                                "external metadata model node count overflow".into(),
                            )
                        })?;
                    budget.check_whole_resource(
                        crate::ResourceKind::ModelNodes,
                        ResourcePhase::Validation,
                        metadata_total as u128,
                    )?;
                    let overload_depth = metadata.overload_recursion_depth().ok_or_else(|| {
                        PyBindgenError::CodegenError(
                            "external overload recursion depth overflow".into(),
                        )
                    })?;
                    budget.check_whole_resource(
                        crate::ResourceKind::RecursionDepth,
                        ResourcePhase::Validation,
                        state.resources().recursion_depth.max(overload_depth) as u128,
                    )?;
                    if status == crate::MetadataStatus::Recognized {
                        if let Some(overloads) = &merged_overloads {
                            match overloads.validate_against(state.schema()) {
                                Ok(resolved) if enabled => {
                                    selection_overload_groups.extend(resolved.iter().cloned());
                                    let unresolved = resolved
                                        .iter()
                                        .filter(|group| group.kind.is_none())
                                        .count();
                                    let groups = crate::overload::lower_for_emission(
                                        &self.cfg,
                                        state.schema(),
                                        &resolved,
                                        &mut self.annotation_facts,
                                    )?;
                                    if unresolved > 0 {
                                        self.dependency_diagnostics.push(
                                            DomainDiagnostic::warning(
                                                "overload_unconsumed",
                                                "pyo3_bindgen.overloads",
                                                format!(
                                                    "{unresolved} legacy class-owned overload group(s) lack a callable kind and remain unconsumed"
                                                ),
                                            ),
                                        );
                                    }
                                    policy = policy.clone().with_overload_groups(groups);
                                }
                                Ok(resolved) => {
                                    selection_overload_groups.extend(resolved.iter().cloned());
                                    let count = resolved.len();
                                    if count > 0 {
                                        self.dependency_diagnostics.push(
                                            DomainDiagnostic::warning(
                                                "overload_unconsumed",
                                                "pyo3_bindgen.overloads",
                                                format!(
                                                    "{count} recognized overload group(s) were not emitted because overload generation is disabled"
                                                ),
                                            ),
                                        );
                                    }
                                }
                                Err(error) if enabled => {
                                    return Err(PyBindgenError::CodegenError(format!(
                                        "requested overload metadata is invalid for the terminal SchemaIr: {error}"
                                    )));
                                }
                                Err(error) => {
                                    self.dependency_diagnostics.push(
                                        DomainDiagnostic::warning(
                                            "overload_unconsumed",
                                            "pyo3_bindgen.overloads",
                                            format!(
                                                "recognized overload metadata was not emitted because it does not match the terminal SchemaIr: {error}"
                                            ),
                                        ),
                                    );
                                }
                            }
                        }
                    } else if status != crate::MetadataStatus::Absent {
                        self.dependency_diagnostics.push(DomainDiagnostic::warning(
                            "overload_unconsumed",
                            "pyo3_bindgen.overloads",
                            format!(
                                "overload metadata was not emitted because its status is {status:?}"
                            ),
                        ));
                    }
                } else if derived_nested_owner_nodes > 0 {
                    let model_nodes = state
                        .resources()
                        .model_nodes
                        .checked_add(derived_nested_owner_nodes)
                        .ok_or_else(|| {
                            PyBindgenError::CodegenError(
                                "external nested-class model node count overflow".into(),
                            )
                        })?;
                    budget.check_whole_resource(
                        crate::ResourceKind::ModelNodes,
                        ResourcePhase::Validation,
                        model_nodes as u128,
                    )?;
                }
                #[cfg(feature = "stubs")]
                if let Some(stub_groups) = self.stub_overloads.take() {
                    if !stub_groups.is_empty() {
                        let resolved = crate::overload::OverloadMetadata::resolve_stub_groups(
                            state.schema(),
                            &stub_groups,
                        )
                        .map_err(|error| {
                            PyBindgenError::CodegenError(format!(
                                "static stub overload metadata is invalid for its SchemaIr: {error}"
                            ))
                        })?;
                        selection_overload_groups.extend(resolved.iter().cloned());
                        let (overload_nodes, overload_depth) =
                            crate::overload::resolved_resource_shape(&resolved).ok_or_else(
                                || {
                                    PyBindgenError::CodegenError(
                                        "static stub overload resource shape overflow".into(),
                                    )
                                },
                            )?;
                        let total_nodes = state
                            .resources()
                            .model_nodes
                            .checked_add(overload_nodes)
                            .ok_or_else(|| {
                                PyBindgenError::CodegenError(
                                    "static stub overload model node count overflow".into(),
                                )
                            })?;
                        budget.check_whole_resource(
                            crate::ResourceKind::ModelNodes,
                            ResourcePhase::Validation,
                            total_nodes as u128,
                        )?;
                        budget.check_whole_resource(
                            crate::ResourceKind::RecursionDepth,
                            ResourcePhase::Validation,
                            state.resources().recursion_depth.max(overload_depth) as u128,
                        )?;
                        let unresolved =
                            resolved.iter().filter(|group| group.kind.is_none()).count();
                        if self.generation_options.overloads() {
                            let groups = crate::overload::lower_for_emission(
                                &self.cfg,
                                state.schema(),
                                &resolved,
                                &mut self.annotation_facts,
                            )?;
                            policy = policy.clone().with_overload_groups(groups);
                            if unresolved > 0 {
                                self.dependency_diagnostics.push(DomainDiagnostic::warning(
                                    "overload_unconsumed",
                                    "pyo3_bindgen.overloads",
                                    format!(
                                        "{unresolved} legacy class-owned overload group(s) lack a callable kind and remain unconsumed"
                                    ),
                                ));
                            }
                        } else {
                            self.dependency_diagnostics.push(DomainDiagnostic::warning(
                                "overload_unconsumed",
                                "pyo3_bindgen.overloads",
                                format!(
                                    "{} recognized static stub overload group(s) were not emitted because overload generation is disabled",
                                    resolved.len()
                                ),
                            ));
                        }
                    }
                }
                let finish = if self.selection_request.is_some() {
                    let (finish, (inventory, enum_sources)) = state.finish_observed_fallible_with_metadata_and_budget(
                        &self.cfg,
                        true,
                        &self.generation_options,
                        async_metadata_facts.as_ref(),
                        &enum_value_entries,
                        &budget,
                        |validated| {
                            let mut meter = crate::selection::meter::SelectionMeter::new(
                                &budget, ResourcePhase::Validation,
                            );
                            let mut inventory = crate::selection::source::SourceInventory::from_validated_metered(
                                validated, &mut meter,
                            ).map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
                            inventory.add_overload_groups(
                                &selection_overload_groups,
                                self.generation_options.overloads(),
                                &mut meter,
                            ).map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
                            inventory.add_async_metadata(
                                async_metadata_facts.as_ref(),
                                validated.schema(),
                                self.generation_options.async_adapters(),
                                self.generation_options.enum_alias_identity(),
                                &mut meter,
                            ).map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
                            let enum_sources = crate::selection::enum_source_facts::EnumSourceFacts::from_validated(validated, &budget)?;
                            Ok((inventory, enum_sources))
                        },
                    )?;
                    selection_inventory = Some(inventory);
                    selection_enum_sources = enum_sources;
                    finish
                } else {
                    state
                        .finish_observed_fallible_with_metadata_and_budget(
                            &self.cfg,
                            false,
                            &self.generation_options,
                            async_metadata_facts.as_ref(),
                            &enum_value_entries,
                            &budget,
                            |_| Ok(()),
                        )?
                        .0
                };
                self.nested_owners = finish.nested_owners.clone();
                validation_lowering_passes += finish.validation_lowering_passes;
                tracing::debug!(
                    pending_modules,
                    modules = finish.modules.len(),
                    registrations = finish.registration_count,
                    validation_lowering_passes = finish.validation_lowering_passes,
                    "external IR graph validated and lowered"
                );
                let mut finished_modules = finish.modules;
                crate::nested_metadata::assign_companion_paths(
                    &mut finished_modules,
                    &self.nested_owners,
                )
                .map_err(|error| {
                    PyBindgenError::CodegenError(format!(
                        "external IR nested class Rust namespace could not be allocated: {error}"
                    ))
                })?;
                self.modules = finished_modules;
                let mut finished_annotations = finish.annotations;
                finished_annotations.merge_overload_family_facts(&self.annotation_facts);
                self.annotation_facts = finished_annotations;
                budget.checkpoint_wall(ResourcePhase::Lowering)?;
                budget.checkpoint_peak_rss_delta(ResourcePhase::Lowering)?;
            }
        }

        if self.modules.is_empty() {
            let error = PyBindgenError::CodegenError(
                "There are no modules for which to generate bindings".to_owned(),
            );
            tracing::error!(
                operation_id = "unavailable",
                failure_kind = "empty_input",
                "generation failed"
            );
            tracing::debug!(error = %error, "generation failure detail");
            return Err(error);
        }

        // Tag directly registered source modules before dotted paths are wrapped under synthetic
        // parents during normalization.
        for module in &mut self.modules {
            if let Some(source_code) = self.embedded_source_code.get(&module.name.to_py()) {
                module.source_code = Some(source_code.clone());
            }
        }

        let source_kind = match self.source_mode {
            SourceMode::Live => SourceKind::Live,
            SourceMode::ExternalIr => SourceKind::ExternalIr,
            SourceMode::Unset => {
                return Err(PyBindgenError::CodegenError(
                    "cannot normalize a Codegen without a selected source mode".to_owned(),
                ));
            }
        };
        let config = self.cfg.clone();
        let acquisition = match source_kind {
            SourceKind::Live => AcquisitionFacts::live(self.source_provenance.clone()),
            SourceKind::ExternalIr => AcquisitionFacts::external_ir(
                self.source_provenance.clone(),
                self.external_ir_source_context.as_ref().map(|context| {
                    (
                        context.sha256(),
                        context.content_bytes(),
                        context.byte_limit(),
                    )
                }),
            ),
        };
        let acquisition = acquisition.with_selection_inventory(selection_inventory);
        let mut modules = std::mem::take(&mut self.modules);
        let (live_parents, live_import_prefixes, python_metadata) = match source_kind {
            SourceKind::ExternalIr => (Vec::new(), None, None),
            SourceKind::Live => {
                let live_policy = crate::live_operation::LivePolicy::from_config(&config);
                let (context, metadata) =
                    crate::live_operation::with_generation_session(live_policy, |session| {
                        if config.generate_dependencies {
                            let dependency_span = tracing::debug_span!(
                                "pyo3_bindgen.generate.phase",
                                phase = "dependency_discovery",
                            );
                            let _phase = dependency_span.enter();
                            let mut observations = Vec::new();
                            let mut remaining_members = crate::enum_metadata::MAX_MEMBERS
                                .saturating_sub(self.enum_value_members_acquired);
                            let acquired = session.discover_dependencies_with_enum_values(
                                &config,
                                &modules,
                                &mut self.annotation_facts,
                                &self.generation_options,
                                &mut observations,
                                &mut remaining_members,
                            )?;
                            self.enum_value_members_acquired =
                                crate::enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
                            self.retain_live_enum_observations(observations)?;
                            modules.extend(acquired.modules);
                            self.dependency_diagnostics.extend(acquired.diagnostics);
                        }
                        session.generation_context(&config, &modules)
                    })?;
                let (parents, prefixes) = context.into_parts();
                (parents, Some(prefixes), metadata)
            }
        };
        if source_kind == SourceKind::Live {
            Self::sanitize_ambiguous_live_hierarchies(&mut modules, &mut self.annotation_facts);
        }
        enum_value_entries.extend(std::mem::take(&mut self.enum_value_entries));
        policy = policy.with_enum_values(
            enum_value_entries.clone(),
            self.enum_value_observations.clone(),
        );
        if source_kind == SourceKind::Live && self.nested_classes_active() {
            self.nested_owners =
                crate::nested_metadata::derive_live_owner_map(&modules).map_err(|error| {
                    PyBindgenError::CodegenError(format!(
                        "live nested class ownership is invalid: {error}"
                    ))
                })?;
            crate::nested_metadata::assign_companion_paths(&mut modules, &self.nested_owners)
                .map_err(|error| {
                    PyBindgenError::CodegenError(format!(
                        "live nested class Rust namespace could not be allocated: {error}"
                    ))
                })?;
        }
        budget.checkpoint_wall(ResourcePhase::Registration)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Registration)?;
        if source_kind == SourceKind::Live && !self.generation_options.overloads() {
            self.annotation_facts.discard_overload_family_facts();
        }
        let normalized = {
            let phase =
                tracing::debug_span!("pyo3_bindgen.generate.phase", phase = "normalization",);
            let _entered = phase.enter();
            let input = NormalizationInput {
                acquisition: acquisition
                    .with_annotations(std::mem::take(&mut self.annotation_facts)),
                config: config.clone(),
                modules,
                dependency_diagnostics: std::mem::take(&mut self.dependency_diagnostics),
                live_parents,
            };
            crate::normalized::normalize(input, &budget)?
        };
        if source_kind == SourceKind::Live && policy.generation_options().overloads() {
            let groups = normalized
                .graph()
                .annotations()
                .overload_emission_groups()
                .to_vec();
            if !groups.is_empty() {
                policy =
                    policy.with_overload_groups(crate::overload::OverloadEmissionMap { groups });
            }
        }
        let selected_operation_id = self
            .selection_request
            .as_ref()
            .map(|request| {
                crate::operation::OperationId::for_graph_with_selection(
                    normalized.graph(),
                    &config,
                    policy.precision().map(AsRef::as_ref),
                    policy.generation_options(),
                    request,
                    &budget,
                    policy.enum_values(),
                )
            })
            .transpose()?;
        let operation_id = if let Some(selected) = selected_operation_id {
            selected
        } else if policy.analysis()
            || policy.generation_options().call_builders()
            || !policy.generation_options().type_families().is_empty()
        {
            crate::operation::OperationId::for_graph_with_analysis(
                normalized.graph(),
                &config,
                policy.precision().map(AsRef::as_ref),
                policy.generation_options(),
                &budget,
                policy.enum_values(),
            )?
        } else {
            crate::operation::OperationId::for_graph(normalized.graph(), &config)?
        };
        if let Some(operation_id_out) = operation_id_out {
            *operation_id_out = Some(operation_id.as_str().to_owned());
        }
        span.record("operation_id", operation_id.as_str());
        let mut resources = normalized.graph().resources();
        let enum_value_nodes = enum_value_entries
            .values()
            .try_fold(0usize, |total, entry| {
                total.checked_add(entry.members.len())
            })
            .ok_or_else(|| {
                PyBindgenError::CodegenError("enum value member count overflow".into())
            })?;
        resources.model_nodes = resources
            .model_nodes
            .checked_add(enum_value_nodes)
            .ok_or_else(|| {
                PyBindgenError::CodegenError("enum value model node count overflow".into())
            })?;
        budget.check_structure(ResourcePhase::Normalization, resources)?;
        budget.checkpoint_wall(ResourcePhase::Normalization)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
        let graph_complete = normalized.graph().completeness().is_complete();
        let policy = policy
            .with_python_metadata(python_metadata)
            .with_operation_id(operation_id.as_str());
        let result = crate::emission::emit(&normalized, live_import_prefixes, &policy, &budget)
            .and_then(|mut emitted| {
                budget.checkpoint_wall(ResourcePhase::Emission)?;
                budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
                emitted.validation_lowering_passes = validation_lowering_passes;
                emitted.normalization_passes = 1;
                Ok(emitted)
            });

        let mut precision_failure = None;
        let mut analysis_failure = None;
        let result = if config.strict_completeness && !source_kind.is_external_ir() {
            match result {
                Ok(emitted) => {
                    let submodule_counts = crate::emission::discovery_counts(
                        &emitted.generated.report.diagnostics,
                        crate::report::DiscoverySubject::Submodule,
                    );
                    let dependency_counts = crate::emission::discovery_counts(
                        &emitted.generated.report.diagnostics,
                        crate::report::DiscoverySubject::Dependency,
                    );
                    if !graph_complete || submodule_counts[2] > 0 || dependency_counts[2] > 0 {
                        tracing::error!(
                            operation_id = operation_id.as_str(),
                            failure_kind = "strict_completeness",
                            complete = graph_complete,
                            submodule_attempted = submodule_counts[0],
                            submodule_emitted = submodule_counts[1],
                            submodule_skipped = submodule_counts[2],
                            submodule_failed = submodule_counts[3],
                            submodule_truncated = submodule_counts[4],
                            dependency_attempted = dependency_counts[0],
                            dependency_emitted = dependency_counts[1],
                            dependency_skipped = dependency_counts[2],
                            dependency_failed = dependency_counts[3],
                            dependency_truncated = dependency_counts[4],
                            "strict completeness failed"
                        );
                        let message = format!(
                            "strict completeness failed: submodule={};dependency={}",
                            crate::emission::discovery_summary_message(submodule_counts),
                            crate::emission::discovery_summary_message(dependency_counts),
                        );
                        if precision_failure_out.is_some() || analysis_failure_out.is_some() {
                            // Opt-in command callers enforce discovery before precision while
                            // retaining the selected per-origin facts for a recovery report.
                            let mut report = emitted.generated.report;
                            report.outputs.clear();
                            report.push_error("strict_completeness_failed", None, message.clone());
                            let failure = GeneratedArtifactFailure {
                                error: PyBindgenError::CodegenError(message.clone()),
                                report: Box::new(report),
                            };
                            if analysis_failure_out.is_some() {
                                analysis_failure = Some(
                                    crate::analysis::AnalysisOutputFailure::generation(failure),
                                );
                            } else {
                                precision_failure =
                                    Some(crate::analysis::PrecisionFailure::generation(failure));
                            }
                        }
                        Err(PyBindgenError::CodegenError(message))
                    } else {
                        Ok(emitted)
                    }
                }
                Err(error) => Err(error),
            }
        } else {
            result
        };

        let result = result.and_then(|mut emitted| {
            if policy.analysis() {
                let projected = crate::analysis::GenerationAnalysis::from_selected(
                    &emitted.decisions,
                    operation_id.as_str(),
                    emitted.selected_model,
                    source_kind.is_external_ir(),
                    policy.precision().map(AsRef::as_ref),
                    &budget,
                )?;
                if let Some(precision) = policy.precision() {
                    use crate::analysis::{
                        PrecisionAssessment, PrecisionFailure, PrecisionFailureKind,
                    };

                    let assessment = PrecisionAssessment::evaluate(
                        &projected.analysis,
                        precision.clone(),
                        &budget,
                    )?;
                    let rejection = if !projected.unmatched_symbols.is_empty() {
                        Some(PrecisionFailureKind::EmptySelection)
                    } else if assessment.matching_positions() > precision.maximum() {
                        Some(PrecisionFailureKind::LimitExceeded)
                    } else {
                        None
                    };
                    tracing::info!(
                        operation_id = operation_id.as_str(),
                        positions = assessment.positions(),
                        fallback_positions = assessment.fallback_positions(),
                        explicit_any_positions = assessment.explicit_any_positions(),
                        matching_positions = assessment.matching_positions(),
                        maximum = precision.maximum(),
                        outcome = rejection.map_or("passed", PrecisionFailureKind::code),
                        "precision policy evaluated"
                    );
                    if let Some(kind) = rejection {
                        let failure = PrecisionFailure::policy(
                            kind,
                            emitted.generated.report,
                            projected.analysis,
                            assessment,
                            projected.unmatched_symbols,
                        );
                        let error = PyBindgenError::CodegenError(failure.to_string());
                        budget.checkpoint_wall(ResourcePhase::Emission)?;
                        budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
                        precision_failure = Some(failure);
                        return Err(error);
                    }
                    emitted.precision = Some(assessment);
                }
                if let Some(maximum) = policy.analysis_max_bytes() {
                    use crate::analysis::{AnalysisOutputFailure, SerializationFailure};
                    match crate::analysis::serialize_analysis(
                        &projected.analysis,
                        emitted.precision.as_ref(),
                        &emitted.artifact,
                        crate::analysis::AnalysisSource {
                            config: &config,
                            kind: source,
                            capture_ownership: emitted.decisions.annotations.captures_ownership(),
                            call_builders: policy.generation_options().call_builders(),
                            type_families: policy.generation_options().type_families(),
                        },
                        maximum,
                        &budget,
                    ) {
                        Ok(sidecar) => emitted.analysis_output = Some(sidecar),
                        Err(SerializationFailure::Generation(error)) => return Err(error),
                        Err(SerializationFailure::ByteLimit(error)) => {
                            let work = emitted.work();
                            let generated = GeneratedArtifact {
                                artifact: emitted.artifact,
                                report: emitted.generated.report,
                                work,
                            };
                            let failure = AnalysisOutputFailure::byte_limit(generated, error);
                            let error = PyBindgenError::CodegenError(failure.to_string());
                            budget.checkpoint_wall(ResourcePhase::Emission)?;
                            budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
                            analysis_failure = Some(failure);
                            return Err(error);
                        }
                    }
                }
                emitted.analysis = Some(projected.analysis);
            }
            if semantic_manifest {
                #[cfg(test)]
                SEMANTIC_MANIFEST_BUILDS.with(|builds| builds.set(builds.get() + 1));
                let request = self.selection_request.as_ref().ok_or_else(|| {
                    PyBindgenError::CodegenError(
                        "semantic generation requires with_selection before source registration"
                            .into(),
                    )
                })?;
                let selection = emitted.selection.as_ref().ok_or_else(|| {
                    PyBindgenError::CodegenError("selected emission lost its source facts".into())
                })?;
                let precision = crate::selection::precision::SelectionPrecision::from_selected(
                    &emitted.decisions,
                    selection,
                    &budget,
                )?;
                let semantic = crate::selection::manifest::SemanticManifest::from_selected(
                    &emitted,
                    request,
                    &config,
                    normalized.graph(),
                    &selection_enum_sources,
                    &policy,
                    &budget,
                )?
                .with_precision(precision);
                emitted.semantic_bytes = Some(semantic.canonical_bytes(&budget)?);
                emitted.semantic = Some(semantic);
            }
            Ok(emitted)
        });

        match &result {
            Ok(emitted) => {
                let submodules = crate::emission::discovery_counts(
                    &emitted.generated.report.diagnostics,
                    crate::report::DiscoverySubject::Submodule,
                );
                let dependencies = crate::emission::discovery_counts(
                    &emitted.generated.report.diagnostics,
                    crate::report::DiscoverySubject::Dependency,
                );
                tracing::info!(
                    operation_id = operation_id.as_str(),
                    selected_candidate = emitted.selected_model,
                    canonical_renders = emitted.canonical_renders,
                    candidate_clones = emitted.module_tree_clones,
                    validation_lowering_passes = emitted.validation_lowering_passes,
                    normalization_passes = emitted.normalization_passes,
                    modules = emitted.generated.report.modules.len(),
                    diagnostics = emitted.generated.report.diagnostics.len(),
                    warnings = emitted.generated.report.warning_count(),
                    errors = emitted.generated.report.error_count(),
                    complete = graph_complete,
                    strict_requested = config.strict_completeness,
                    submodule_attempted = submodules[0],
                    submodule_emitted = submodules[1],
                    submodule_skipped = submodules[2],
                    submodule_failed = submodules[3],
                    submodule_truncated = submodules[4],
                    dependency_attempted = dependencies[0],
                    dependency_emitted = dependencies[1],
                    dependency_skipped = dependencies[2],
                    dependency_failed = dependencies[3],
                    dependency_truncated = dependencies[4],
                    "generation completed"
                );
            }
            Err(error) => {
                let failure_kind = precision_failure.as_ref().map_or_else(
                    || {
                        analysis_failure.as_ref().map_or_else(
                            || match error {
                                PyBindgenError::ResourceLimitExceeded(_) => {
                                    "resource_limit_exceeded"
                                }
                                PyBindgenError::ResourceMeasurementUnavailable(_) => {
                                    "resource_measurement_unavailable"
                                }
                                _ => "generation_failed",
                            },
                            crate::analysis::AnalysisOutputFailure::code,
                        )
                    },
                    crate::analysis::PrecisionFailure::code,
                );
                tracing::error!(
                    operation_id = operation_id.as_str(),
                    failure_kind,
                    "generation failed"
                );
                tracing::debug!(error = %error, "generation failure detail");
            }
        }
        if let Some(destination) = precision_failure_out {
            *destination = precision_failure;
        }
        if let Some(destination) = analysis_failure_out {
            *destination = analysis_failure;
        }
        result
    }
}
