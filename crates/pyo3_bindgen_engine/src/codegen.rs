use crate::{
    BindingSource, Config, GenerationBudget, PyBindgenError, Result, SchemaSource,
    emission::EmissionPolicy,
    normalized::{AcquisitionFacts, NormalizationInput, SourceKind, normalize},
    report::{DomainDiagnostic, GenerationReport, OutputMetadata},
    resource::{BudgetTracker, ResourcePhase, StructuralResources},
    schema::SchemaIr,
    syntax::{Module, Path},
};
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SourceMode {
    #[default]
    Unset,
    Live,
    ExternalIr,
}

impl SourceMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unset => "unset",
            Self::Live => "live",
            Self::ExternalIr => "external_ir",
        }
    }
}

/// Additive emission options, independent of the legacy [`Config`] struct.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GenerationOptions {
    call_builders: bool,
}

impl GenerationOptions {
    /// Preserve ordinary generation without additional call builders.
    pub const fn new() -> Self {
        Self {
            call_builders: false,
        }
    }

    /// Enable attachment-bound call builders which can omit Python defaults.
    ///
    /// Ordinary callable signatures remain available. Builder entries take required
    /// arguments; consuming setters supply optional/variadic arguments; `call` invokes
    /// the current Python callable. Unused setters omit arguments, while a supplied
    /// Optional `None` becomes Python `None`. Entry/setter conversions may execute
    /// Python and fail before dispatch. Builders retain owned Python handles and stay
    /// within the current attachment; they cannot move between threads.
    ///
    /// Positional-only values must form a contiguous supplied prefix. Nonempty `*args`
    /// require all preceding positional slots; ambiguous typed/raw keywords are rejected.
    /// Helper names gain deterministic numeric suffixes when ordinary names conflict.
    #[must_use]
    pub const fn with_call_builders(mut self, enabled: bool) -> Self {
        self.call_builders = enabled;
        self
    }

    /// Whether generation adds the optional call-builder surface.
    pub const fn call_builders(&self) -> bool {
        self.call_builders
    }

    pub(crate) fn identity(&self) -> Option<GenerationIdentity> {
        self.call_builders.then_some(GenerationIdentity {
            call_builders: true,
        })
    }
}

#[derive(serde::Serialize)]
pub(crate) struct GenerationIdentity {
    call_builders: bool,
}

/// Engine for automatic generation of Rust FFI bindings to Python modules.
///
/// # Examples
///
/// Here is a simple example of how to use the `Codegen` engine to generate
/// Rust FFI bindings for the full `os` and `sys` Python modules. With the
/// default configuration, all submodules, classes, functions, and parameters
/// will be recursively parsed and included in the generated bindings.
///
/// ```
/// # use pyo3_bindgen_engine::{Codegen, Config};
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     Codegen::new(Config::default())
///         .module_name("os")?
///         .module_name("sys")?
///         .generate()?;
///     Ok(())
/// }
/// ```
///
/// For more focused generation, paths to specific submodules can be provided.
/// In the following example, only the `entities` and `parser` submodules of the
/// `html` module will be included in the generated bindings alongside their
/// respective submodules, classes, functions, and parameters. No direct attributes
/// or submodules of the `html` top-level module will be included.
///
/// ```
/// # use pyo3_bindgen_engine::Codegen;
/// fn main() -> Result<(), Box<dyn std::error::Error>> {
///     Codegen::default()
///         .module_names(["html.entities", "html.parser"])?
///         .generate()?;
///     Ok(())
/// }
/// ```
#[derive(Debug, Default, Clone)]
pub struct Codegen {
    cfg: Config,
    generation_options: GenerationOptions,
    selection_request: Option<std::sync::Arc<crate::selection::Request>>,
    capture_options: Option<crate::capture::CaptureOptions>,
    budget: GenerationBudget,
    modules: Vec<Module>,
    /// Source observations remain separate from the serialized/equality/hash model.
    annotation_facts: crate::annotation::AnnotationFacts,
    /// Python source code included by [`Self::module_from_str()`] in the generated Rust bindings.
    embedded_source_code: HashMap<String, String>,
    /// A generation run has exactly one source adapter. Mixing live Python objects
    /// with external IR would apply one global import strategy to incompatible modules.
    source_mode: SourceMode,
    /// Raw external-IR state retained until terminal generation.
    external_ir_state: Option<crate::external_ir::ExternalIrState>,
    /// Exact bounded transport facts when an adapter can prove them.
    external_ir_source_context: Option<crate::source::ExternalIrSourceContext>,
    /// Discovery diagnostics are collected outside the parsed module tree so speculative
    /// live candidates can carry the same per-origin facts into their selected report.
    dependency_diagnostics: Vec<DomainDiagnostic>,
    /// Ordered, deduplicated acquisition chain retained by the private normalized source context.
    source_provenance: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GeneratedBindings {
    pub tokens: proc_macro2::TokenStream,
    pub report: GenerationReport,
}

/// Canonically formatted bindings and their structured generation report.
#[derive(Debug, Clone)]
pub struct GeneratedArtifact {
    pub artifact: crate::RustArtifact,
    pub report: GenerationReport,
    /// Deterministic whole-operation work accounting for scale evidence.
    pub work: GenerationWork,
}

/// Successful file delivery with its generation report and filesystem update kind.
#[derive(Debug, Clone)]
pub struct BuildUpdate {
    report: GenerationReport,
    update: crate::ArtifactUpdate,
}

impl BuildUpdate {
    /// Whether this build replaced the destination or retained equal bytes.
    pub const fn update(&self) -> crate::ArtifactUpdate {
        self.update
    }

    /// The ordinary version-1 generation report for the delivered bytes.
    pub const fn report(&self) -> &GenerationReport {
        &self.report
    }

    /// Take ownership of the ordinary generation report.
    pub fn into_report(self) -> GenerationReport {
        self.report
    }
}

/// A generation error together with the report context available at the failure boundary.
#[derive(Debug)]
pub struct GeneratedArtifactFailure {
    error: PyBindgenError,
    report: Box<GenerationReport>,
}

impl GeneratedArtifactFailure {
    fn new(error: PyBindgenError, operation_id: Option<String>) -> Self {
        let mut report = GenerationReport::empty();
        if let Some(operation_id) = operation_id {
            report.operation_id = Some(operation_id);
        }
        Self {
            error,
            report: Box::new(report),
        }
    }

    /// Return the underlying typed generation error.
    #[must_use]
    pub const fn error(&self) -> &PyBindgenError {
        &self.error
    }

    /// Return the failure report carrying any established operation identity.
    #[must_use]
    pub fn report(&self) -> &GenerationReport {
        self.report.as_ref()
    }

    /// Split the failure into its typed error and report context.
    #[must_use]
    pub fn into_parts(self) -> (PyBindgenError, GenerationReport) {
        (self.error, *self.report)
    }
}

impl std::fmt::Display for GeneratedArtifactFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for GeneratedArtifactFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// Deterministic terminal work performed by one generation operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct GenerationWork {
    /// Complete external graphs validated and lowered. Live generation records zero.
    pub validation_lowering_passes: usize,
    /// Complete candidate sets normalized.
    pub normalization_passes: usize,
    /// Full module-tree clones used to preserve adaptive candidates.
    pub module_tree_clones: usize,
    /// Canonical Rust artifacts rendered across all attempted candidates.
    pub canonical_renders: usize,
}

impl Codegen {
    fn select_source_mode(&mut self, requested: SourceMode) -> Result<()> {
        match self.source_mode {
            SourceMode::Unset => {
                self.source_mode = requested;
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
        let provenance = provenance.into();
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

    fn ensure_live_module_tree_available(&self, module: &Module) -> Result<()> {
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
        let actual_path = parsed.name.clone();
        self.ensure_live_module_path_available(&actual_path)?;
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

    /// Select additive emission policy without repeating source acquisition.
    #[must_use]
    pub fn with_generation_options(mut self, options: GenerationOptions) -> Self {
        self.generation_options = options;
        self
    }

    /// Enable trusted live capture before registering any source.
    ///
    /// This adds ownership/overload observations during the ordinary acquisition
    /// pass. A late call fails instead of repeating Python inspection. Strict
    /// capture is the default; use explicit partial policy to retain a valid subset
    /// with known losses. Existing generation terminals remain available.
    pub fn with_capture(mut self, options: crate::capture::CaptureOptions) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "with_capture must precede source registration".into(),
            ));
        }
        self.annotation_facts.enable_capture();
        self.capture_options = Some(options);
        Ok(self)
    }

    /// Consume live input as bounded external IR with its capture manifest.
    ///
    /// Requires [`Self::with_capture`] before registration. Performs the selected
    /// dependency pass once, then projects retained data without Rust emission.
    /// Imports/metadata callbacks execute trusted Python under the ordinary
    /// main-interpreter contract. Resource tracking starts here, after registration;
    /// callbacks are cooperative and cannot be preempted. No files are written.
    pub fn capture(
        mut self,
    ) -> std::result::Result<crate::capture::CaptureOutput, crate::capture::CaptureFailure> {
        let span = tracing::info_span!("pyo3_bindgen.capture");
        let _entered = span.enter();
        let result = (|| {
            if self.source_mode != SourceMode::Live {
                return Err(PyBindgenError::CodegenError(
                    "capture requires live source input".into(),
                )
                .into());
            }
            let options = self.capture_options.take().ok_or_else(|| {
                PyBindgenError::CodegenError(
                    "capture observations must be enabled before registration".into(),
                )
            })?;
            let budget = BudgetTracker::new(self.budget);
            crate::syntax::capture::check_input(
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
            let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
            let (runtime, packages) = crate::live_operation::with_session(policy, |session| {
                if self.cfg.generate_dependencies {
                    let acquired = session.discover_dependencies(
                        &self.cfg,
                        &self.modules,
                        &mut self.annotation_facts,
                    )?;
                    self.modules.extend(acquired.modules);
                    self.dependency_diagnostics.extend(acquired.diagnostics);
                }
                crate::syntax::capture::checkpoint(&budget)?;
                session.capture_environment(options.distributions(), &budget)
            })?;
            let projection = crate::syntax::capture::project_metered(
                &self.modules,
                &self.annotation_facts,
                &self.cfg,
                &self.dependency_diagnostics,
                &budget,
            )?;
            crate::capture::finish(projection, self.cfg, options, runtime, packages, &budget)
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

    /// Opt into analysis ownership acquisition before registering any source.
    ///
    /// Required for live analysis when inherited-member deduplication is disabled.
    /// That legacy acquisition route otherwise skips ownership inspection. This option
    /// uses the existing hierarchy reader without changing the generated class model.
    /// Default adaptive live acquisition already observes owners; external IR needs no
    /// additional acquisition. A late call fails instead of silently repeating Python.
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
    pub fn with_selection(mut self, options: crate::selection::SelectionOptions) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "with_selection must precede source registration".into(),
            ));
        }
        self.annotation_facts.enable_selection();
        self.selection_request = Some(std::sync::Arc::new(options.into_request()));
        Ok(self)
    }

    /// Compatibility shorthand for private source fixtures.
    #[cfg(test)]
    pub(crate) fn with_live_selection(
        self,
        roots: &[&str],
        referenced_types: crate::selection::ReferencedTypes,
    ) -> Result<Self> {
        self.with_selection(
            crate::selection::SelectionOptions::new(roots.iter().copied())
                .with_referenced_types(referenced_types),
        )
    }

    #[cfg(test)]
    pub(crate) fn generate_selected_fixture(self) -> Result<crate::emission::EmittedBindings> {
        self.generate_with_report_unemitted(EmissionPolicy::new(false), None)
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
    pub fn prime_live_runtime(py: Python<'_>) -> Result<()> {
        crate::live_operation::prime(py)
    }

    /// Add a caller-created Python module to the generation input.
    ///
    /// Call [`Self::prime_live_runtime`] before importing or executing the target module. This
    /// method rejects an unprimed interpreter, and priming itself rejects replaced stdlib anchors,
    /// so target mutations cannot silently become the sentinel baseline.
    pub fn module(mut self, module: &pyo3::Bound<pyo3::types::PyModule>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        self.record_source_provenance("live:preloaded_module");
        let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
        crate::live_operation::with_preloaded(module, policy, |session| {
            let parsed =
                session.inspect_module(&self.cfg, module, None, &mut self.annotation_facts)?;
            self.add_live_module(parsed)
        })
    }

    /// Add a Python module by its name to the list of modules for which to generate bindings.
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
        let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
        crate::live_operation::with_session(policy, |session| {
            // Python may expose an imported module through an alias whose requested path
            // differs from `module.__name__` (for example, `os.path` -> `posixpath`).
            let parsed =
                session.import_module(&self.cfg, &expected_path, &mut self.annotation_facts)?;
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
        let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
        let mut codegen = crate::live_operation::with_session(policy, |session| {
            let parsed = session.execute_module(
                &self.cfg,
                source_code,
                &expected_path,
                &mut self.annotation_facts,
            )?;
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
    pub fn modules<'py>(
        mut self,
        modules: impl AsRef<[pyo3::Bound<'py, pyo3::types::PyModule>]>,
    ) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        let modules = modules.as_ref();
        self.modules.reserve(modules.len());
        for module in modules {
            self = self.module(module)?;
        }
        Ok(self)
    }

    /// Add multiple Python modules by their names to the list of modules for which to generate bindings.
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
    /// [`Self::build`]. The engine crate itself still uses PyO3 types and build configuration.
    pub fn modules_from_ir(self, schema: SchemaIr) -> Result<Self> {
        self.register_external_ir(schema, None)
    }

    /// Register external IR together with exact bounded transport facts.
    ///
    /// This adapter-facing entry point preserves the public [`SchemaIr`] identity while allowing
    /// byte-addressed callers such as the CLI to carry acquisition identity and limits through
    /// normalization and report assembly.
    #[doc(hidden)]
    pub fn modules_from_ir_with_source_context(
        self,
        schema: SchemaIr,
        context: crate::source::ExternalIrSourceContext,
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
        context: Option<crate::source::ExternalIrSourceContext>,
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
        let state =
            crate::external_ir::ExternalIrState::register(self.external_ir_state.take(), schema);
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
    pub fn module_from_ir(self, module_ir: crate::schema::ModuleIr) -> Result<Self> {
        self.modules_from_ir(SchemaIr {
            modules: vec![module_ir],
        })
    }

    /// Register an input adapter at the binding-source seam.
    ///
    /// The built-in adapters are [`crate::LiveModules`] and [`SchemaIr`]. This generic
    /// entry point also accepts downstream adapters that acquire a schema or live module
    /// through another transport before delegating back to the engine. Because an arbitrary
    /// adapter does not declare its mode until [`BindingSource::load`] returns, generic
    /// acquisition is accepted only while this `Codegen` has no registered source. Use the
    /// mode-specific registration methods for additional inputs of an established mode.
    pub fn source<S: BindingSource>(self, source: S) -> Result<Self> {
        if self.source_mode != SourceMode::Unset {
            return Err(PyBindgenError::CodegenError(
                "cannot mix or acquire an unclassified BindingSource after a Codegen source mode has been selected; use a fresh Codegen or a mode-specific registration method"
                    .to_owned(),
            ));
        }
        let loaded = {
            let span = tracing::info_span!(
                "pyo3_bindgen.source.acquire",
                adapter = std::any::type_name::<S>(),
            );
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
        codegen.record_source_provenance(format!("binding_source:{}", std::any::type_name::<S>()));
        Ok(codegen)
    }

    /// Add modules from either a live source (module names) or a pre-built external
    /// schema, via the compatibility [`SchemaSource`] discriminator.
    pub fn schema_source(self, source: SchemaSource) -> Result<Self> {
        match source {
            SchemaSource::Live(names) => {
                let names = names.iter().map(String::as_str).collect::<Vec<_>>();
                self.module_names(names)
            }
            SchemaSource::Ir(schema) => self.modules_from_ir(schema),
        }
    }

    /// Generate the Rust FFI bindings for all modules added to the engine.
    pub fn generate(self) -> Result<proc_macro2::TokenStream> {
        // The report is dropped wholesale here (this is also the `import_python!` path),
        // so do not pay for the token-stream hash nobody will read.
        let policy = EmissionPolicy::new(false);
        Ok(self
            .generate_with_report_inner_tracking(policy, None)?
            .generated
            .tokens)
    }

    /// Generate the Rust FFI bindings and return a structured report describing the generated output.
    pub fn generate_with_report(self) -> Result<GeneratedBindings> {
        let policy = EmissionPolicy::new(true);
        Ok(self
            .generate_with_report_inner_tracking(policy, None)?
            .generated)
    }

    /// Generate one canonical artifact and its report without requiring callers to re-render the
    /// selected token candidate. The report's output list is empty until a caller delivers it.
    pub fn generate_artifact_with_report(self) -> Result<GeneratedArtifact> {
        self.generate_artifact_with_report_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate selected Rust and its bounded semantic manifest in memory.
    ///
    /// Requires [`Self::with_selection`] before source registration. Does not publish
    /// files. Missing/disabled roots and dependencies fail without a successful artifact.
    pub fn generate_artifact_with_selection(self) -> Result<crate::selection::SelectedArtifact> {
        self.generate_artifact_with_selection_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate a semantic result while retaining established operation correlation on failure.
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
            .generate_with_report_unemitted(EmissionPolicy::new(false), Some(&mut operation_id))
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

    /// Generate the semantic manifest and optional analysis from one selected emission.
    ///
    /// Requires selection before registration. Producer assessments remain separate from
    /// graph completeness. All serialization and precision checks precede returning this
    /// immutable bundle; no files are written.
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
        let mut policy = EmissionPolicy::new(false).with_semantic_producer(producer);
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
    pub fn generate_artifact_with_report_detailed(
        self,
    ) -> std::result::Result<GeneratedArtifact, GeneratedArtifactFailure> {
        let mut operation_id = None;
        let emitted = self
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(false),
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
    pub fn generate_artifact_with_analysis(self) -> Result<crate::analysis::AnalyzedArtifact> {
        self.generate_artifact_with_analysis_detailed()
            .map_err(|failure| failure.error)
    }

    /// Generate observed analysis while preserving the established correlation on failure.
    pub fn generate_artifact_with_analysis_detailed(
        self,
    ) -> std::result::Result<crate::analysis::AnalyzedArtifact, GeneratedArtifactFailure> {
        let mut operation_id = None;
        let emitted = self
            .generate_with_report_inner_tracking(
                EmissionPolicy::new(false).with_analysis(),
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
                EmissionPolicy::new(false).with_precision(precision),
                Some(&mut operation_id),
                Some(&mut precision_failure),
                None,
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
                EmissionPolicy::new(false).with_analysis_output(options),
                Some(&mut operation_id),
                Some(&mut precision_failure),
                Some(&mut analysis_failure),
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

    fn generate_with_report_inner_tracking(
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
    fn generate_with_report_unemitted(
        self,
        policy: EmissionPolicy,
        operation_id_out: Option<&mut Option<String>>,
    ) -> Result<crate::emission::EmittedBindings> {
        self.generate_with_report_unemitted_policy(policy, operation_id_out, None, None)
    }

    // Keep typed precision failures out of the established public error enum. Both
    // terminal APIs still share selection, metering and completion-event ordering.
    fn generate_with_report_unemitted_policy(
        mut self,
        policy: EmissionPolicy,
        operation_id_out: Option<&mut Option<String>>,
        precision_failure_out: Option<&mut Option<crate::analysis::PrecisionFailure>>,
        analysis_failure_out: Option<&mut Option<crate::analysis::AnalysisOutputFailure>>,
    ) -> Result<crate::emission::EmittedBindings> {
        let policy = policy.with_generation_options(self.generation_options.clone());
        let policy = if let Some(selection) = &self.selection_request {
            policy.with_selection(selection.clone())
        } else {
            policy
        };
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
                budget.check_structure(ResourcePhase::Validation, state.resources()?)?;
                budget.checkpoint_wall(ResourcePhase::Validation)?;
                budget.checkpoint_peak_rss_delta(ResourcePhase::Validation)?;
                let finish = if self.selection_request.is_some() {
                    let (finish, (inventory, enum_sources)) = state.finish_observed_fallible(
                        &self.cfg,
                        true,
                        |validated| {
                            let mut meter = crate::selection::meter::SelectionMeter::new(
                                &budget, ResourcePhase::Validation,
                            );
                            let inventory = crate::selection::source::SourceInventory::from_validated_metered(
                                validated, &mut meter,
                            ).map_err(crate::selection::meter::SelectionResourceError::into_generation)?;
                            let enum_sources = crate::selection::enum_facts::EnumSourceFacts::from_validated(validated, &budget)?;
                            Ok((inventory, enum_sources))
                        },
                    )?;
                    selection_inventory = Some(inventory);
                    selection_enum_sources = enum_sources;
                    finish
                } else {
                    state.finish(&self.cfg)?
                };
                validation_lowering_passes += finish.validation_lowering_passes;
                tracing::debug!(
                    pending_modules,
                    modules = finish.modules.len(),
                    registrations = finish.registration_count,
                    validation_lowering_passes = finish.validation_lowering_passes,
                    "external IR graph validated and lowered"
                );
                self.modules = finish.modules;
                self.annotation_facts = finish.annotations;
                budget.checkpoint_wall(ResourcePhase::Lowering)?;
                budget.checkpoint_peak_rss_delta(ResourcePhase::Lowering)?;
            }
        }

        if self.modules.is_empty() {
            let error = PyBindgenError::CodegenError(
                "There are no modules for which to generate bindings".to_string(),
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
        self.modules.iter_mut().for_each(|module| {
            if let Some(source_code) = self.embedded_source_code.get(&module.name.to_py()) {
                module.source_code = Some(source_code.clone());
            }
        });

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
                            let acquired = session.discover_dependencies(
                                &config,
                                &modules,
                                &mut self.annotation_facts,
                            )?;
                            modules.extend(acquired.modules);
                            self.dependency_diagnostics.extend(acquired.diagnostics);
                        }
                        session.generation_context(&config, &modules)
                    })?;
                let (parents, prefixes) = context.into_parts();
                (parents, Some(prefixes), metadata)
            }
        };
        budget.checkpoint_wall(ResourcePhase::Registration)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Registration)?;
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
            normalize(input, &budget)?
        };
        let selected_operation_id = self
            .selection_request
            .as_ref()
            .map(|request| {
                crate::operation::OperationId::for_graph_with_selection(
                    normalized.primary().graph(),
                    &config,
                    policy.precision().map(|value| value.as_ref()),
                    policy.generation_options(),
                    request,
                    &budget,
                )
            })
            .transpose()?;
        let operation_id = if let Some(selected) = selected_operation_id {
            selected
        } else if policy.analysis() || policy.generation_options().call_builders() {
            crate::operation::OperationId::for_graph_with_analysis(
                normalized.primary().graph(),
                &config,
                policy.precision().map(|value| value.as_ref()),
                policy.generation_options(),
                &budget,
            )?
        } else {
            crate::operation::OperationId::for_graph(normalized.primary().graph(), &config)?
        };
        if let Some(operation_id_out) = operation_id_out {
            *operation_id_out = Some(operation_id.as_str().to_owned());
        }
        span.record("operation_id", operation_id.as_str());
        let mut resources = normalized.primary().graph().resources()?;
        if let Some(flat) = normalized.flat() {
            let flat = flat.graph().resources()?;
            resources = StructuralResources {
                definitions: resources.definitions.max(flat.definitions),
                recursion_depth: resources.recursion_depth.max(flat.recursion_depth),
                model_nodes: resources.model_nodes.max(flat.model_nodes),
            };
        }
        budget.check_structure(ResourcePhase::Normalization, resources)?;
        budget.checkpoint_wall(ResourcePhase::Normalization)?;
        budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)?;
        let primary = normalized.primary();
        let graph_complete = primary.graph().completeness().is_complete();
        let policy = policy
            .with_python_metadata(python_metadata)
            .with_operation_id(operation_id.as_str());
        let result =
            crate::emission::emit_candidates(&normalized, live_import_prefixes, &policy, &budget)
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
                    policy.precision().map(|value| value.as_ref()),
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
                            emitted.generated.report.clone(),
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
                        },
                        maximum,
                        &budget,
                    ) {
                        Ok(sidecar) => emitted.analysis_output = Some(sidecar),
                        Err(SerializationFailure::Generation(error)) => return Err(error),
                        Err(SerializationFailure::ByteLimit(error)) => {
                            let failure = AnalysisOutputFailure::byte_limit(
                                emitted.generated.report.clone(),
                                error,
                            );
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
            if let Some(request) = &self.selection_request {
                let winner = if emitted.selected_model == "flat" {
                    normalized.flat().unwrap_or(normalized.primary())
                } else {
                    normalized.primary()
                };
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
                    winner.graph(),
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

    /// Generate the Rust FFI bindings and atomically write their canonical formatting.
    pub fn build(self, output_path: impl AsRef<std::path::Path>) -> Result<()> {
        self.build_with_report(output_path)?;
        Ok(())
    }

    /// Generate the Rust FFI bindings, atomically write their canonical formatting,
    /// and report the exact bytes written to the caller-provided path.
    pub fn build_with_report(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<GenerationReport> {
        self.build_with_update(output_path.as_ref(), false)
            .map(BuildUpdate::into_report)
    }

    /// Generate bindings and replace the destination only when its bytes differ.
    ///
    /// Equal files retain their identity, modification time, and permissions, but are still
    /// synchronized under the publication locks. Directory-sync failure is an error; unsupported
    /// directory sync keeps the same compatibility behavior as [`Self::build`]. This operation
    /// does not skip generation or claim that Cargo will skip recompiling the consumer.
    pub fn build_if_changed(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<crate::ArtifactUpdate> {
        self.build_if_changed_with_report(output_path)
            .map(|result| result.update())
    }

    /// Generate and deliver bindings conditionally, retaining both the report and update kind.
    pub fn build_if_changed_with_report(
        self,
        output_path: impl AsRef<std::path::Path>,
    ) -> Result<BuildUpdate> {
        self.build_with_update(output_path.as_ref(), true)
    }

    fn build_with_update(
        self,
        output_path: &std::path::Path,
        if_changed: bool,
    ) -> Result<BuildUpdate> {
        let mut publication = crate::PublicationPlan::snapshot(
            crate::PublicationPolicy::codegen(),
            None,
            Some(output_path),
            None,
        )
        .map_err(PyBindgenError::CodegenError)?
        .acquire()
        .map_err(PyBindgenError::CodegenError)?;
        // `report.outputs` is replaced with the written-file entry below, so the
        // token-stream hash would be computed only to be thrown away.
        let policy = EmissionPolicy::new(false);
        let emitted = self.generate_with_report_inner_tracking(policy, None)?;
        publication.set_operation_id(emitted.generated.report.operation_id.as_deref());
        let mut report = emitted.generated.report;
        let (publication_attempt, update) = if if_changed {
            publication.publish_output_if_changed(&emitted.artifact)
        } else {
            (
                publication.publish_output(&emitted.artifact),
                Some(crate::ArtifactUpdate::Replaced),
            )
        };
        if let Some(failure) = publication_attempt.failure {
            return Err(PyBindgenError::CodegenError(failure.message));
        }
        report.outputs = vec![OutputMetadata::from_path_bytes(
            "file",
            Some(output_path),
            emitted.artifact.bytes(),
        )];
        Ok(BuildUpdate {
            report,
            update: update.ok_or_else(|| {
                PyBindgenError::CodegenError(
                    "successful output delivery did not identify its filesystem update".to_owned(),
                )
            })?,
        })
    }
}

#[cfg(test)]
#[path = "codegen/decision_tests.rs"]
mod decision_tests;

#[cfg(test)]
#[path = "codegen/inventory_tests.rs"]
mod inventory_tests;

#[cfg(test)]
#[path = "codegen/live_baseline_tests.rs"]
mod live_baseline_tests;

#[cfg(test)]
#[path = "codegen/capture_tests.rs"]
mod capture_tests;

#[cfg(test)]
impl Codegen {
    /// Test-only capture preparation without public policy, metering or wire output.
    fn prepare_capture(mut self) -> Result<crate::syntax::capture::Projection> {
        if self.source_mode != SourceMode::Live {
            return Err(PyBindgenError::CodegenError(
                "capture requires live source input".to_owned(),
            ));
        }
        if self.annotation_facts.capture().is_none() {
            return Err(PyBindgenError::CodegenError(
                "capture observations must be enabled before registration".to_owned(),
            ));
        }
        let budget = BudgetTracker::new(self.budget);
        crate::syntax::capture::check_input(
            &self.modules,
            &self.annotation_facts,
            &self.dependency_diagnostics,
            &budget,
        )?;
        if self.cfg.generate_dependencies {
            let policy = crate::live_operation::LivePolicy::from_config(&self.cfg);
            let acquired = crate::live_operation::with_session(policy, |session| {
                session.discover_dependencies(&self.cfg, &self.modules, &mut self.annotation_facts)
            })?;
            self.modules.extend(acquired.modules);
            self.dependency_diagnostics.extend(acquired.diagnostics);
        }
        crate::syntax::capture::project_metered(
            &self.modules,
            &self.annotation_facts,
            &self.cfg,
            &self.dependency_diagnostics,
            &budget,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{
        AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
        ClassAnnotationIssue, PropertyTypeOrigin, UninspectedReason,
    };
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn annotation_fixture_config() -> Config {
        Config {
            generate_dependencies: false,
            traverse_submodules: false,
            ..Config::default()
        }
    }

    fn text_annotation(spelling: &str) -> AnnotationObservation {
        AnnotationObservation::Declared {
            form: AnnotationForm::Text,
            spelling: Some(spelling.to_owned()),
            outcome: AnnotationOutcome::Parsed,
            parse_facts: crate::annotation::ParseFacts::default(),
        }
    }

    #[test]
    fn annotation_origins_are_shared_across_candidates_without_changing_models_or_hashes() {
        let methods = (0..40)
            .map(|index| {
                format!(
                    "    def method_{index}(self, value: int, text: str) -> int:\n\
                     \x20       \"\"\"A substantial inherited method used to exercise adaptive normalization.\"\"\"\n\
                     \x20       return value\n"
                )
            })
            .collect::<String>();
        let source = format!("class Base:\n{methods}\nclass Child(Base):\n    pass\n");
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(&source, "annotation_candidates")
            .unwrap();
        let normalize = |annotations| {
            crate::normalized::normalize(
                NormalizationInput {
                    acquisition: AcquisitionFacts::live(vec!["test".to_owned()])
                        .with_annotations(annotations),
                    config: codegen.cfg.clone(),
                    modules: codegen.modules.clone(),
                    dependency_diagnostics: Vec::new(),
                    live_parents: Vec::new(),
                },
                &BudgetTracker::new(GenerationBudget::default()),
            )
            .unwrap()
        };
        let baseline = normalize(crate::annotation::AnnotationFacts::default());
        let observed = normalize(codegen.annotation_facts.clone());
        let primary = observed.primary().graph();
        let flat = observed
            .flat()
            .expect("fixture requires both adaptive candidates")
            .graph();
        assert!(std::ptr::eq(primary.annotations(), flat.annotations()));
        assert_eq!(primary.annotations(), &codegen.annotation_facts);
        assert_eq!(primary.modules(), baseline.primary().graph().modules());
        assert_eq!(flat.modules(), baseline.flat().unwrap().graph().modules());
        assert_eq!(
            primary.input_hashes(),
            baseline.primary().graph().input_hashes()
        );
        assert_eq!(
            flat.input_hashes(),
            baseline.flat().unwrap().graph().input_hashes()
        );
    }

    #[test]
    fn annotation_origins_keep_recovered_members_separate_and_rollback_failed_children() {
        let config = Config {
            traverse_submodules: true,
            ..annotation_fixture_config()
        };
        crate::live_operation::with_session(crate::live_operation::LivePolicy::from_config(&config), |_| {
            Python::attach(|py| {
                let fixture = pyo3::types::PyModule::from_code(
                    py,
                    &std::ffi::CString::new(indoc::indoc! {r#"
                        import contextlib
                        import pathlib
                        import sys
                        import tempfile

                        def replace_definition():
                            # Replace the definition itself: deferred STRING inspection may
                            # still use __annotate__ after an in-place __annotations__ edit.
                            exec("from __future__ import annotations\nclass Widget:\n    value: str\n    def method(self, value: str) -> str: return value\n", sys.modules["annotation_recovery.shadowed"].__dict__)

                        def replace_unrecovered_definition():
                            exec("from __future__ import annotations\nclass Other:\n    field: str\n", sys.modules["annotation_recovery.shadowed"].__dict__)

                        @contextlib.contextmanager
                        def package():
                            with tempfile.TemporaryDirectory(prefix="pyo3_bindgen_annotation_") as root:
                                path = pathlib.Path(root, "annotation_recovery")
                                path.mkdir()
                                (path / "__init__.py").write_text("from .shadowed import Widget as shadowed\nfrom .func import original as func\nfrom .protocol import Protocol as protocol\nfrom .enumeration import Mode as enumeration\n", encoding="utf-8")
                                (path / "shadowed.py").write_text("from __future__ import annotations\nclass Widget:\n    value: int\n    def method(self, value: int) -> int: return value\nclass Other:\n    field: int\n", encoding="utf-8")
                                (path / "func.py").write_text("from __future__ import annotations\ndef original(value: int) -> int: return value\n", encoding="utf-8")
                                (path / "protocol.py").write_text("from typing import Protocol as _Protocol\nclass Protocol(_Protocol):\n    def member(self) -> int: ...\n", encoding="utf-8")
                                (path / "enumeration.py").write_text("from enum import Enum as _Enum\nclass Mode(_Enum):\n    VALUE = 1\n", encoding="utf-8")
                                (path / "broken.py").write_text("import sys as _sys\nimport types as _types\nclass _Broken(_types.ModuleType):\n    def __getattribute__(self, name):\n        if name == '__doc__': raise RuntimeError('child documentation unavailable')\n        return super().__getattribute__(name)\n_sys.modules[__name__].__class__ = _Broken\ndef observed(value: int) -> int: return value\n", encoding="utf-8")
                                sys.path.insert(0, root)
                                try:
                                    import annotation_recovery
                                    yield annotation_recovery
                                finally:
                                    sys.path.remove(root)
                                    for name in tuple(sys.modules):
                                        if name == "annotation_recovery" or name.startswith("annotation_recovery."):
                                            del sys.modules[name]
                    "#}).unwrap(),
                    pyo3::ffi::c_str!("annotation_recovery_setup.py"),
                    pyo3::ffi::c_str!("annotation_recovery_setup"),
                )?;
                let context = fixture.getattr("package")?.call0()?;
                let package = context.call_method0("__enter__")?.cast_into::<pyo3::types::PyModule>().map_err(pyo3::PyErr::from)?;
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let earlier = Codegen::new(config.clone()).module_name("annotation_recovery.shadowed").unwrap();
                    fixture.getattr("replace_unrecovered_definition").unwrap().call0().unwrap();
                    let earlier = earlier.module(&package).unwrap();
                    assert_eq!(earlier.annotation_facts.class_field("annotation_recovery.shadowed.Other.field").annotation, text_annotation("int"), "an unrecovered member must not overwrite an earlier registered module's observations");
                    let codegen = Codegen::new(config).module(&package).unwrap();
                    let recovered = codegen.annotation_facts.callable("annotation_recovery.shadowed.method", CallableKind::Method);
                    assert_eq!(recovered.source_member, "annotation_recovery.shadowed.Widget.method");
                    assert_eq!(recovered.parameters[1].annotation, text_annotation("int"));
                    let recovered_field = codegen.annotation_facts.class_field("annotation_recovery.shadowed.value");
                    assert_eq!(recovered_field.source_member, "annotation_recovery.shadowed.Widget.value");
                    assert_eq!(recovered_field.annotation, text_annotation("int"));
                    assert_eq!(codegen.annotation_facts.type_declaration("annotation_recovery.shadowed").source_member, "annotation_recovery.shadowed.Widget");
                    let recovered_function = codegen.annotation_facts.callable("annotation_recovery.func", CallableKind::Function);
                    assert_eq!(recovered_function.source_member, "annotation_recovery.func.original");
                    for (target, original) in [("protocol", "Protocol"), ("enumeration", "Mode")] {
                        let declaration = codegen.annotation_facts.get_type_declaration(&format!("annotation_recovery.{target}")).expect("recovered type declaration must follow its bound name");
                        assert_eq!(declaration.source_member, format!("annotation_recovery.{target}.{original}"));
                    }
                    assert!(!format!("{:?}", codegen.annotation_facts).contains("annotation_recovery.broken.observed"));
                    let emitted = codegen.clone().generate_with_report_unemitted(EmissionPolicy::new(false), None).unwrap();
                    super::decision_tests::assert_emitted_positions(&emitted);
                    let analyzed = codegen.clone().generate_artifact_with_analysis().unwrap();
                    let protocol = analyzed.analysis().positions().iter().find(|position| position.identity().symbol() == "annotation_recovery.protocol.Protocol" && position.identity().kind() == &crate::analysis::PositionKind::TypeAlias).expect("recovered protocol must retain its canonical source identity");
                    assert_eq!(protocol.mappings()[0].bound_symbol(), "annotation_recovery.protocol");
                    assert_eq!(protocol.mappings()[0].components()[0].owned_reasons(), &[crate::analysis::Reason::NonRuntimeProtocol]);

                    fixture.getattr("replace_definition").unwrap().call0().unwrap();
                    let codegen = codegen.module_name("annotation_recovery.shadowed").unwrap();
                    assert_eq!(codegen.annotation_facts.class_field("annotation_recovery.shadowed.value").annotation, text_annotation("int"));
                    assert_eq!(codegen.annotation_facts.class_field("annotation_recovery.shadowed.Widget.value").annotation, text_annotation("str"));
                    assert_eq!(codegen.annotation_facts.callable("annotation_recovery.shadowed.method", CallableKind::Method).parameters[1].annotation, text_annotation("int"));
                    assert_eq!(codegen.annotation_facts.callable("annotation_recovery.shadowed.Widget.method", CallableKind::Method).parameters[1].annotation, text_annotation("str"));
                }));
                context.call_method1("__exit__", (py.None(), py.None(), py.None()))?;
                if let Err(panic) = result { std::panic::resume_unwind(panic); }
                Ok(())
            })
        }).unwrap();
    }

    #[test]
    fn property_annotation_origins_separate_accessors_fields_and_inferred_values() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/module.py"),
                "property_origins",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        let text = facts.property("property_origins.Base.text");
        assert_eq!(text.getter, text_annotation("str"));
        assert_eq!(text.setter, text_annotation("int"));
        assert_eq!(text.getter_origin, PropertyTypeOrigin::Annotation);
        assert_eq!(text.setter_origin, PropertyTypeOrigin::Annotation);
        assert!(text.has_getter && text.has_setter);
        let readonly = facts.property("property_origins.Base.double");
        assert!(readonly.has_getter && !readonly.has_setter);
        assert_eq!(
            readonly.setter,
            AnnotationObservation::Uninspected(UninspectedReason::NoAccessor)
        );
        let field = facts.property("property_origins.Child.value");
        assert_eq!(field.getter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert_eq!(field.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert!(field.has_getter && field.has_setter);
        let declaration = facts.class_field("property_origins.Child.value");
        assert_eq!(declaration.source_member, "property_origins.Base.value");
        assert_eq!(declaration.annotation, text_annotation("int"));
        assert!(declaration.is_instance_field);
        let value = facts.property("property_origins.count");
        assert_eq!(value.getter, AnnotationObservation::Inferred);
        assert_eq!(value.getter_origin, PropertyTypeOrigin::RuntimeValue);
        assert_eq!(value.setter_origin, PropertyTypeOrigin::Getter);
    }

    #[test]
    fn property_annotation_origins_keep_fallback_causes_and_uninspected_async_slots() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                indoc::indoc! {r#"
                    from __future__ import annotations
                    import typing as _typing

                    class _Unreadable(dict):
                        def items(self):
                            raise RuntimeError("annotation mapping unreadable")

                    class Broken:
                        pass
                    Broken.__annotations__ = _Unreadable()

                    class Owner:
                        plain: str = "value"
                        value: int
                        absent: int
                        class_only: _typing.ClassVar[int]
                        @property
                        def value(self):
                            return 1
                        @value.setter
                        def value(self, new):
                            pass
                        value.fget.__signature__ = "broken"
                        value.fset.__signature__ = "broken"
                        @property
                        def absent(self):
                            return 1
                        @absent.setter
                        def absent(self, new):
                            pass
                        @property
                        async def asynchronous(self) -> int:
                            return 1
                        @asynchronous.setter
                        async def asynchronous(self, new: int):
                            pass
                "#},
                "property_fallbacks",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        for name in ["value", "absent"] {
            let field = facts.property(&format!("property_fallbacks.Owner.{name}"));
            let input = if name == "value" {
                AnnotationObservation::Unreadable
            } else {
                AnnotationObservation::Absent
            };
            assert_eq!(field.getter, input);
            assert_eq!(field.setter, input);
            assert_eq!(field.getter_origin, PropertyTypeOrigin::ClassDeclaration);
            assert_eq!(field.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        }
        let plain = facts.property("property_fallbacks.Owner.plain");
        assert_eq!(plain.getter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert_eq!(plain.setter_origin, PropertyTypeOrigin::ClassDeclaration);
        assert!(plain.has_setter);
        let class_only = facts.class_field("property_fallbacks.Owner.class_only");
        assert!(!class_only.is_instance_field);
        assert!(matches!(
            class_only.annotation,
            AnnotationObservation::Declared {
                outcome: AnnotationOutcome::NotLowered,
                ..
            }
        ));
        let asynchronous = facts.property("property_fallbacks.Owner.asynchronous");
        assert_eq!(
            asynchronous.getter,
            AnnotationObservation::Uninspected(UninspectedReason::AsyncResult)
        );
        assert_eq!(
            asynchronous.setter,
            AnnotationObservation::Uninspected(UninspectedReason::AsyncSetter)
        );
        assert!(asynchronous.has_getter && !asynchronous.has_setter);
        assert!(
            facts
                .class_failures("property_fallbacks.Broken")
                .iter()
                .any(|failure| matches!(
                    failure.issue,
                    ClassAnnotationIssue::MappingUnreadable
                        | ClassAnnotationIssue::DeferredAnnotationsUnreadable
                ))
        );
    }

    #[test]
    fn property_annotation_origins_preserve_ir_direction_and_shared_type_fallback() {
        let mut codegen = Codegen::new(annotation_fixture_config())
            .modules_from_ir(
                serde_json::from_str(include_str!("../tests/fixtures/compatibility/schema.json"))
                    .unwrap(),
            )
            .unwrap();
        let finished = codegen
            .external_ir_state
            .take()
            .unwrap()
            .finish(&codegen.cfg)
            .unwrap();
        let text = finished.annotations.property("compatibility.Base.text");
        assert_eq!(text.getter, text_annotation("str"));
        assert_eq!(text.setter, text_annotation("int"));
        assert_eq!(text.setter_origin, PropertyTypeOrigin::Annotation);
        let value = finished.annotations.property("compatibility.Base.value");
        assert_eq!(value.getter, text_annotation("int"));
        assert_eq!(value.setter, AnnotationObservation::Absent);
        assert_eq!(value.setter_origin, PropertyTypeOrigin::Getter);
        assert!(value.has_setter);
        assert!(
            !finished
                .annotations
                .property("compatibility.Base.double")
                .has_setter
        );
    }

    #[test]
    fn annotation_origins_preserve_failed_parses_and_untrusted_sources() {
        let codegen = Codegen::new(annotation_fixture_config()).module_from_str(indoc::indoc! {r#"
            import inspect as _inspect

            def malformed(value: "list[int") -> "dict[str":
                pass

            def untrusted(value):
                return value
            untrusted.__signature__ = _inspect.Signature([
                _inspect.Parameter("value", _inspect.Parameter.POSITIONAL_OR_KEYWORD, annotation="int"),
            ], return_annotation="int")

            class Owner:
                field: "list[int"
                @property
                def value(self) -> "list[int":
                    return []
                @value.setter
                def value(self, next_value: "dict[str"):
                    pass
        "#}, "annotation_failures").unwrap();
        let facts = &codegen.annotation_facts;
        let malformed = facts.callable("annotation_failures.malformed", CallableKind::Function);
        for observation in [
            &malformed.parameters[0].annotation,
            &malformed.return_annotation,
            &facts.property("annotation_failures.Owner.value").getter,
            &facts.property("annotation_failures.Owner.value").setter,
            &facts
                .class_field("annotation_failures.Owner.field")
                .annotation,
        ] {
            assert!(
                matches!(
                    observation,
                    AnnotationObservation::Declared {
                        form: AnnotationForm::Text,
                        spelling: Some(_),
                        outcome: AnnotationOutcome::ParseFailed,
                        ..
                    }
                ),
                "{observation:?}"
            );
        }
        let untrusted = facts.callable("annotation_failures.untrusted", CallableKind::Function);
        for observation in [
            &untrusted.parameters[0].annotation,
            &untrusted.return_annotation,
        ] {
            assert!(
                matches!(
                    observation,
                    AnnotationObservation::Declared {
                        form: AnnotationForm::Text,
                        spelling: Some(_),
                        outcome: AnnotationOutcome::UntrustedSource,
                        ..
                    }
                ),
                "{observation:?}"
            );
        }
    }

    #[test]
    fn callable_annotation_origins_distinguish_absence_declarations_and_uninspected_slots() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/module.py"),
                "annotation_origins",
            )
            .unwrap();
        let facts = &codegen.annotation_facts;
        let absent = facts.callable("annotation_origins.absent", CallableKind::Function);
        assert_eq!(
            absent.parameters[0].annotation,
            AnnotationObservation::Absent
        );
        assert_eq!(absent.return_annotation, AnnotationObservation::Absent);
        let intentional = facts.callable("annotation_origins.intentional", CallableKind::Function);
        assert_eq!(
            intentional.parameters[0].annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("typing.Any".to_owned()),
                outcome: AnnotationOutcome::Parsed,
                parse_facts: {
                    let mut facts = crate::annotation::ParseFacts::default();
                    facts.record(crate::annotation::ParseCause::ExplicitAny);
                    facts
                },
            },
        );
        let kinds = facts.callable("annotation_origins.kinds", CallableKind::Function);
        for index in [3, 6] {
            assert_eq!(
                kinds.parameters[index].annotation,
                AnnotationObservation::Uninspected(UninspectedReason::Variadic),
            );
        }
        assert_eq!(kinds.parameters[3].python_name, "items");
        assert!(kinds.parameters[1].has_default);
        for name in ["fetch", "values"] {
            assert_eq!(
                facts
                    .callable(
                        &format!("annotation_origins.{name}"),
                        CallableKind::Function
                    )
                    .return_annotation,
                AnnotationObservation::Uninspected(UninspectedReason::AsyncResult),
            );
        }
        let imported = Codegen::new(annotation_fixture_config())
            .module_name("annotation_origins")
            .unwrap();
        assert_eq!(facts, &imported.annotation_facts);

        let eager = Codegen::new(annotation_fixture_config())
            .module_from_str(
                include_str!("../tests/fixtures/compatibility/eager.py"),
                "annotation_eager",
            )
            .unwrap();
        for name in [
            "intentional",
            "explicit_none",
            "explicit_none_type",
            "opaque",
        ] {
            let observed = eager
                .annotation_facts
                .callable(&format!("annotation_eager.{name}"), CallableKind::Function);
            assert!(matches!(
                observed.return_annotation,
                AnnotationObservation::Declared { .. }
            ));
        }
        let unavailable = eager
            .annotation_facts
            .callable("annotation_eager.signatureless", CallableKind::Function);
        assert!(!unavailable.signature_readable);
        assert!(unavailable.parameters.is_empty());
        assert_eq!(
            unavailable.return_annotation,
            AnnotationObservation::Unreadable
        );
        assert_eq!(unavailable.bindings.len(), 2);
        assert!(
            unavailable
                .bindings
                .iter()
                .all(|binding| binding.original.is_none())
        );
    }

    #[test]
    fn callable_annotation_origins_follow_receiver_removal_renames_and_replacements() {
        let codegen = Codegen::new(annotation_fixture_config())
            .module_from_str(
                indoc::indoc! {r#"
                    def renamed(self: int, _: str, __unknown_self__: int = 1):
                        pass

                    def wildcard(*self: int):
                        pass

                    class Owner:
                        def method(receiver, _: int, extra: str):
                            pass

                        def ambiguous(receiver, self: int):
                            pass

                        @staticmethod
                        def ordinary(self: int):
                            pass
                "#},
                "annotation_bindings",
            )
            .unwrap();
        let renamed = codegen
            .annotation_facts
            .callable("annotation_bindings.renamed", CallableKind::Function);
        assert_eq!(renamed.parameters[0].python_name, "self");
        assert_eq!(renamed.parameters[1].python_name, "_");
        assert_eq!(renamed.bindings[0].original, Some(0));
        assert_eq!(renamed.bindings[0].rust_name, "__unknown_self___");
        assert_eq!(renamed.bindings[1].original, Some(1));
        assert_eq!(renamed.bindings[1].python_name, "_");
        assert_eq!(renamed.bindings[1].rust_name, "_arg1");
        let method = codegen
            .annotation_facts
            .callable("annotation_bindings.Owner.method", CallableKind::Method);
        assert_eq!(method.parameters.len(), 3);
        assert_eq!(method.bindings.len(), 2);
        assert_eq!(method.bindings[0].original, Some(1));
        assert_eq!(method.bindings[1].original, Some(2));
        let ordinary = codegen
            .annotation_facts
            .callable("annotation_bindings.Owner.ordinary", CallableKind::Method);
        assert_eq!(ordinary.bindings[0].original, Some(0));
        assert_eq!(ordinary.bindings[0].python_name, "self");
        for (path, kind) in [
            ("annotation_bindings.wildcard", CallableKind::Function),
            ("annotation_bindings.Owner.ambiguous", CallableKind::Method),
        ] {
            let replaced = codegen.annotation_facts.callable(path, kind);
            assert!(!replaced.parameters.is_empty());
            assert_eq!(replaced.bindings.len(), 2);
            assert!(
                replaced
                    .bindings
                    .iter()
                    .all(|binding| binding.original.is_none())
            );
        }
    }

    #[test]
    fn callable_annotation_origins_preserve_ir_spelling_before_lowering() {
        let mut codegen = Codegen::new(annotation_fixture_config())
            .modules_from_ir(
                serde_json::from_str(include_str!("../tests/fixtures/compatibility/schema.json"))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(codegen.annotation_facts.callable_count(), 0);
        let finished = codegen
            .external_ir_state
            .take()
            .unwrap()
            .finish(&codegen.cfg)
            .unwrap();
        let kinds = finished
            .annotations
            .callable("compatibility.kinds", CallableKind::Function);
        assert_eq!(
            kinds.parameters[3].annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("int".to_owned()),
                outcome: AnnotationOutcome::NotLowered,
                parse_facts: crate::annotation::ParseFacts::default(),
            },
        );
        let alias = finished
            .annotations
            .callable("compatibility_alias.roundtrip", CallableKind::Function);
        assert_eq!(
            alias.return_annotation,
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some("compatibility_alias.Renamed".to_owned()),
                outcome: AnnotationOutcome::Parsed,
                parse_facts: crate::annotation::ParseFacts::default(),
            },
        );
        let constructor = finished
            .annotations
            .callable("compatibility.Base.__init__", CallableKind::Method);
        assert_eq!(constructor.parameters[0].python_name, "self");
        assert_eq!(constructor.bindings[0].original, Some(1));
        fn pure_owned<T: Send + Sync + 'static>() {}
        pure_owned::<crate::annotation::AnnotationFacts>();
    }

    #[test]
    fn callable_annotation_origins_do_not_probe_variadics_async_results_or_repr() {
        let config = annotation_fixture_config();
        crate::live_operation::with_session(
            crate::live_operation::LivePolicy::from_config(&config),
            |_| {
                let codegen = Codegen::new(config).module_from_str(
                    indoc::indoc! {r#"
                        import inspect as _inspect
                        _events = []

                        class _Parameter(_inspect.Parameter):
                            @property
                            def annotation(self):
                                _events.append(self.name)
                                if self.kind in (self.VAR_POSITIONAL, self.VAR_KEYWORD):
                                    raise AssertionError("variadic annotation was inspected")
                                return super().annotation

                        class _Signature(_inspect.Signature):
                            @property
                            def return_annotation(self):
                                _events.append("return")
                                return super().return_annotation

                        async def handle(handle_value):
                            pass
                        handle.__signature__ = _Signature([
                            _Parameter("handle_value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                        ], return_annotation=str)

                        def inspected(value, *items, **extras):
                            pass
                        inspected.__signature__ = _Signature([
                            _Parameter("value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                            _Parameter("items", _Parameter.VAR_POSITIONAL, annotation=int),
                            _Parameter("extras", _Parameter.VAR_KEYWORD, annotation=int),
                        ], return_annotation=int)

                        class Owner:
                            def _get(self):
                                return 1
                            def _set(self, property_value):
                                pass
                            _get.__signature__ = _Signature([
                                _Parameter("self", _Parameter.POSITIONAL_OR_KEYWORD),
                            ], return_annotation=int)
                            _set.__signature__ = _Signature([
                                _Parameter("self", _Parameter.POSITIONAL_OR_KEYWORD),
                                _Parameter("property_value", _Parameter.POSITIONAL_OR_KEYWORD, annotation=int),
                            ])
                            value = property(_get, _set)

                        class _Opaque:
                            def __str__(self):
                                raise AssertionError("opaque str was called")
                            def __repr__(self):
                                raise AssertionError("opaque repr was called")
                        _opaque = _Opaque()
                        def opaque(value: _opaque) -> _opaque:
                            return value
                    "#},
                    "annotation_effects",
                )?;
                let observed = codegen.annotation_facts.callable("annotation_effects.inspected", CallableKind::Function);
                assert_eq!(observed.parameters[1].annotation, AnnotationObservation::Uninspected(UninspectedReason::Variadic));
                Python::attach(|py| {
                    let mut events = py.import("annotation_effects")?.getattr("_events")?.extract::<Vec<String>>()?;
                    events.sort();
                    assert_eq!(events, ["handle_value", "property_value", "return", "return", "value"]);
                    Ok(())
                })
            },
        ).unwrap();
    }

    #[test]
    fn callable_annotation_origins_discard_partial_failed_module_acquisition() {
        let config = annotation_fixture_config();
        crate::live_operation::with_session(
            crate::live_operation::LivePolicy::from_config(&config),
            |session| {
                Python::attach(|py| {
                    let fixture = pyo3::types::PyModule::from_code(
                        py,
                        &std::ffi::CString::new(indoc::indoc! {r#"
                        import types
                        class Broken(types.ModuleType):
                            def __getattribute__(self, name):
                                if name == "__doc__":
                                    raise RuntimeError("module documentation unavailable")
                                return super().__getattribute__(name)
                        bad = Broken("annotation_failed")
                        exec("class ObservedType: pass\ndef observed(value: 'Any') -> 'Sequence[int]': return value", bad.__dict__)
                    "#})
                        .unwrap(),
                        pyo3::ffi::c_str!("annotation_failure_setup.py"),
                        pyo3::ffi::c_str!("annotation_failure_setup"),
                    )?;
                    let bad = fixture
                        .getattr("bad")?
                        .cast_into::<pyo3::types::PyModule>()
                        .map_err(pyo3::PyErr::from)?;
                    let mut facts = crate::annotation::AnnotationFacts::default();
                    let error = session
                        .inspect_module(&config, &bad, None, &mut facts)
                        .unwrap_err();
                    assert!(
                        error
                            .to_string()
                            .contains("module documentation unavailable")
                    );
                    assert_eq!(facts, crate::annotation::AnnotationFacts::default());
                    let good = pyo3::types::PyModule::from_code(
                        py,
                        pyo3::ffi::c_str!("def kept(value: int) -> int: return value"),
                        pyo3::ffi::c_str!("annotation_kept.py"),
                        pyo3::ffi::c_str!("annotation_kept"),
                    )?;
                    session.inspect_module(&config, &good, None, &mut facts)?;
                    assert_eq!(facts.callable_count(), 1);
                    assert_eq!(
                        facts
                            .callable("annotation_kept.kept", CallableKind::Function)
                            .source_member,
                        "annotation_kept.kept"
                    );
                    Ok(())
                })
            },
        )
        .unwrap();
    }

    #[test]
    fn execution_accounting_counts_terminal_work_exactly() {
        let external = Codegen::default()
            .modules_from_ir(crate::SchemaIr {
                modules: vec![crate::ModuleIr {
                    name: "accounting_external".to_owned(),
                    docstring: None,
                    is_package: false,
                    classes: vec![],
                    enums: vec![],
                    functions: vec![],
                    properties: vec![],
                    submodules: vec![],
                    prelude: vec![],
                    imports: vec![],
                    type_vars: vec![],
                }],
            })
            .unwrap()
            .generate_with_report_inner_tracking(EmissionPolicy::new(false), None)
            .unwrap();
        assert_eq!(external.canonical_renders, 1);
        assert_eq!(external.module_tree_clones, 0);
        assert_eq!(external.validation_lowering_passes, 1);
        assert_eq!(external.normalization_passes, 1);

        let methods = (0..20)
            .map(|index| {
                format!(
                    "    def method_{index}(self, value: int, text: str) -> int:\n\
                     \x20       \"\"\"A deliberately substantial inherited method.\"\"\"\n\
                     \x20       return value\n"
                )
            })
            .collect::<String>();
        let source = format!("class Base:\n{methods}\nclass Derived(Base):\n    pass\n");
        let adaptive = Codegen::default()
            .module_from_str(&source, "accounting_live")
            .unwrap()
            .generate_with_report_inner_tracking(EmissionPolicy::new(false), None)
            .unwrap();
        assert_eq!(adaptive.canonical_renders, 2);
        assert_eq!(adaptive.module_tree_clones, 1);
        assert_eq!(adaptive.validation_lowering_passes, 0);
        assert_eq!(adaptive.normalization_passes, 1);
    }

    /// `ROOT_SUPPORT_COST` is a hand-measured byte count of the root-support block that the
    /// adaptive dedup decision charges globally. The block itself is ordinary generated code
    /// and has silently drifted away from the constant twice. Re-measure the real emission
    /// here and fail when the two diverge by more than a tolerance -- the model only needs the
    /// right order of magnitude, but a 4322-byte constant guarding a block that has grown to
    /// (say) 6 KB flips the "strict size win" decision for marginal generations.
    #[test]
    fn root_support_cost_matches_the_emitted_root_block() {
        let tokens = crate::syntax::class::generate_root_trait();
        let file: syn::File =
            syn::parse2(tokens).expect("the root-support block must parse as a Rust file");
        let measured = prettyplease::unparse(&file).len() as i64;

        // +-10% of the recorded constant.
        let tolerance = crate::normalized::ROOT_SUPPORT_COST / 10;
        assert!(
            (measured - crate::normalized::ROOT_SUPPORT_COST).abs() <= tolerance,
            "the emitted root-support block is {measured} bytes but ROOT_SUPPORT_COST is \
             {} (tolerance +-{tolerance}). The block changed: re-measure the formatted emission \
             of `syntax::class::generate_root_trait` and update ROOT_SUPPORT_COST in normalized.rs.",
            crate::normalized::ROOT_SUPPORT_COST,
        );
    }

    #[test]
    fn adaptive_generation_emits_selected_warning_once() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_WARNING_EMISSION_CHILD";
        const CHILD_ROLE: &str = "pyo3-bindgen-warning-emission-child-v1";
        const TEST_NAME: &str = "codegen::tests::adaptive_generation_emits_selected_warning_once";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .without_time()
                .with_target(false)
                // Keep parent-side substring assertions hermetic against ambient color variables.
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .finish();
            let _subscriber = tracing::subscriber::set_default(subscriber);
            let methods = (0..20)
                .map(|index| {
                    format!(
                        "    def method_{index}(self, value: int, text: str) -> int:\n\
                         \x20       \"\"\"A deliberately substantial inherited method.\"\"\"\n\
                         \x20       ...\n"
                    )
                })
                .collect::<String>();
            let source = format!(
                "def pyo3_embed_python_source_code():\n\
                 \x20   pass\n\n\
                 class Base:\n\
                 {methods}\
                 class Derived(Base):\n\
                 \x20   pass\n"
            );
            let generated = Codegen::default()
                .module_from_str(&source, "mod_selected_warning")
                .unwrap()
                .generate_with_report()
                .unwrap();
            assert_eq!(
                generated
                    .report
                    .diagnostics
                    .iter()
                    .filter(|diagnostic| diagnostic.code == "function_generated_name_renamed")
                    .count(),
                1,
                "the selected report itself must contain one warning",
            );
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "warning-emission child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr
                .matches("conflicts with generated module support")
                .count(),
            1,
            "only the selected candidate may emit its warning:\n{stderr}",
        );
    }

    #[test]
    fn empty_external_import_origin_is_an_error_instead_of_a_panic() {
        pyo3::Python::initialize();
        let mut module = Module::empty_local(Path::from_py("empty_import_origin"));
        module.imports.push(crate::syntax::Import::new(
            Path::default(),
            Path::from_py("external.Type"),
        ));
        let cfg = Config {
            generate_dependencies: true,
            ..Config::default()
        };
        let codegen = Codegen {
            cfg,
            modules: vec![module],
            source_mode: SourceMode::Live,
            ..Codegen::default()
        };

        let result = catch_unwind(AssertUnwindSafe(|| codegen.generate()));
        let error = result
            .expect("empty import origin must not panic")
            .expect_err("empty import origin must be rejected");
        assert!(
            error.to_string().contains("empty external import origin"),
            "unexpected error: {error}",
        );
    }

    #[test]
    fn candidate_live_tree_rejects_internal_duplicate_paths() {
        let duplicate = Module::empty_local(Path::from_py("candidate.shared"));
        let mut candidate = Module::empty_local(Path::from_py("candidate"));
        candidate.submodules = vec![duplicate.clone(), duplicate];

        let error = Codegen::default()
            .ensure_live_module_tree_available(&candidate)
            .expect_err("candidate tree must reject duplicate paths");
        assert!(
            error
                .to_string()
                .contains("duplicate live module path 'candidate.shared'"),
            "unexpected error: {error}",
        );
    }

    #[test]
    fn single_candidate_generation_emits_selection_summary() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_SELECTION_SUMMARY_CHILD";
        const CHILD_ROLE: &str = "pyo3-bindgen-selection-summary-child-v1";
        const TEST_NAME: &str =
            "codegen::tests::single_candidate_generation_emits_selection_summary";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .without_time()
                .with_target(false)
                // The parent asserts plain-text `key=value` substrings; ANSI styling would split
                // them, and the default depends on ambient `NO_COLOR`/`FORCE_COLOR`.
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .finish();
            let _subscriber = tracing::subscriber::set_default(subscriber);
            Codegen::default()
                .modules_from_ir(crate::SchemaIr {
                    modules: vec![crate::ModuleIr {
                        name: "selection_summary".to_owned(),
                        docstring: None,
                        is_package: false,
                        classes: vec![],
                        enums: vec![],
                        functions: vec![],
                        properties: vec![],
                        submodules: vec![],
                        prelude: vec![],
                        imports: vec![],
                        type_vars: vec![],
                    }],
                })
                .unwrap()
                .generate_artifact_with_report()
                .unwrap();
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "selection-summary child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let summaries = stderr
            .lines()
            .filter(|line| line.contains("generation candidate selected"))
            .collect::<Vec<_>>();
        assert_eq!(
            summaries.len(),
            1,
            "selection child must emit exactly one summary: {stderr}"
        );
        let summary = summaries[0];
        for field in [
            "operation_id=\"op:fnv1a64:",
            "selected_candidate=\"single\"",
            "candidate_bytes=",
        ] {
            assert!(summary.contains(field), "missing {field:?}: {summary}");
        }
    }
}
