use super::{Codegen, GenerationOptions, SourceMode};
use crate::annotation::{AnnotationFacts, ClassAnnotationIssue};
use crate::capture::CaptureOptions;
#[cfg(test)]
use crate::emission::EmittedBindings;
#[cfg(test)]
use crate::emission::{EmissionPolicy, TokenStreamMetadata};
use crate::external_ir::ExternalIrState;
use crate::live_enum_values::{EnumValueLimit, LiveEnumValuesResult};
use crate::live_operation::LivePolicy;
#[cfg(feature = "stubs")]
use crate::report::DomainDiagnostic;
use crate::schema::{ModuleIr, SchemaIr};
#[cfg(test)]
use crate::selection::ReferencedTypes;
use crate::selection::SelectionOptions;
use crate::source::ExternalIrSourceContext;
use crate::syntax::{Module, Path};
use crate::{
    Config, GenerationBudget, PyBindgenError, Result, SchemaSource, enum_metadata, live_operation,
};
use pyo3::prelude::{Bound, PyModule, Python};
use rustc_hash::FxHashSet as HashSet;
use std::any;
use std::sync::Arc;

impl Codegen {
    fn select_source_mode(&mut self, requested: SourceMode) -> Result<()> {
        if requested == SourceMode::Live && self.external_ir_metadata.is_some() {
            return Err(PyBindgenError::CodegenError(
                "external IR metadata cannot be combined with live Python acquisition".into(),
            ));
        }
        match self.source_mode {
            SourceMode::Unset => {
                self.source_mode = requested;
                if requested == SourceMode::Live {
                    self.live_registration_options = Some(self.generation_options.clone());
                }
                Ok(())
            }
            current if current == requested => Ok(()),
            _ => Err(PyBindgenError::CodegenError(
                "cannot mix live Python introspection and external IR in one Codegen; use separate Codegen instances"
                    .to_owned(),
            )),
        }
    }

    fn record_source_provenance(&mut self, provenance: impl Into<String>) {
        let provenance: String = provenance.into();
        if !self.source_provenance.contains(&provenance) {
            self.source_provenance.push(provenance);
        }
    }

    fn ensure_live_module_path_available(&self, module_path: &Path) -> Result<()> {
        fn contains(modules: &[Module], module_path: &Path) -> bool {
            modules.iter().any(|module| {
                &module.name == module_path || contains(&module.submodules, module_path)
            })
        }

        if contains(&self.modules, module_path) {
            Err(PyBindgenError::CodegenError(format!(
                "duplicate live module path '{module_path}'"
            )))
        } else {
            Ok(())
        }
    }

    pub(super) fn retain_live_enum_observations(
        &mut self,
        observations: Vec<(String, LiveEnumValuesResult)>,
    ) -> Result<()> {
        let mut member_count = self
            .enum_value_observations
            .values()
            .filter_map(|result| match result {
                LiveEnumValuesResult::Recognized { entry, .. } => Some(entry.members.len()),
                _ => None,
            })
            .sum::<usize>();
        for (path, result) in observations {
            if let LiveEnumValuesResult::OverLimit {
                limit: EnumValueLimit::MemberCount,
                observed,
                maximum,
            } = &result
            {
                return Err(PyBindgenError::CodegenError(format!(
                    "live enum value member count {observed} exceeds the total acquisition limit {maximum}"
                )));
            }
            if let LiveEnumValuesResult::Recognized { entry, .. } = &result {
                member_count = member_count
                    .checked_add(entry.members.len())
                    .ok_or_else(|| {
                        PyBindgenError::CodegenError("live enum member count overflow".into())
                    })?;
                if member_count > enum_metadata::MAX_MEMBERS {
                    return Err(PyBindgenError::CodegenError(format!(
                        "live enum member count {member_count} exceeds the total acquisition limit {}",
                        enum_metadata::MAX_MEMBERS
                    )));
                }
                self.enum_value_entries
                    .insert(entry.path.clone(), entry.clone());
            }
            self.enum_value_observations.insert(path, result);
        }
        Ok(())
    }

    pub(super) fn ensure_live_module_tree_available(&self, module: &Module) -> Result<()> {
        fn check(codegen: &Codegen, module: &Module, seen: &mut HashSet<Path>) -> Result<()> {
            if !seen.insert(module.name.clone()) {
                return Err(PyBindgenError::CodegenError(format!(
                    "duplicate live module path '{}'",
                    module.name
                )));
            }
            codegen.ensure_live_module_path_available(&module.name)?;
            for submodule in &module.submodules {
                check(codegen, submodule, seen)?;
            }
            Ok(())
        }

        check(self, module, &mut HashSet::default())
    }

    fn add_live_module(mut self, parsed: Module) -> Result<Self> {
        self.ensure_live_module_tree_available(&parsed)?;
        tracing::debug!(
            source = "live",
            module = %parsed.name,
            submodules = parsed.submodules.len(),
            "binding source registered"
        );
        self.modules.push(parsed);
        Ok(self)
    }

    pub(super) fn sanitize_ambiguous_live_hierarchies(
        modules: &mut [Module],
        facts: &mut AnnotationFacts,
    ) {
        fn apply(
            modules: &mut [Module],
            ambiguous: &rustc_hash::FxHashSet<Path>,
            facts: &mut AnnotationFacts,
        ) {
            for module in modules {
                for class in &mut module.classes {
                    if class.sanitize_ambiguous_live_paths(ambiguous) && facts.capture().is_some() {
                        facts.class_annotation_failure(
                            class.name.to_py(),
                            class.name.to_py(),
                            ClassAnnotationIssue::HierarchyUnavailable,
                        );
                    }
                }
                apply(&mut module.submodules, ambiguous, facts);
            }
        }
        let ambiguous = facts
            .ambiguous_live_paths()
            .iter()
            .cloned()
            .collect::<rustc_hash::FxHashSet<_>>();
        if ambiguous.is_empty() {
            facts.clear_live_class_identities();
            return;
        }
        apply(modules, &ambiguous, facts);
        facts.sanitize_ambiguous_live_sidecars();
        facts.clear_live_class_identities();
    }

    /// Create a new `Codegen` engine with the given configuration.
    #[must_use]
    pub fn new(cfg: Config) -> Self {
        Self {
            cfg,
            ..Default::default()
        }
    }

    /// Select operation resource limits independently from generation configuration.
    #[must_use]
    pub fn with_budget(mut self, budget: GenerationBudget) -> Self {
        self.budget = budget;
        self
    }

    /// Attach metadata associated with the complete external schema before registering it.
    #[doc(hidden)]
    pub fn with_external_ir_metadata(
        mut self,
        metadata: crate::ExternalIrMetadata,
    ) -> Result<Self> {
        if self.source_mode != SourceMode::Unset || self.external_ir_state.is_some() {
            return Err(PyBindgenError::CodegenError(
                "external IR metadata must be attached before source registration".into(),
            ));
        }
        if self.external_ir_metadata.is_some() {
            return Err(PyBindgenError::CodegenError(
                "external IR metadata is already attached".into(),
            ));
        }
        self.external_ir_metadata = Some(metadata);
        Ok(self)
    }

    /// Select additive emission policy without repeating source acquisition.
    #[must_use]
    pub fn with_generation_options(mut self, options: GenerationOptions) -> Self {
        if self.source_mode == SourceMode::Live {
            let registered = self
                .live_registration_options
                .as_ref()
                .unwrap_or(&self.generation_options);
            self.late_explicit_none = options.explicit_none && !registered.explicit_none;
            self.late_typed_numpy =
                cfg!(feature = "numpy") && options.typed_numpy && !registered.typed_numpy;
            self.late_literal_unions = options.literal_unions && !registered.literal_unions;
            self.late_overloads = options.overloads && !registered.overloads;
            self.late_async_adapters = options.async_adapters && !registered.async_adapters;
            self.annotation_facts
                .set_async_normalization(options.async_adapters);
            self.annotation_facts
                .set_enum_alias_identity(options.enum_alias_identity);
            self.late_enum_alias_identity =
                options.enum_alias_identity && !registered.enum_alias_identity;
            self.late_flag_enum_values = options.flag_enum_values && !registered.flag_enum_values;
            self.late_open_enum_values = options.open_enum_values && !registered.open_enum_values;
            self.late_nested_classes |= options.nested_classes != registered.nested_classes;
        } else if self.source_mode == SourceMode::Unset {
            self.annotation_facts
                .set_typed_numpy_normalization(cfg!(feature = "numpy") && options.typed_numpy);
            self.annotation_facts
                .set_literal_union_normalization(options.literal_unions);
            self.annotation_facts
                .set_overload_normalization(options.overloads);
            self.annotation_facts
                .set_async_normalization(options.async_adapters);
            self.annotation_facts
                .set_enum_alias_identity(options.enum_alias_identity);
            self.annotation_facts
                .set_nested_classes_enabled(options.nested_classes);
        }
        self.generation_options = options;
        self
    }

    /// Enable trusted live capture before registering any source.
    ///
    /// This adds ownership/overload observations during the ordinary acquisition
    /// pass. A late call fails instead of repeating Python inspection. Strict
    /// capture is the default; use explicit partial policy to retain a valid subset
    /// with known losses. Existing generation terminals remain available.
    ///
    /// # Errors
    ///
    /// Fails if called after source registration.
    pub fn with_capture(mut self, options: CaptureOptions) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "with_capture must precede source registration".into(),
            ));
        }
        self.annotation_facts.enable_capture();
        self.capture_options = Some(options);
        Ok(self)
    }

    pub(super) fn validate_generation_option_timing(&self) -> Result<()> {
        if self.late_explicit_none {
            return Err(PyBindgenError::CodegenError(
                "explicit None observations must be enabled before source registration".into(),
            ));
        }
        if self.late_typed_numpy {
            return Err(PyBindgenError::CodegenError(
                "typed NumPy observations must be enabled before source registration".into(),
            ));
        }
        if self.late_literal_unions {
            return Err(PyBindgenError::CodegenError(
                "literal union observations must be enabled before source registration".into(),
            ));
        }
        if self.late_overloads {
            return Err(PyBindgenError::CodegenError(
                "overload inspection must be enabled before source registration".into(),
            ));
        }
        if self.late_async_adapters {
            return Err(PyBindgenError::CodegenError(
                "async adapter observations must be enabled before source registration".into(),
            ));
        }
        if self.late_enum_alias_identity {
            return Err(PyBindgenError::CodegenError(
                "enum alias identity observations must be enabled before source registration"
                    .into(),
            ));
        }
        if self.late_flag_enum_values || self.late_open_enum_values {
            return Err(PyBindgenError::CodegenError(
                "live enum value observations must be enabled before source registration".into(),
            ));
        }
        if self.late_nested_classes {
            return Err(PyBindgenError::CodegenError(
                "nested classes must be enabled before source registration".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn nested_classes_active(&self) -> bool {
        self.generation_options.nested_classes()
            || (self.source_mode == SourceMode::Live
                && self.annotation_facts.nested_classes_enabled())
    }

    /// Opt into analysis ownership acquisition before registering any source.
    ///
    /// Required for live analysis when inherited-member deduplication is disabled.
    /// That legacy acquisition route otherwise skips ownership inspection. This option
    /// uses the existing hierarchy reader without changing the generated class model.
    /// Default adaptive live acquisition already observes owners; external IR needs no
    /// additional acquisition. A late call fails instead of silently repeating Python.
    ///
    /// # Errors
    ///
    /// Fails if called after source registration.
    pub fn with_analysis(mut self) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "with_analysis must precede source registration".into(),
            ));
        }
        self.annotation_facts.enable_ownership();
        Ok(self)
    }

    /// Select exact Python symbol roots before registering any source.
    ///
    /// Live input still executes trusted Python during ordinary acquisition. This
    /// option retains ownership facts in that pass; late activation fails instead
    /// of repeating inspection. External IR remains execution-free. All generation
    /// terminals honor selection; the semantic terminal also returns its manifest.
    ///
    /// # Errors
    ///
    /// Fails if called after source registration.
    pub fn with_selection(mut self, options: SelectionOptions) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "with_selection must precede source registration".into(),
            ));
        }
        self.annotation_facts.enable_selection();
        self.selection_request = Some(Arc::new(options.into()));
        Ok(self)
    }

    /// Compatibility shorthand for private source fixtures.
    #[cfg(test)]
    pub(crate) fn with_live_selection(
        self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
    ) -> Result<Self> {
        self.with_selection(
            SelectionOptions::new(roots.iter().copied()).with_referenced_types(referenced_types),
        )
    }

    #[cfg(test)]
    pub(crate) fn generate_selected_fixture(self) -> Result<EmittedBindings> {
        self.generate_with_report_unemitted_policy(
            EmissionPolicy::new(TokenStreamMetadata::Omitted),
            None,
            None,
            None,
            true,
        )
    }

    /// Snapshot stdlib identities used by live introspection.
    ///
    /// [`Self::module_name`] and [`Self::module_from_str`] call this automatically
    /// before importing or executing target code. Call it explicitly before executing
    /// a module which mutates public attributes of `inspect`, `functools`,
    /// `_functools`, `enum`, `typing`, `dataclasses`, `types`, `pkgutil`,
    /// `annotationlib`, or `builtins`, then pass that live module to
    /// [`Self::module`]. First use validates stable stdlib anchor provenance before any
    /// identities become the restoration baseline; an already-replaced anchor is rejected and
    /// leaves the runtime unprimed.
    ///
    /// # Errors
    ///
    /// Returns an error if the interpreter is incompatible or required standard-library
    /// sentinels cannot be validated.
    pub fn prime_live_runtime(py: Python<'_>) -> Result<()> {
        live_operation::prime(py)
    }

    /// Add a caller-created Python module to the generation input.
    ///
    /// Call [`Self::prime_live_runtime`] before importing or executing the target module. This
    /// method rejects an unprimed interpreter, and priming itself rejects replaced stdlib anchors,
    /// so target mutations cannot silently become the sentinel baseline.
    ///
    /// # Errors
    ///
    /// Fails if source modes conflict, the runtime is unprimed, the path is duplicated, or live
    /// inspection/acquisition fails.
    pub fn module(mut self, module: &Bound<'_, PyModule>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        self.record_source_provenance("live:preloaded_module");
        let policy = LivePolicy::from_config(&self.cfg);
        live_operation::with_preloaded(module, policy, |_| {
            let mut observations = Vec::new();
            let mut remaining_members =
                enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
            let parsed = live_operation::LiveSession::inspect_module_with_enum_values(
                &self.cfg,
                module,
                None,
                &mut self.annotation_facts,
                &self.generation_options,
                &mut observations,
                &mut remaining_members,
            )?;
            self.enum_value_members_acquired =
                enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
            self.retain_live_enum_observations(observations)?;
            self.add_live_module(parsed)
        })
    }

    /// Add a Python module by its name to the list of modules for which to generate bindings.
    ///
    /// # Errors
    ///
    /// Fails if source modes conflict, the name is invalid or duplicate, or import/inspection fails.
    pub fn module_name(mut self, module_name: &str) -> Result<Self> {
        let span = tracing::info_span!(
            "pyo3_bindgen.source.load",
            source = "live",
            module = module_name,
        );
        let _entered = span.enter();
        self.select_source_mode(SourceMode::Live)?;
        self.record_source_provenance("live:module_import");
        let expected_path = Path::from_live_module(module_name)?;
        self.ensure_live_module_path_available(&expected_path)?;
        let policy = LivePolicy::from_config(&self.cfg);
        live_operation::with_session(policy, |session| {
            // Python may expose an imported module through an alias whose requested path
            // differs from `module.__name__` (for example, `os.path` -> `posixpath`).
            let mut observations = Vec::new();
            let mut remaining_members =
                enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
            let parsed = session.import_module_with_enum_values(
                &self.cfg,
                &expected_path,
                &mut self.annotation_facts,
                &self.generation_options,
                &mut observations,
                &mut remaining_members,
            )?;
            self.enum_value_members_acquired =
                enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
            self.retain_live_enum_observations(observations)?;
            self.add_live_module(parsed)
        })
    }

    /// Add a Python module from its source code and name to the list of modules for which to generate bindings.
    ///
    /// # Note
    ///
    /// When including a module in this way, the Python source code must be available also during runtime for
    /// the underlying Python interpreter.
    ///
    /// For convenience, you can call `module_name::pyo3_embed_python_source_code()` that is automatically
    /// generated in the Rust bindings. This function must be called before attempting to use any functions
    /// of classes from the module.
    ///
    /// # Errors
    ///
    /// Fails if source modes conflict, the name is invalid or duplicate, or execution/inspection fails.
    pub fn module_from_str(mut self, source_code: &str, module_name: &str) -> Result<Self> {
        let span = tracing::info_span!(
            "pyo3_bindgen.source.load",
            source = "embedded_python",
            module = module_name,
            source_bytes = source_code.len(),
        );
        let _entered = span.enter();
        self.select_source_mode(SourceMode::Live)?;
        self.record_source_provenance("live:embedded_source");
        let expected_path = Path::from_live_module(module_name)?;
        self.ensure_live_module_path_available(&expected_path)?;
        let canonical_name = expected_path.to_py();
        let policy = LivePolicy::from_config(&self.cfg);
        let mut codegen = live_operation::with_session(policy, |session| {
            let mut observations = Vec::new();
            let mut remaining_members =
                enum_metadata::MAX_MEMBERS.saturating_sub(self.enum_value_members_acquired);
            let parsed = session.execute_module_with_enum_values(
                &self.cfg,
                source_code,
                &expected_path,
                &mut self.annotation_facts,
                &self.generation_options,
                &mut observations,
                &mut remaining_members,
            )?;
            self.enum_value_members_acquired =
                enum_metadata::MAX_MEMBERS.saturating_sub(remaining_members);
            self.retain_live_enum_observations(observations)?;
            self.add_live_module(parsed)
        })?;
        codegen
            .embedded_source_code
            .insert(canonical_name, source_code.to_owned());
        Ok(codegen)
    }

    /// Add multiple caller-created Python modules.
    ///
    /// As with [`Self::module`], prime the runtime before importing or executing any target.
    ///
    /// # Errors
    ///
    /// Returns errors from [`Self::module`] or when live sources conflict with external IR.
    pub fn modules<'py>(mut self, modules: impl AsRef<[Bound<'py, PyModule>]>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        let modules = modules.as_ref();
        self.modules.reserve(modules.len());
        for module in modules {
            self = self.module(module)?;
        }
        Ok(self)
    }

    /// Add multiple Python modules by their names to the list of modules for which to generate bindings.
    ///
    /// # Errors
    ///
    /// Returns errors from [`Self::module_name`] or when live sources conflict with external IR.
    pub fn module_names<'a>(mut self, module_names: impl AsRef<[&'a str]>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        let module_names = module_names.as_ref();
        self.modules.reserve(module_names.len());
        for module_name in module_names {
            self = self.module_name(module_name)?;
        }
        Ok(self)
    }

    /// Add all modules from a pre-built external schema ([`SchemaIr`]) to the list
    /// of modules for which to generate bindings, **without** any live Python
    /// introspection.
    ///
    /// The caller-supplied module order is preserved verbatim. This path performs no
    /// Python interpreter initialization, attachment, import, or introspection. Raw schemas are
    /// accumulated here; schema validation and lowering occur once at [`Self::generate`] or
    /// [`Self::build`]. The engine crate itself still uses `PyO3` types and build configuration.
    ///
    /// # Errors
    ///
    /// Fails if live sources conflict with external IR or bounded snapshot context is combined
    /// with incremental registration. Schema validation occurs during generation.
    pub fn modules_from_ir(self, schema: SchemaIr) -> Result<Self> {
        self.register_external_ir(schema, None)
    }

    /// Register a statically acquired stub result while retaining its producer completeness,
    /// source identities, and diagnostics in ordinary generation provenance.
    ///
    /// # Errors
    ///
    /// Returns errors from [`Self::modules_from_ir`] or if stub overload facts conflict with
    /// attached metadata.
    #[cfg(feature = "stubs")]
    pub fn modules_from_stub(self, output: crate::StubOutput) -> Result<Self> {
        let (schema, diagnostics, complete, sources, overloads) = output.into_codegen_parts();
        let mut codegen = self.modules_from_ir(schema)?;
        if !overloads.is_empty() {
            if codegen.stub_overloads.is_some() || codegen.external_ir_metadata.is_some() {
                return Err(PyBindgenError::CodegenError(
                    "static stub overload facts conflict with already attached overload metadata"
                        .into(),
                ));
            }
            codegen.stub_overloads = Some(overloads);
        }
        codegen.record_source_provenance("static_stub:producer");
        for source in sources {
            codegen.record_source_provenance(format!(
                "static_stub:{}:sha256:{}:bytes:{}",
                source.path(),
                source.sha256(),
                source.bytes(),
            ));
        }
        for diagnostic in diagnostics {
            let location = match (diagnostic.line(), diagnostic.column()) {
                (Some(line), Some(column)) => format!(" at {line}:{column}"),
                _ => String::new(),
            };
            let path = diagnostic.path().unwrap_or("static_stub");
            codegen
                .dependency_diagnostics
                .push(DomainDiagnostic::warning(
                    diagnostic.code().to_owned(),
                    path,
                    format!("{}{}", diagnostic.message(), location),
                ));
        }
        if !complete {
            codegen.dependency_diagnostics.push(DomainDiagnostic::warning(
                "stub_source_incomplete",
                "pyo3_bindgen.stub",
                "static stub producer reported an incomplete source representation; generation of the supplied IR remains separate",
            ));
        }
        Ok(codegen)
    }

    /// Register external IR together with exact bounded transport facts.
    ///
    /// This adapter-facing entry point preserves the public [`SchemaIr`] identity while allowing
    /// byte-addressed callers such as the CLI to carry acquisition identity and limits through
    /// normalization and report assembly.
    ///
    /// # Errors
    ///
    /// Fails if live sources conflict with external IR or bounded snapshot context is combined
    /// with incremental registration.
    #[doc(hidden)]
    pub fn modules_from_ir_with_source_context(
        self,
        schema: SchemaIr,
        context: ExternalIrSourceContext,
    ) -> Result<Self> {
        let span = tracing::info_span!(
            "pyo3_bindgen.source.acquire",
            adapter = "bounded_external_ir",
        );
        let _entered = span.enter();
        self.register_external_ir(schema, Some(context))
    }

    fn register_external_ir(
        mut self,
        schema: SchemaIr,
        context: Option<ExternalIrSourceContext>,
    ) -> Result<Self> {
        let incoming_modules = schema.modules.len();
        let span = tracing::info_span!(
            "pyo3_bindgen.source.load",
            source = "external_ir",
            incoming_modules,
        );
        let _entered = span.enter();
        let extends_existing = self.external_ir_state.is_some();
        // Own raw input in the iterative-drop guard before any registration rejection.
        let state = ExternalIrState::register(self.external_ir_state.take(), schema);
        self.select_source_mode(SourceMode::ExternalIr)?;
        if extends_existing && (self.external_ir_source_context.is_some() || context.is_some()) {
            return Err(PyBindgenError::CodegenError(
                "a bounded external-IR source context describes one complete schema snapshot and cannot be combined with incremental IR registration"
                    .to_owned(),
            ));
        }
        self.record_source_provenance("external_ir:materialized_schema");
        if let Some(context) = &context {
            self.record_source_provenance(context.provenance());
        }
        let pending_modules = state.pending_module_count();
        let registrations = state.registration_count();
        self.external_ir_state = Some(state);
        if context.is_some() {
            self.external_ir_source_context = context;
        }
        tracing::debug!(
            source = "external_ir",
            pending_modules,
            registrations,
            "binding source registered"
        );
        Ok(self)
    }

    /// Add a single module from a pre-built external schema ([`crate::ModuleIr`]).
    ///
    /// # Errors
    ///
    /// Returns an error from [`Self::modules_from_ir`].
    pub fn module_from_ir(self, module_ir: ModuleIr) -> Result<Self> {
        self.modules_from_ir(SchemaIr {
            modules: vec![module_ir],
        })
    }

    /// Register an input adapter with `Codegen`.
    ///
    /// The built-in adapters are [`crate::LiveModules`] and [`SchemaIr`]. This generic
    /// entry point also accepts downstream adapters that acquire a schema or live module
    /// through another transport before delegating back to the engine. Because an arbitrary
    /// adapter does not declare its mode until [`crate::BindingSource::load`] returns, generic
    /// acquisition is accepted only while this `Codegen` has no registered source. Use the
    /// mode-specific registration methods for additional inputs of an established mode.
    ///
    /// # Errors
    ///
    /// Returns the adapter's acquisition or source-registration error.
    pub fn source<S: crate::BindingSource>(self, source: S) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "cannot mix or acquire an unclassified BindingSource after a Codegen source mode has been selected; use a fresh Codegen or a mode-specific registration method"
                    .to_owned(),
            ));
        }
        let loaded = {
            // Rust type names are not stable telemetry labels; the loaded mode is recorded
            // by the nested acquisition events.
            let span =
                tracing::info_span!("pyo3_bindgen.source.acquire", adapter = "binding_source");
            let _entered = span.enter();
            let loaded = source.load();
            match &loaded {
                Ok(SchemaSource::Live(names)) => tracing::debug!(
                    source = "live",
                    modules = names.len(),
                    "binding source acquired"
                ),
                Ok(SchemaSource::Ir(schema)) => tracing::debug!(
                    source = "external_ir",
                    modules = schema.modules.len(),
                    "binding source acquired"
                ),
                Err(error) => {
                    tracing::error!(
                        operation_id = "unavailable",
                        failure_kind = "source_acquisition",
                        "binding source acquisition failed"
                    );
                    tracing::debug!(error = %error, "binding source acquisition failure detail");
                }
            }
            loaded
        }?;
        let mut codegen = self.schema_source(loaded)?;
        codegen.record_source_provenance(format!("binding_source:{}", any::type_name::<S>()));
        Ok(codegen)
    }

    /// Add modules from either a live source (module names) or a pre-built external
    /// schema, via the compatibility [`SchemaSource`] discriminator.
    ///
    /// # Errors
    ///
    /// Returns an error from [`Self::module_names`] or [`Self::modules_from_ir`], depending on
    /// the source variant.
    pub fn schema_source(self, source: SchemaSource) -> Result<Self> {
        match source {
            SchemaSource::Live(names) => {
                let names = names.iter().map(String::as_str).collect::<Vec<_>>();
                self.module_names(names)
            }
            SchemaSource::Ir(schema) => self.modules_from_ir(schema),
        }
    }
}
