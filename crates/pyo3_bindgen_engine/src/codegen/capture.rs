use super::{Codegen, SourceMode};
use crate::capture::{self as ir_capture, CaptureFailure, CaptureOutput};
use crate::live_operation::LivePolicy;
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::syntax::capture;
use crate::{PyBindgenError, enum_metadata, live_operation, nested_metadata};

impl Codegen {
    /// Consume live input as bounded external IR with its capture manifest.
    ///
    /// Requires [`Self::with_capture`] before registration. Performs the selected
    /// dependency pass once, then projects retained data without Rust emission.
    /// Capture cannot be combined with semantic selection configured through
    /// [`Self::with_selection`].
    /// Imports/metadata callbacks execute trusted Python under the ordinary
    /// main-interpreter contract. Resource tracking starts here, after registration;
    /// callbacks are cooperative and cannot be preempted. No files are written.
    ///
    /// # Errors
    ///
    /// The error reports a source, configuration, acquisition, generation, or output failure.
    pub fn capture(mut self) -> Result<CaptureOutput, CaptureFailure> {
        let span = tracing::info_span!("pyo3_bindgen.capture");
        let _entered = span.enter();
        let result = (|| {
            if self.source_mode != SourceMode::Live {
                return Err(PyBindgenError::CodegenError(
                    "capture requires live source input".into(),
                )
                .into());
            }
            if self.selection_request.is_some() {
                return Err(PyBindgenError::CodegenError(
                    "capture does not support configured semantic selection".into(),
                )
                .into());
            }
            self.validate_generation_option_timing()?;
            let options = self.capture_options.take().ok_or_else(|| {
                PyBindgenError::CodegenError(
                    "capture observations must be enabled before registration".into(),
                )
            })?;
            let budget = BudgetTracker::new(self.budget);
            capture::check_input(
                &self.modules,
                &self.annotation_facts,
                &self.dependency_diagnostics,
                &budget,
            )?;
            budget.check_whole_resource(
                crate::ResourceKind::ModelNodes,
                ResourcePhase::Registration,
                options
                    .distributions()
                    .len()
                    .saturating_add(options.provenance().len())
                    .saturating_add(self.cfg.blocklist_names.len())
                    .saturating_add(self.cfg.enum_raw_fallback_paths.len()) as u128,
            )?;
            let policy = LivePolicy::from_config(&self.cfg);
            let (runtime, packages) = live_operation::with_session(policy, |session| {
                if self.cfg.generate_dependencies {
                    let mut observations = Vec::new();
                    let mut remaining_members =
                        enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
                    let acquired = session.discover_dependencies_with_enum_values(
                        &self.cfg,
                        &self.modules,
                        &mut self.annotation_facts,
                        &self.generation_options,
                        &mut observations,
                        &mut remaining_members,
                    )?;
                    self.enum_value_members_acquired =
                        enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
                    self.retain_live_enum_observations(observations)?;
                    self.modules.extend(acquired.modules);
                    self.dependency_diagnostics.extend(acquired.diagnostics);
                }
                capture::checkpoint(&budget)?;
                session.capture_environment(options.distributions(), &budget)
            })?;
            Self::sanitize_ambiguous_live_hierarchies(
                &mut self.modules,
                &mut self.annotation_facts,
            );
            let nested_owners = self
                .nested_classes_active()
                .then(|| {
                    nested_metadata::derive_live_owner_map(&self.modules).map_err(|error| {
                        PyBindgenError::CodegenError(format!(
                            "live nested class ownership is invalid: {error}"
                        ))
                    })
                })
                .transpose()?;
            let projection = capture::project_metered_with_nested(
                &self.modules,
                &self.annotation_facts,
                &self.cfg,
                &self.dependency_diagnostics,
                &budget,
                capture::ProjectionSettings {
                    typed_numpy: cfg!(feature = "numpy") && self.generation_options.typed_numpy(),
                    include_overloads: self.generation_options.overloads(),
                    enum_value_entries: &self.enum_value_entries,
                    enum_value_observations: &self.enum_value_observations,
                    flag_enum_values: self.generation_options.flag_enum_values(),
                    open_enum_values: self.generation_options.open_enum_values(),
                    enum_alias_identity: self.generation_options.enum_alias_identity(),
                    nested_owners: nested_owners.as_ref(),
                },
            )?;
            ir_capture::finish(
                projection,
                self.cfg,
                options,
                runtime,
                packages,
                &budget,
                &self.enum_value_entries,
            )
        })();
        match &result {
            Ok(output) => {
                let assessment = output.manifest().assessment();
                tracing::info!(
                    discovery_complete = assessment.discovery().complete(),
                    representation_complete = assessment.representation_complete(),
                    complete = assessment.complete(),
                    losses = assessment.losses().len(),
                    observations = assessment.discovery().observations().len(),
                    schema_sha256 = output.manifest().schema_sha256(),
                    raw_sha256 = output.raw_sha256(),
                    bytes = output.artifact().len(),
                    "capture completed"
                );
            }
            Err(failure) => tracing::warn!(code = failure.code(), "capture failed"),
        }
        result
    }
}
