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
        let (mut policy, mut enum_value_entries) = self.resolve_generation_policy(
            policy,
            precision_failure_out.as_deref_mut(),
            analysis_failure_out.as_deref_mut(),
        )?;
        let budget = BudgetTracker::new(self.budget);
        let source = self.source_mode.as_str();
        let span = self.generation_span(source);
        let _entered = span.enter();
        tracing::info!(operation_id = "unavailable", "generation started");

        let lowering = self.lower_external_ir(&budget, &mut policy, &mut enum_value_entries)?;
        self.prepare_registered_modules()?;
        let source_kind = self.source_kind()?;
        let config = self.cfg.clone();
        let acquisition = self
            .acquisition_facts(source_kind)
            .with_selection_inventory(lowering.selection_inventory);
        let AcquiredGraph {
            normalized,
            policy,
            live_import_prefixes,
            python_metadata,
        } = self.acquire_and_normalize(
            source_kind,
            acquisition,
            &config,
            &mut enum_value_entries,
            policy,
            &budget,
        )?;
        let operation_id = self.generation_operation_id(&normalized, &config, &policy, &budget)?;
        if let Some(operation_id_out) = operation_id_out {
            *operation_id_out = Some(operation_id.as_str().to_owned());
        }
        span.record("operation_id", operation_id.as_str());
        check_normalized_resources(&normalized, &enum_value_entries, &budget)?;
        let graph_complete = normalized.graph().completeness().is_complete();
        let policy = policy
            .with_python_metadata(python_metadata)
            .with_operation_id(operation_id.as_str());
        let result = emit_normalized(
            &normalized,
            live_import_prefixes,
            &policy,
            &budget,
            lowering.validation_lowering_passes,
        );

        let terminal = TerminalPhase {
            policy: &policy,
            config: &config,
            budget: &budget,
            operation_id: operation_id.as_str(),
            source_kind,
            source,
            graph_complete,
            semantic_manifest,
            selection_request: self.selection_request.as_ref(),
            normalized: &normalized,
            selection_enum_sources: &lowering.selection_enum_sources,
        };
        let mut failures = TerminalFailures::new(
            precision_failure_out.is_some(),
            analysis_failure_out.is_some(),
        );
        let result = terminal.finish(result, &mut failures);
        failures.write_back(precision_failure_out, analysis_failure_out);
        result
    }

    /// Acquire live context when needed, register every module, and normalize the graph.
    fn acquire_and_normalize(
        &mut self,
        source_kind: SourceKind,
        acquisition: AcquisitionFacts,
        config: &crate::Config,
        enum_value_entries: &mut EnumValueEntries,
        policy: EmissionPolicy,
        budget: &BudgetTracker,
    ) -> Result<AcquiredGraph> {
        let mut modules = std::mem::take(&mut self.modules);
        let (live_parents, live_import_prefixes, python_metadata) = match source_kind {
            SourceKind::ExternalIr => (Vec::new(), None, None),
            SourceKind::Live => self.acquire_live_context(config, &mut modules)?,
        };
        let policy = self.register_acquired_modules(
            source_kind,
            &mut modules,
            enum_value_entries,
            policy,
            budget,
        )?;
        let normalized =
            self.normalize_acquired(acquisition, config, modules, live_parents, budget)?;
        let policy = with_live_overload_groups(policy, source_kind, &normalized);
        Ok(AcquiredGraph {
            normalized,
            policy,
            live_import_prefixes,
            python_metadata,
        })
    }

    /// Resolve the terminal emission policy and take the registered enum-value facts.
    fn resolve_generation_policy(
        &mut self,
        policy: EmissionPolicy,
        precision_failure_out: Option<&mut Option<crate::analysis::PrecisionFailure>>,
        analysis_failure_out: Option<&mut Option<crate::analysis::AnalysisOutputFailure>>,
    ) -> Result<(EmissionPolicy, EnumValueEntries)> {
        self.validate_generation_option_timing()?;
        let policy = policy.with_generation_options(self.generation_options.clone());
        let mut policy = match policy.resolve_precision_for_options() {
            Ok(policy) => policy,
            Err(error) => {
                return Err(invalid_precision_policy(
                    error,
                    precision_failure_out,
                    analysis_failure_out,
                ));
            }
        };
        let enum_value_entries = std::mem::take(&mut self.enum_value_entries);
        if let Some(selection) = &self.selection_request {
            policy = policy.with_selection(selection.clone());
        }
        self.check_live_analysis_ownership(&policy)?;
        Ok((policy, enum_value_entries))
    }

    fn check_live_analysis_ownership(&self, policy: &EmissionPolicy) -> Result<()> {
        if policy.analysis()
            && self.source_mode == SourceMode::Live
            && !self.cfg.deduplicate_inherited_members
            && !self.annotation_facts.captures_ownership()
        {
            return Err(PyBindgenError::CodegenError(
                "live analysis with deduplicate_inherited_members=false requires Codegen::with_analysis before source registration".into(),
            ));
        }
        Ok(())
    }

    fn generation_span(&self, source: &'static str) -> tracing::Span {
        let pending_external_modules = self
            .external_ir_state
            .as_ref()
            .map_or(0, crate::external_ir::ExternalIrState::pending_module_count);
        let input_modules = if self.source_mode == SourceMode::ExternalIr {
            pending_external_modules
        } else {
            self.modules.len()
        };
        tracing::info_span!(
            "pyo3_bindgen.generate",
            operation_id = tracing::field::Empty,
            source,
            input_modules,
            pending_external_modules,
            generate_dependencies = self.cfg.generate_dependencies,
            deduplicate_inherited_members = self.cfg.deduplicate_inherited_members,
        )
    }

    /// Validate and lower pending external IR, when this run has any.
    fn lower_external_ir(
        &mut self,
        budget: &BudgetTracker,
        policy: &mut EmissionPolicy,
        enum_value_entries: &mut EnumValueEntries,
    ) -> Result<ExternalIrLowering> {
        let mut lowering = ExternalIrLowering::default();
        if self.source_mode == SourceMode::ExternalIr {
            if let Some(state) = self.external_ir_state.take() {
                lowering =
                    self.validate_and_lower_external_ir(state, budget, policy, enum_value_entries)?;
            }
        }
        Ok(lowering)
    }

    fn validate_and_lower_external_ir(
        &mut self,
        state: crate::external_ir::ExternalIrState,
        budget: &BudgetTracker,
        policy: &mut EmissionPolicy,
        enum_value_entries: &mut EnumValueEntries,
    ) -> Result<ExternalIrLowering> {
        let pending_modules = state.pending_module_count();
        let registrations = state.registration_count();
        let phase = tracing::debug_span!(
            "pyo3_bindgen.generate.phase",
            phase = "external_ir_validation_lowering",
            pending_modules,
            registrations,
        );
        let _entered = phase.enter();
        let derived_nested_owner_nodes = self.validate_external_ir_structure(&state, budget)?;
        let (async_metadata_facts, selection_overload_groups) =
            if let Some(metadata) = self.external_ir_metadata.take() {
                self.consume_external_ir_metadata(
                    &metadata,
                    &state,
                    budget,
                    derived_nested_owner_nodes,
                    policy,
                    enum_value_entries,
                )?
            } else {
                if derived_nested_owner_nodes > 0 {
                    check_derived_nested_owner_nodes(&state, budget, derived_nested_owner_nodes)?;
                }
                (None, Vec::new())
            };
        #[cfg(feature = "stubs")]
        let selection_overload_groups =
            self.apply_stub_overloads(&state, budget, policy, selection_overload_groups)?;
        let (finish, selection_inventory, selection_enum_sources) = self.finish_external_ir(
            state,
            budget,
            async_metadata_facts.as_ref(),
            enum_value_entries,
            &selection_overload_groups,
        )?;
        let validation_lowering_passes =
            self.install_external_ir_finish(finish, pending_modules, budget)?;
        Ok(ExternalIrLowering {
            validation_lowering_passes,
            selection_inventory,
            selection_enum_sources,
        })
    }

    /// Check the raw external graph shape and return derived nested-owner model nodes.
    fn validate_external_ir_structure(
        &self,
        state: &crate::external_ir::ExternalIrState,
        budget: &BudgetTracker,
    ) -> Result<usize> {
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
        Ok(nested_owner_validation
            .as_ref()
            .map_or(0, |validation| validation.model_nodes))
    }

    /// Consume attached extension facts in their established check and diagnostic order.
    fn consume_external_ir_metadata(
        &mut self,
        metadata: &crate::ExternalIrMetadata,
        state: &crate::external_ir::ExternalIrState,
        budget: &BudgetTracker,
        derived_nested_owner_nodes: usize,
        policy: &mut EmissionPolicy,
        enum_value_entries: &mut EnumValueEntries,
    ) -> Result<(
        Option<crate::async_metadata::AsyncMetadata>,
        Vec<crate::overload::ResolvedOverloadGroup>,
    )> {
        let enabled = self.generation_options.overloads();
        let matches_schema = metadata.matches_schema(state.schema());
        let status = metadata_status(metadata, matches_schema, crate::MetadataFamily::Overloads);
        let async_status = metadata_status(metadata, matches_schema, crate::MetadataFamily::Async);
        self.consume_enum_value_metadata(metadata, matches_schema, enum_value_entries)?;
        check_requested_overload_status(enabled, status)?;
        let async_metadata_facts = self.consume_async_metadata(metadata, async_status)?;
        let derived_nested_nodes =
            self.check_nested_metadata(metadata, matches_schema, derived_nested_owner_nodes)?;
        let merged_overloads = merge_overload_metadata(metadata, status)?;
        check_external_metadata_resources(
            metadata,
            state,
            budget,
            merged_overloads.as_ref(),
            derived_nested_nodes,
        )?;
        let selection_overload_groups = self.consume_overload_metadata(
            status,
            merged_overloads.as_ref(),
            state,
            enabled,
            policy,
        )?;
        Ok((async_metadata_facts, selection_overload_groups))
    }

    /// Check the nested-class family and return the derived owner nodes it still charges.
    fn check_nested_metadata(
        &mut self,
        metadata: &crate::ExternalIrMetadata,
        matches_schema: bool,
        derived_nested_owner_nodes: usize,
    ) -> Result<usize> {
        let nested_enabled = self.generation_options.nested_classes();
        let nested_status = metadata_status(
            metadata,
            matches_schema,
            crate::MetadataFamily::NestedClasses,
        );
        self.check_nested_metadata_status(nested_enabled, nested_status)?;
        Ok(
            if nested_enabled && nested_status != crate::MetadataStatus::Recognized {
                derived_nested_owner_nodes
            } else {
                0
            },
        )
    }

    /// Apply recognized overload metadata, or warn that a present family went unconsumed.
    fn consume_overload_metadata(
        &mut self,
        status: crate::MetadataStatus,
        merged_overloads: Option<&crate::overload::OverloadMetadata>,
        state: &crate::external_ir::ExternalIrState,
        enabled: bool,
        policy: &mut EmissionPolicy,
    ) -> Result<Vec<crate::overload::ResolvedOverloadGroup>> {
        let mut selection_overload_groups = Vec::new();
        if status == crate::MetadataStatus::Recognized {
            if let Some(overloads) = merged_overloads {
                self.apply_recognized_overloads(
                    overloads,
                    state,
                    enabled,
                    policy,
                    &mut selection_overload_groups,
                )?;
            }
        } else if status != crate::MetadataStatus::Absent {
            self.dependency_diagnostics.push(DomainDiagnostic::warning(
                "overload_unconsumed",
                "pyo3_bindgen.overloads",
                format!("overload metadata was not emitted because its status is {status:?}"),
            ));
        }
        Ok(selection_overload_groups)
    }

    fn consume_enum_value_metadata(
        &mut self,
        metadata: &crate::ExternalIrMetadata,
        matches_schema: bool,
        enum_value_entries: &mut EnumValueEntries,
    ) -> Result<()> {
        let enum_values_status =
            metadata_status(metadata, matches_schema, crate::MetadataFamily::EnumValues);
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
            self.retain_enabled_enum_values(metadata, enum_value_entries);
        }
        Ok(())
    }

    fn retain_enabled_enum_values(
        &self,
        metadata: &crate::ExternalIrMetadata,
        enum_value_entries: &mut EnumValueEntries,
    ) {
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

    fn consume_async_metadata(
        &mut self,
        metadata: &crate::ExternalIrMetadata,
        async_status: crate::MetadataStatus,
    ) -> Result<Option<crate::async_metadata::AsyncMetadata>> {
        let async_enabled = self.generation_options.async_adapters();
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
            return Ok(metadata.async_facts().cloned());
        }
        Ok(None)
    }

    fn check_nested_metadata_status(
        &mut self,
        nested_enabled: bool,
        nested_status: crate::MetadataStatus,
    ) -> Result<()> {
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
        Ok(())
    }

    /// Validate recognized overload facts against the terminal schema, then lower or report them.
    fn apply_recognized_overloads(
        &mut self,
        overloads: &crate::overload::OverloadMetadata,
        state: &crate::external_ir::ExternalIrState,
        enabled: bool,
        policy: &mut EmissionPolicy,
        selection_overload_groups: &mut Vec<crate::overload::ResolvedOverloadGroup>,
    ) -> Result<()> {
        match overloads.validate_against(state.schema()) {
            Ok(resolved) if enabled => {
                selection_overload_groups.extend(resolved.iter().cloned());
                self.lower_recognized_overloads(state, &resolved, policy)?;
            }
            Ok(resolved) => {
                selection_overload_groups.extend(resolved.iter().cloned());
                let count = resolved.len();
                if count > 0 {
                    self.dependency_diagnostics.push(DomainDiagnostic::warning(
                        "overload_unconsumed",
                        "pyo3_bindgen.overloads",
                        format!(
                            "{count} recognized overload group(s) were not emitted because overload generation is disabled"
                        ),
                    ));
                }
            }
            Err(error) if enabled => {
                return Err(PyBindgenError::CodegenError(format!(
                    "requested overload metadata is invalid for the terminal SchemaIr: {error}"
                )));
            }
            Err(error) => {
                self.dependency_diagnostics.push(DomainDiagnostic::warning(
                    "overload_unconsumed",
                    "pyo3_bindgen.overloads",
                    format!(
                        "recognized overload metadata was not emitted because it does not match the terminal SchemaIr: {error}"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn lower_recognized_overloads(
        &mut self,
        state: &crate::external_ir::ExternalIrState,
        resolved: &[crate::overload::ResolvedOverloadGroup],
        policy: &mut EmissionPolicy,
    ) -> Result<()> {
        let unresolved = resolved.iter().filter(|group| group.kind.is_none()).count();
        let groups = crate::overload::lower_for_emission(
            &self.cfg,
            state.schema(),
            resolved,
            &mut self.annotation_facts,
        )?;
        if unresolved > 0 {
            self.dependency_diagnostics.push(DomainDiagnostic::warning(
                "overload_unconsumed",
                "pyo3_bindgen.overloads",
                format!(
                    "{unresolved} legacy class-owned overload group(s) lack a callable kind and remain unconsumed"
                ),
            ));
        }
        *policy = policy.clone().with_overload_groups(groups);
        Ok(())
    }

    /// Replay overload groups retained by the static stub producer.
    #[cfg(feature = "stubs")]
    fn apply_stub_overloads(
        &mut self,
        state: &crate::external_ir::ExternalIrState,
        budget: &BudgetTracker,
        policy: &mut EmissionPolicy,
        mut selection_overload_groups: Vec<crate::overload::ResolvedOverloadGroup>,
    ) -> Result<Vec<crate::overload::ResolvedOverloadGroup>> {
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
                check_stub_overload_resources(state, budget, &resolved)?;
                self.lower_stub_overloads(state, &resolved, policy)?;
            }
        }
        Ok(selection_overload_groups)
    }

    #[cfg(feature = "stubs")]
    fn lower_stub_overloads(
        &mut self,
        state: &crate::external_ir::ExternalIrState,
        resolved: &[crate::overload::ResolvedOverloadGroup],
        policy: &mut EmissionPolicy,
    ) -> Result<()> {
        if self.generation_options.overloads() {
            self.lower_recognized_overloads(state, resolved, policy)?;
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
        Ok(())
    }

    /// Validate and lower the external graph, observing selection facts when requested.
    fn finish_external_ir(
        &self,
        state: crate::external_ir::ExternalIrState,
        budget: &BudgetTracker,
        async_metadata_facts: Option<&crate::async_metadata::AsyncMetadata>,
        enum_value_entries: &EnumValueEntries,
        selection_overload_groups: &[crate::overload::ResolvedOverloadGroup],
    ) -> Result<(
        crate::external_ir::ExternalIrFinish,
        Option<crate::selection::source::SourceInventory>,
        Vec<crate::selection::enum_source_facts::EnumSourceFacts>,
    )> {
        if self.selection_request.is_some() {
            let (finish, (inventory, enum_sources)) = state
                .finish_observed_fallible_with_metadata_and_budget(
                    &self.cfg,
                    true,
                    &self.generation_options,
                    async_metadata_facts,
                    enum_value_entries,
                    budget,
                    |validated| {
                        observe_selection_sources(
                            validated,
                            budget,
                            &self.generation_options,
                            async_metadata_facts,
                            selection_overload_groups,
                        )
                    },
                )?;
            Ok((finish, Some(inventory), enum_sources))
        } else {
            let finish = state
                .finish_observed_fallible_with_metadata_and_budget(
                    &self.cfg,
                    false,
                    &self.generation_options,
                    async_metadata_facts,
                    enum_value_entries,
                    budget,
                    |_| Ok(()),
                )?
                .0;
            Ok((finish, None, Vec::new()))
        }
    }

    /// Install lowered external modules and annotations; return the lowering pass count.
    fn install_external_ir_finish(
        &mut self,
        finish: crate::external_ir::ExternalIrFinish,
        pending_modules: usize,
        budget: &BudgetTracker,
    ) -> Result<usize> {
        self.nested_owners = finish.nested_owners.clone();
        let validation_lowering_passes = finish.validation_lowering_passes;
        tracing::debug!(
            pending_modules,
            modules = finish.modules.len(),
            registrations = finish.registration_count,
            validation_lowering_passes = finish.validation_lowering_passes,
            "external IR graph validated and lowered"
        );
        let mut finished_modules = finish.modules;
        crate::nested_metadata::assign_companion_paths(&mut finished_modules, &self.nested_owners)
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
        Ok(validation_lowering_passes)
    }

    /// Reject empty input and tag directly registered source modules.
    fn prepare_registered_modules(&mut self) -> Result<()> {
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
        Ok(())
    }

    fn source_kind(&self) -> Result<SourceKind> {
        match self.source_mode {
            SourceMode::Live => Ok(SourceKind::Live),
            SourceMode::ExternalIr => Ok(SourceKind::ExternalIr),
            SourceMode::Unset => Err(PyBindgenError::CodegenError(
                "cannot normalize a Codegen without a selected source mode".to_owned(),
            )),
        }
    }

    fn acquisition_facts(&self, source_kind: SourceKind) -> AcquisitionFacts {
        match source_kind {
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
        }
    }

    /// Discover live dependencies and build the live parent and import context.
    fn acquire_live_context(
        &mut self,
        config: &crate::Config,
        modules: &mut Vec<crate::syntax::Module>,
    ) -> Result<(
        Vec<crate::syntax::Module>,
        Option<crate::planning::ImportPrefixes>,
        Option<crate::report::PythonMetadata>,
    )> {
        let live_policy = crate::live_operation::LivePolicy::from_config(config);
        let (context, metadata) =
            crate::live_operation::with_generation_session(live_policy, |session| {
                if config.generate_dependencies {
                    self.discover_live_dependencies(session, config, modules)?;
                }
                session.generation_context(config, modules)
            })?;
        let (parents, prefixes) = context.into_parts();
        Ok((parents, Some(prefixes), metadata))
    }

    fn discover_live_dependencies(
        &mut self,
        session: &crate::live_operation::LiveSession<'_>,
        config: &crate::Config,
        modules: &mut Vec<crate::syntax::Module>,
    ) -> Result<()> {
        let dependency_span = tracing::debug_span!(
            "pyo3_bindgen.generate.phase",
            phase = "dependency_discovery",
        );
        let _phase = dependency_span.enter();
        let mut observations = Vec::new();
        let mut remaining_members =
            crate::enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
        let acquired = session.discover_dependencies_with_enum_values(
            config,
            modules,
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
        Ok(())
    }

    /// Finish source registration: live hierarchy repair, enum values, and nested owners.
    fn register_acquired_modules(
        &mut self,
        source_kind: SourceKind,
        modules: &mut [crate::syntax::Module],
        enum_value_entries: &mut EnumValueEntries,
        policy: EmissionPolicy,
        budget: &BudgetTracker,
    ) -> Result<EmissionPolicy> {
        if source_kind == SourceKind::Live {
            Self::sanitize_ambiguous_live_hierarchies(modules, &mut self.annotation_facts);
        }
        enum_value_entries.extend(std::mem::take(&mut self.enum_value_entries));
        let policy = policy.with_enum_values(
            enum_value_entries.clone(),
            self.enum_value_observations.clone(),
        );
        if source_kind == SourceKind::Live && self.nested_classes_active() {
            self.assign_live_nested_owners(modules)?;
        }
        budget.checkpoint_wall(ResourcePhase::Registration)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Registration)?;
        if source_kind == SourceKind::Live && !self.generation_options.overloads() {
            self.annotation_facts.discard_overload_family_facts();
        }
        Ok(policy)
    }

    fn assign_live_nested_owners(&mut self, modules: &mut [crate::syntax::Module]) -> Result<()> {
        self.nested_owners =
            crate::nested_metadata::derive_live_owner_map(modules).map_err(|error| {
                PyBindgenError::CodegenError(format!(
                    "live nested class ownership is invalid: {error}"
                ))
            })?;
        crate::nested_metadata::assign_companion_paths(modules, &self.nested_owners).map_err(
            |error| {
                PyBindgenError::CodegenError(format!(
                    "live nested class Rust namespace could not be allocated: {error}"
                ))
            },
        )?;
        Ok(())
    }

    fn normalize_acquired(
        &mut self,
        acquisition: AcquisitionFacts,
        config: &crate::Config,
        modules: Vec<crate::syntax::Module>,
        live_parents: Vec<crate::syntax::Module>,
        budget: &BudgetTracker,
    ) -> Result<crate::normalized::Normalized> {
        let phase = tracing::debug_span!("pyo3_bindgen.generate.phase", phase = "normalization",);
        let _entered = phase.enter();
        let input = NormalizationInput {
            acquisition: acquisition.with_annotations(std::mem::take(&mut self.annotation_facts)),
            config: config.clone(),
            modules,
            dependency_diagnostics: std::mem::take(&mut self.dependency_diagnostics),
            live_parents,
        };
        crate::normalized::normalize(input, budget)
    }

    fn generation_operation_id(
        &self,
        normalized: &crate::normalized::Normalized,
        config: &crate::Config,
        policy: &EmissionPolicy,
        budget: &BudgetTracker,
    ) -> Result<crate::operation::OperationId> {
        let selected_operation_id = self
            .selection_request
            .as_ref()
            .map(|request| {
                crate::operation::OperationId::for_graph_with_selection(
                    normalized.graph(),
                    config,
                    policy.precision().map(AsRef::as_ref),
                    policy.generation_options(),
                    request,
                    budget,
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
                config,
                policy.precision().map(AsRef::as_ref),
                policy.generation_options(),
                budget,
                policy.enum_values(),
            )?
        } else {
            crate::operation::OperationId::for_graph(normalized.graph(), config)?
        };
        Ok(operation_id)
    }
}

type EnumValueEntries = std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>;

/// Facts the external-IR validation and lowering phase hands to later phases.
#[derive(Default)]
struct ExternalIrLowering {
    validation_lowering_passes: usize,
    selection_inventory: Option<crate::selection::source::SourceInventory>,
    selection_enum_sources: Vec<crate::selection::enum_source_facts::EnumSourceFacts>,
}

/// Typed failures retained for the opt-in precision and analysis terminals.
struct TerminalFailures {
    retain_precision: bool,
    retain_analysis: bool,
    precision: Option<crate::analysis::PrecisionFailure>,
    analysis: Option<crate::analysis::AnalysisOutputFailure>,
}

impl TerminalFailures {
    fn new(retain_precision: bool, retain_analysis: bool) -> Self {
        Self {
            retain_precision,
            retain_analysis,
            precision: None,
            analysis: None,
        }
    }

    /// Hand each retained typed failure to the caller that requested it.
    fn write_back(
        self,
        precision_out: Option<&mut Option<crate::analysis::PrecisionFailure>>,
        analysis_out: Option<&mut Option<crate::analysis::AnalysisOutputFailure>>,
    ) {
        if let Some(destination) = precision_out {
            *destination = self.precision;
        }
        if let Some(destination) = analysis_out {
            *destination = self.analysis;
        }
    }
}

/// The normalized graph and the policy facts acquisition contributes to emission.
struct AcquiredGraph {
    normalized: crate::normalized::Normalized,
    policy: EmissionPolicy,
    live_import_prefixes: Option<crate::planning::ImportPrefixes>,
    python_metadata: Option<crate::report::PythonMetadata>,
}

/// Borrowed facts shared by the post-emission completeness, analysis, semantic,
/// and completion-event phases.
struct TerminalPhase<'a> {
    policy: &'a EmissionPolicy,
    config: &'a crate::Config,
    budget: &'a BudgetTracker,
    operation_id: &'a str,
    source_kind: SourceKind,
    source: &'static str,
    graph_complete: bool,
    semantic_manifest: bool,
    selection_request: Option<&'a std::sync::Arc<crate::selection::Request>>,
    normalized: &'a crate::normalized::Normalized,
    selection_enum_sources: &'a [crate::selection::enum_source_facts::EnumSourceFacts],
}

impl TerminalPhase<'_> {
    /// Apply strict completeness, analysis, and semantic phases, then emit the completion event.
    fn finish(
        &self,
        result: Result<crate::emission::EmittedBindings>,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        let result = if self.config.strict_completeness && !self.source_kind.is_external_ir() {
            result.and_then(|emitted| self.enforce_strict_completeness(emitted, failures))
        } else {
            result
        };
        let result = result.and_then(|emitted| self.attach_outputs(emitted, failures));
        self.trace_outcome(&result, failures);
        result
    }

    fn enforce_strict_completeness(
        &self,
        emitted: crate::emission::EmittedBindings,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        let submodule_counts = crate::emission::discovery_counts(
            &emitted.generated.report.diagnostics,
            crate::report::DiscoverySubject::Submodule,
        );
        let dependency_counts = crate::emission::discovery_counts(
            &emitted.generated.report.diagnostics,
            crate::report::DiscoverySubject::Dependency,
        );
        if !self.graph_complete || submodule_counts[2] > 0 || dependency_counts[2] > 0 {
            Err(self.strict_completeness_failure(
                emitted,
                submodule_counts,
                dependency_counts,
                failures,
            ))
        } else {
            Ok(emitted)
        }
    }

    fn strict_completeness_failure(
        &self,
        emitted: crate::emission::EmittedBindings,
        submodule_counts: [usize; 5],
        dependency_counts: [usize; 5],
        failures: &mut TerminalFailures,
    ) -> PyBindgenError {
        tracing::error!(
            operation_id = self.operation_id,
            failure_kind = "strict_completeness",
            complete = self.graph_complete,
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
        if failures.retain_precision || failures.retain_analysis {
            // Opt-in command callers enforce discovery before precision while
            // retaining the selected per-origin facts for a recovery report.
            let failure = strict_completeness_recovery(emitted, &message);
            if failures.retain_analysis {
                failures.analysis =
                    Some(crate::analysis::AnalysisOutputFailure::generation(failure));
            } else {
                failures.precision = Some(crate::analysis::PrecisionFailure::generation(failure));
            }
        }
        PyBindgenError::CodegenError(message)
    }

    fn attach_outputs(
        &self,
        mut emitted: crate::emission::EmittedBindings,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        if self.policy.analysis() {
            emitted = self.attach_analysis(emitted, failures)?;
        }
        if self.semantic_manifest {
            emitted = self.attach_semantic_manifest(emitted)?;
        }
        Ok(emitted)
    }

    fn attach_analysis(
        &self,
        mut emitted: crate::emission::EmittedBindings,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        let projected = crate::analysis::GenerationAnalysis::from_selected(
            &emitted.decisions,
            self.operation_id,
            emitted.selected_model,
            self.source_kind.is_external_ir(),
            self.policy.precision().map(AsRef::as_ref),
            self.budget,
        )?;
        if let Some(precision) = self.policy.precision() {
            let (assessment, rejection) = self.evaluate_precision(&projected, precision)?;
            if let Some(kind) = rejection {
                return self.reject_precision(kind, emitted, projected, assessment, failures);
            }
            emitted.precision = Some(assessment);
        }
        if let Some(maximum) = self.policy.analysis_max_bytes() {
            emitted = self.serialize_analysis(emitted, &projected.analysis, maximum, failures)?;
        }
        emitted.analysis = Some(projected.analysis);
        Ok(emitted)
    }

    fn evaluate_precision(
        &self,
        projected: &crate::analysis::ProjectedAnalysis,
        precision: &std::sync::Arc<crate::analysis::PrecisionPolicy>,
    ) -> Result<(
        crate::analysis::PrecisionAssessment,
        Option<crate::analysis::PrecisionFailureKind>,
    )> {
        use crate::analysis::{PrecisionAssessment, PrecisionFailureKind};

        let assessment =
            PrecisionAssessment::evaluate(&projected.analysis, precision.clone(), self.budget)?;
        let rejection = if !projected.unmatched_symbols.is_empty() {
            Some(PrecisionFailureKind::EmptySelection)
        } else if assessment.matching_positions() > precision.maximum() {
            Some(PrecisionFailureKind::LimitExceeded)
        } else {
            None
        };
        tracing::info!(
            operation_id = self.operation_id,
            positions = assessment.positions(),
            fallback_positions = assessment.fallback_positions(),
            explicit_any_positions = assessment.explicit_any_positions(),
            matching_positions = assessment.matching_positions(),
            maximum = precision.maximum(),
            outcome = rejection.map_or("passed", PrecisionFailureKind::code),
            "precision policy evaluated"
        );
        Ok((assessment, rejection))
    }

    fn reject_precision(
        &self,
        kind: crate::analysis::PrecisionFailureKind,
        emitted: crate::emission::EmittedBindings,
        projected: crate::analysis::ProjectedAnalysis,
        assessment: crate::analysis::PrecisionAssessment,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        let failure = crate::analysis::PrecisionFailure::policy(
            kind,
            emitted.generated.report,
            projected.analysis,
            assessment,
            projected.unmatched_symbols,
        );
        let error = PyBindgenError::CodegenError(failure.to_string());
        self.budget.checkpoint_wall(ResourcePhase::Emission)?;
        self.budget
            .checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
        failures.precision = Some(failure);
        Err(error)
    }

    fn serialize_analysis(
        &self,
        mut emitted: crate::emission::EmittedBindings,
        analysis: &crate::analysis::GenerationAnalysis,
        maximum: usize,
        failures: &mut TerminalFailures,
    ) -> Result<crate::emission::EmittedBindings> {
        use crate::analysis::{AnalysisOutputFailure, SerializationFailure};
        match crate::analysis::serialize_analysis(
            analysis,
            emitted.precision.as_ref(),
            &emitted.artifact,
            crate::analysis::AnalysisSource {
                config: self.config,
                kind: self.source,
                capture_ownership: emitted.decisions.annotations.captures_ownership(),
                call_builders: self.policy.generation_options().call_builders(),
                type_families: self.policy.generation_options().type_families(),
            },
            maximum,
            self.budget,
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
                self.budget.checkpoint_wall(ResourcePhase::Emission)?;
                self.budget
                    .checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
                failures.analysis = Some(failure);
                return Err(error);
            }
        }
        Ok(emitted)
    }

    fn attach_semantic_manifest(
        &self,
        mut emitted: crate::emission::EmittedBindings,
    ) -> Result<crate::emission::EmittedBindings> {
        #[cfg(test)]
        SEMANTIC_MANIFEST_BUILDS.with(|builds| builds.set(builds.get() + 1));
        let request = self.selection_request.ok_or_else(|| {
            PyBindgenError::CodegenError(
                "semantic generation requires with_selection before source registration".into(),
            )
        })?;
        let selection = emitted.selection.as_ref().ok_or_else(|| {
            PyBindgenError::CodegenError("selected emission lost its source facts".into())
        })?;
        let precision = crate::selection::precision::SelectionPrecision::from_selected(
            &emitted.decisions,
            selection,
            self.budget,
        )?;
        let semantic = crate::selection::manifest::SemanticManifest::from_selected(
            &emitted,
            request,
            self.config,
            self.normalized.graph(),
            self.selection_enum_sources,
            self.policy,
            self.budget,
        )?
        .with_precision(precision);
        emitted.semantic_bytes = Some(semantic.canonical_bytes(self.budget)?);
        emitted.semantic = Some(semantic);
        Ok(emitted)
    }

    fn trace_outcome(
        &self,
        result: &Result<crate::emission::EmittedBindings>,
        failures: &TerminalFailures,
    ) {
        match result {
            Ok(emitted) => self.trace_completed(emitted),
            Err(error) => {
                let failure_kind = failure_kind(error, failures);
                tracing::error!(
                    operation_id = self.operation_id,
                    failure_kind,
                    "generation failed"
                );
                tracing::debug!(error = %error, "generation failure detail");
            }
        }
    }

    fn trace_completed(&self, emitted: &crate::emission::EmittedBindings) {
        let submodules = crate::emission::discovery_counts(
            &emitted.generated.report.diagnostics,
            crate::report::DiscoverySubject::Submodule,
        );
        let dependencies = crate::emission::discovery_counts(
            &emitted.generated.report.diagnostics,
            crate::report::DiscoverySubject::Dependency,
        );
        tracing::info!(
            operation_id = self.operation_id,
            selected_candidate = emitted.selected_model,
            canonical_renders = emitted.canonical_renders,
            candidate_clones = emitted.module_tree_clones,
            validation_lowering_passes = emitted.validation_lowering_passes,
            normalization_passes = emitted.normalization_passes,
            modules = emitted.generated.report.modules.len(),
            diagnostics = emitted.generated.report.diagnostics.len(),
            warnings = emitted.generated.report.warning_count(),
            errors = emitted.generated.report.error_count(),
            complete = self.graph_complete,
            strict_requested = self.config.strict_completeness,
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
}

/// Record an invalid precision policy for the typed terminal that requested it.
fn invalid_precision_policy(
    error: crate::analysis::PrecisionConfigError,
    precision_failure_out: Option<&mut Option<crate::analysis::PrecisionFailure>>,
    analysis_failure_out: Option<&mut Option<crate::analysis::AnalysisOutputFailure>>,
) -> PyBindgenError {
    let failure = crate::analysis::PrecisionFailure::invalid_policy(error);
    let message = failure.to_string();
    if let Some(destination) = analysis_failure_out {
        *destination = Some(crate::analysis::AnalysisOutputFailure::precision(failure));
    } else if let Some(destination) = precision_failure_out {
        *destination = Some(failure);
    }
    PyBindgenError::CodegenError(message)
}

fn metadata_status(
    metadata: &crate::ExternalIrMetadata,
    matches_schema: bool,
    family: crate::MetadataFamily,
) -> crate::MetadataStatus {
    if matches_schema {
        metadata.status(family)
    } else {
        crate::MetadataStatus::SchemaMismatch
    }
}

fn check_requested_overload_status(enabled: bool, status: crate::MetadataStatus) -> Result<()> {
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
    Ok(())
}

/// Merge the universal and stub overload families of recognized metadata.
fn merge_overload_metadata(
    metadata: &crate::ExternalIrMetadata,
    status: crate::MetadataStatus,
) -> Result<Option<crate::overload::OverloadMetadata>> {
    if status != crate::MetadataStatus::Recognized {
        return Ok(None);
    }
    let Some(facts) = metadata.overload_facts() else {
        return Ok(None);
    };
    match (&facts.universal, &facts.stub) {
        (Some(universal), Some(stub)) => universal.union(stub),
        (Some(universal), None) => Ok(universal.clone()),
        (None, Some(stub)) => Ok(stub.clone()),
        (None, None) => {
            return Err(PyBindgenError::CodegenError(
                "recognized overload metadata has no family facts".into(),
            ));
        }
    }
    .map(Some)
    .map_err(|error| {
        PyBindgenError::CodegenError(format!(
            "recognized overload metadata could not be merged: {error}"
        ))
    })
}

/// Check terminal model-node and recursion budgets including attached metadata.
fn check_external_metadata_resources(
    metadata: &crate::ExternalIrMetadata,
    state: &crate::external_ir::ExternalIrState,
    budget: &BudgetTracker,
    merged_overloads: Option<&crate::overload::OverloadMetadata>,
    derived_nested_nodes: usize,
) -> Result<()> {
    let metadata_total = metadata_model_node_total(
        state.resources().model_nodes,
        metadata.model_nodes(),
        merged_overloads.map_or(Ok(0), merged_overload_model_nodes),
        derived_nested_nodes,
    )?;
    budget.check_whole_resource(
        crate::ResourceKind::ModelNodes,
        ResourcePhase::Validation,
        metadata_total as u128,
    )?;
    let overload_depth = metadata.overload_recursion_depth().ok_or_else(|| {
        PyBindgenError::CodegenError("external overload recursion depth overflow".into())
    })?;
    budget.check_whole_resource(
        crate::ResourceKind::RecursionDepth,
        ResourcePhase::Validation,
        state.resources().recursion_depth.max(overload_depth) as u128,
    )
}

/// Total terminal model nodes: lowered IR, source metadata, merged overloads, and
/// derived nested owners. A `None` source count is an overflow detected upstream; the
/// source overflow is reported before a merged-overload overflow.
fn metadata_model_node_total(
    state_nodes: usize,
    source_metadata_nodes: Option<usize>,
    merged_overload_nodes: Result<usize>,
    derived_nested_nodes: usize,
) -> Result<usize> {
    let overflow =
        || PyBindgenError::CodegenError("external metadata model node count overflow".into());
    let source_metadata_nodes = source_metadata_nodes.ok_or_else(overflow)?;
    let merged_overload_nodes = merged_overload_nodes?;
    source_metadata_nodes
        .checked_add(merged_overload_nodes)
        .and_then(|nodes| nodes.checked_add(derived_nested_nodes))
        .and_then(|nodes| state_nodes.checked_add(nodes))
        .ok_or_else(overflow)
}

fn merged_overload_model_nodes(overloads: &crate::overload::OverloadMetadata) -> Result<usize> {
    overloads.model_nodes().ok_or_else(|| {
        PyBindgenError::CodegenError("merged overload metadata model node count overflow".into())
    })
}

fn check_derived_nested_owner_nodes(
    state: &crate::external_ir::ExternalIrState,
    budget: &BudgetTracker,
    derived_nested_owner_nodes: usize,
) -> Result<()> {
    let model_nodes = state
        .resources()
        .model_nodes
        .checked_add(derived_nested_owner_nodes)
        .ok_or_else(|| {
            PyBindgenError::CodegenError("external nested-class model node count overflow".into())
        })?;
    budget.check_whole_resource(
        crate::ResourceKind::ModelNodes,
        ResourcePhase::Validation,
        model_nodes as u128,
    )
}

#[cfg(feature = "stubs")]
fn check_stub_overload_resources(
    state: &crate::external_ir::ExternalIrState,
    budget: &BudgetTracker,
    resolved: &[crate::overload::ResolvedOverloadGroup],
) -> Result<()> {
    let (overload_nodes, overload_depth) = crate::overload::resolved_resource_shape(resolved)
        .ok_or_else(|| {
            PyBindgenError::CodegenError("static stub overload resource shape overflow".into())
        })?;
    let total_nodes = state
        .resources()
        .model_nodes
        .checked_add(overload_nodes)
        .ok_or_else(|| {
            PyBindgenError::CodegenError("static stub overload model node count overflow".into())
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
    )
}

/// Observe the selection inventory and enum source facts of a validated external graph.
fn observe_selection_sources(
    validated: &crate::schema_validation::ValidatedSchema<'_>,
    budget: &BudgetTracker,
    options: &crate::GenerationOptions,
    async_metadata_facts: Option<&crate::async_metadata::AsyncMetadata>,
    selection_overload_groups: &[crate::overload::ResolvedOverloadGroup],
) -> Result<(
    crate::selection::source::SourceInventory,
    Vec<crate::selection::enum_source_facts::EnumSourceFacts>,
)> {
    let mut meter = crate::selection::meter::SelectionMeter::new(budget, ResourcePhase::Validation);
    let mut inventory =
        crate::selection::source::SourceInventory::from_validated_metered(validated, &mut meter)
            .map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
    inventory
        .add_overload_groups(selection_overload_groups, options.overloads(), &mut meter)
        .map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
    inventory
        .add_async_metadata(
            async_metadata_facts,
            validated.schema(),
            options.async_adapters(),
            options.enum_alias_identity(),
            &mut meter,
        )
        .map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
    let enum_sources =
        crate::selection::enum_source_facts::EnumSourceFacts::from_validated(validated, budget)?;
    Ok((inventory, enum_sources))
}

/// Live emission replays the overload groups normalization recovered from Python.
fn with_live_overload_groups(
    policy: EmissionPolicy,
    source_kind: SourceKind,
    normalized: &crate::normalized::Normalized,
) -> EmissionPolicy {
    if source_kind == SourceKind::Live && policy.generation_options().overloads() {
        let groups = normalized
            .graph()
            .annotations()
            .overload_emission_groups()
            .to_vec();
        if !groups.is_empty() {
            return policy.with_overload_groups(crate::overload::OverloadEmissionMap { groups });
        }
    }
    policy
}

/// Check normalized structure, including enum-value members, against the budget.
fn check_normalized_resources(
    normalized: &crate::normalized::Normalized,
    enum_value_entries: &EnumValueEntries,
    budget: &BudgetTracker,
) -> Result<()> {
    let mut resources = normalized.graph().resources();
    let enum_value_nodes = enum_value_entries
        .values()
        .try_fold(0usize, |total, entry| {
            total.checked_add(entry.members.len())
        })
        .ok_or_else(|| PyBindgenError::CodegenError("enum value member count overflow".into()))?;
    resources.model_nodes = resources
        .model_nodes
        .checked_add(enum_value_nodes)
        .ok_or_else(|| {
            PyBindgenError::CodegenError("enum value model node count overflow".into())
        })?;
    budget.check_structure(ResourcePhase::Normalization, resources)?;
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)
}

fn emit_normalized(
    normalized: &crate::normalized::Normalized,
    live_import_prefixes: Option<crate::planning::ImportPrefixes>,
    policy: &EmissionPolicy,
    budget: &BudgetTracker,
    validation_lowering_passes: usize,
) -> Result<crate::emission::EmittedBindings> {
    crate::emission::emit(normalized, live_import_prefixes, policy, budget).and_then(
        |mut emitted| {
            budget.checkpoint_wall(ResourcePhase::Emission)?;
            budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)?;
            emitted.validation_lowering_passes = validation_lowering_passes;
            emitted.normalization_passes = 1;
            Ok(emitted)
        },
    )
}

/// Keep the selected per-origin facts of a strict-completeness failure for recovery.
fn strict_completeness_recovery(
    emitted: crate::emission::EmittedBindings,
    message: &str,
) -> GeneratedArtifactFailure {
    let mut report = emitted.generated.report;
    report.outputs.clear();
    report.push_error("strict_completeness_failed", None, message.to_owned());
    GeneratedArtifactFailure {
        error: PyBindgenError::CodegenError(message.to_owned()),
        report: Box::new(report),
    }
}

fn failure_kind(error: &PyBindgenError, failures: &TerminalFailures) -> &'static str {
    failures.precision.as_ref().map_or_else(
        || {
            failures.analysis.as_ref().map_or_else(
                || match error {
                    PyBindgenError::ResourceLimitExceeded(_) => "resource_limit_exceeded",
                    PyBindgenError::ResourceMeasurementUnavailable(_) => {
                        "resource_measurement_unavailable"
                    }
                    _ => "generation_failed",
                },
                crate::analysis::AnalysisOutputFailure::code,
            )
        },
        crate::analysis::PrecisionFailure::code,
    )
}

#[cfg(test)]
mod metadata_resource_tests {
    use super::metadata_model_node_total;
    use crate::PyBindgenError;

    fn merged_overflow() -> crate::Result<usize> {
        Err(PyBindgenError::CodegenError(
            "merged overload metadata model node count overflow".into(),
        ))
    }

    fn message(result: crate::Result<usize>) -> String {
        match result {
            Err(PyBindgenError::CodegenError(message)) => message,
            other => panic!("expected a codegen error, got {other:?}"),
        }
    }

    #[test]
    fn metadata_node_total_sums_every_contribution() {
        assert_eq!(metadata_model_node_total(1, Some(2), Ok(0), 4).unwrap(), 7);
        assert_eq!(metadata_model_node_total(1, Some(2), Ok(8), 4).unwrap(), 15);
    }

    #[test]
    fn metadata_node_total_reports_each_overflow() {
        let total = "external metadata model node count overflow";
        let merged = "merged overload metadata model node count overflow";
        assert_eq!(message(metadata_model_node_total(0, None, Ok(0), 0)), total);
        assert_eq!(
            message(metadata_model_node_total(0, Some(0), merged_overflow(), 0)),
            merged
        );
        assert_eq!(
            message(metadata_model_node_total(0, None, merged_overflow(), 0)),
            total
        );
        assert_eq!(
            message(metadata_model_node_total(0, Some(usize::MAX), Ok(1), 0)),
            total
        );
        assert_eq!(
            message(metadata_model_node_total(0, Some(usize::MAX), Ok(0), 1)),
            total
        );
        assert_eq!(
            message(metadata_model_node_total(1, Some(usize::MAX), Ok(0), 0)),
            total
        );
        assert_eq!(
            metadata_model_node_total(0, Some(usize::MAX), Ok(0), 0).unwrap(),
            usize::MAX
        );
    }
}
