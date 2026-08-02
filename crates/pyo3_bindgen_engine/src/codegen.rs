use crate::{
    report::{GenerationDiagnostic, GenerationReport, ModuleReport, OutputMetadata},
    schema::SchemaIr,
    syntax::{GenerationState, GenerationStats, Ident, Import, ImportMode, Module, Path},
    BindingSource, Config, PyBindgenError, Result, SchemaSource,
};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

/// The synthetic root trait + type marker + dotted-path resolver is emitted ONCE per
/// generation as soon as ANY component deduplicates (see `emit_root_support`), and the
/// non-deduplicated build never emits it. It is a generation-global fixed cost the
/// per-component sums omit, so the dedup decision charges it globally: only deduplicate when
/// the summed saving across every beneficial component clears it. Otherwise a generation with
/// only marginal hierarchies would grow by this fixed block rather than shrink -- the exact
/// "strict size win" violation this guards against.
///
/// Measured on the real formatted CLI output of the `logging` module
/// (`pyo3_bindgen --module-name logging`): the contiguous prefix from the first line of the
/// root trait's doc comment (`///Synthetic universal base trait ...`) through the closing
/// brace of `__pyo3_bindgen_resolve_py_type` -- i.e. the root trait, the marker trait and the
/// resolver, which is exactly what `emit_root_support` emits -- spans lines 1-106 and 4322
/// bytes. The block is module-independent (no per-module text), so this is an exact figure,
/// not an estimate.
///
/// It has gone stale twice; `tests::root_support_cost_matches_the_emitted_root_block` re-measures
/// the real emission and fails when the two drift apart.
const ROOT_SUPPORT_COST: i64 = 4322;

const MERGED_EXTERNAL_IR_FINGERPRINT_KIND: &str = "pyo3_bindgen.merged_external_ir";

#[derive(serde::Serialize)]
struct MergedExternalIrFingerprint<'a> {
    kind: &'static str,
    module: &'a Path,
    node_input_hash: &'a str,
    submodules: Vec<MergedExternalIrSubmodule<'a>>,
}

#[derive(serde::Serialize)]
struct MergedExternalIrSubmodule<'a> {
    module: &'a Path,
    input_hash: &'a str,
}

struct GeneratedTypeIndex {
    paths: Vec<(Path, Path)>,
    non_newtype_paths: HashSet<Path>,
}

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

fn python_c_string(value: impl Into<Vec<u8>>, description: &str) -> Result<std::ffi::CString> {
    std::ffi::CString::new(value).map_err(|err| {
        PyBindgenError::CodegenError(format!(
            "Python {description} contains a NUL byte at offset {}",
            err.nul_position()
        ))
    })
}

fn discovery_counts(diagnostics: &[GenerationDiagnostic], kind: &str) -> [usize; 5] {
    let attempted = format!("discovery_{kind}_attempted");
    let emitted = format!("discovery_{kind}_emitted");
    let skipped = format!("discovery_{kind}_skipped");
    let failed = format!("discovery_{kind}_failed");
    let truncated = format!("discovery_{kind}_truncated");
    let mut counts = [0; 5];
    for diagnostic in diagnostics {
        match diagnostic.code.as_str() {
            code if code == attempted => counts[0] += 1,
            code if code == emitted => counts[1] += 1,
            code if code == skipped => counts[2] += 1,
            code if code == failed => {
                counts[2] += 1;
                counts[3] += 1;
            }
            code if code == truncated => {
                counts[2] += 1;
                counts[4] += 1;
            }
            _ => {}
        }
    }
    counts
}

fn discovery_summary_message(counts: [usize; 5]) -> String {
    format!(
        "attempted={};emitted={};skipped={};failed={};truncated={}",
        counts[0], counts[1], counts[2], counts[3], counts[4]
    )
}

fn dependency_outcome(
    origin: &str,
    outcome: &str,
    message: impl Into<String>,
) -> GenerationDiagnostic {
    let code = format!("discovery_dependency_{outcome}");
    if outcome == "emitted" {
        GenerationDiagnostic::info(code, origin, message)
    } else {
        GenerationDiagnostic::warning(code, origin, message)
    }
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
    modules: Vec<Module>,
    /// Python source code included by [`Self::module_from_str()`] in the generated Rust bindings.
    embedded_source_code: HashMap<String, String>,
    /// A generation run has exactly one source adapter. Mixing live Python objects
    /// with external IR would apply one global import strategy to incompatible modules.
    source_mode: SourceMode,
    /// Raw external schemas accumulated across builder calls. Retained so validation
    /// always sees one complete definition graph before lowering new modules.
    external_ir_schema: Option<SchemaIr>,
    /// Discovery diagnostics are collected outside the parsed module tree so speculative
    /// live candidates can carry the same per-origin facts into their selected report.
    dependency_diagnostics: Vec<GenerationDiagnostic>,
}

#[derive(Debug, Clone)]
pub struct GeneratedBindings {
    pub tokens: proc_macro2::TokenStream,
    pub report: GenerationReport,
}

/// Internal knobs that affect only the generation *report*, never the emitted tokens.
///
/// Deliberately private: every variation it expresses is unobservable through the public
/// API, because the callers that disable a knob are exactly the ones that drop or
/// overwrite the field it populates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GenerationOptions {
    /// Hash the whole token stream into `report.outputs` as kind `"token_stream"`.
    ///
    /// Costs one full render-and-hash pass over the entire generated crate (tens of
    /// milliseconds on large targets), so it is skipped by callers that discard or
    /// replace `outputs` before anyone can observe it.
    token_stream_metadata: bool,
}

impl Default for GenerationOptions {
    fn default() -> Self {
        Self {
            token_stream_metadata: true,
        }
    }
}

/// Select between the adaptive live model and its historical flat fallback.
///
/// Either model can fail independently: deduplication can introduce a model-specific
/// collision, while the flat replay can encounter a lowering or formatting failure that
/// the already-valid deduplicated model avoids. Preserve whichever model is valid and
/// compare exact sizes only when both candidates can be measured. If neither generation
/// succeeds, prefer the flat error because it describes the non-optimized historical path.
fn select_live_candidate<T>(
    candidate: Result<T>,
    flat: Result<T>,
    measure: impl Fn(&T) -> Result<usize>,
) -> Result<T> {
    let (candidate, flat) = match (candidate, flat) {
        (Ok(candidate), Ok(flat)) => (candidate, flat),
        (Ok(candidate), Err(error)) => {
            tracing::debug!(
                selected_model = "deduplicated",
                flat_error = %error,
                "adaptive model selection used the only valid candidate"
            );
            return Ok(candidate);
        }
        (Err(error), Ok(flat)) => {
            tracing::debug!(
                selected_model = "flat",
                candidate_error = %error,
                "adaptive model selection used the only valid candidate"
            );
            return Ok(flat);
        }
        (Err(candidate_error), Err(flat_error)) => {
            tracing::error!(
                candidate_error = %candidate_error,
                flat_error = %flat_error,
                "both adaptive generation models failed"
            );
            return Err(flat_error);
        }
    };

    match (measure(&candidate), measure(&flat)) {
        (Ok(candidate_size), Ok(flat_size)) if candidate_size < flat_size => {
            tracing::debug!(
                selected_model = "deduplicated",
                candidate_bytes = candidate_size,
                flat_bytes = flat_size,
                "adaptive model selected"
            );
            Ok(candidate)
        }
        (Ok(candidate_size), Ok(flat_size)) => {
            tracing::debug!(
                selected_model = "flat",
                candidate_bytes = candidate_size,
                flat_bytes = flat_size,
                "adaptive model selected"
            );
            Ok(flat)
        }
        (Ok(candidate_size), Err(error)) => {
            tracing::debug!(
                selected_model = "deduplicated",
                candidate_bytes = candidate_size,
                flat_measure_error = %error,
                "adaptive model selected after measurement failure"
            );
            Ok(candidate)
        }
        (Err(error), Ok(flat_size)) => {
            tracing::debug!(
                selected_model = "flat",
                candidate_measure_error = %error,
                flat_bytes = flat_size,
                "adaptive model selected after measurement failure"
            );
            Ok(flat)
        }
        (Err(candidate_error), Err(flat_error)) => {
            tracing::error!(
                candidate_measure_error = %candidate_error,
                flat_measure_error = %flat_error,
                "both adaptive model measurements failed"
            );
            Err(flat_error)
        }
    }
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

    fn uses_external_ir(&self) -> bool {
        self.source_mode == SourceMode::ExternalIr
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

    fn add_live_module(
        mut self,
        module: &pyo3::Bound<pyo3::types::PyModule>,
        expected_path: Option<&Path>,
    ) -> Result<Self> {
        let actual_path = Path::from_live_module(&module.name()?.to_string())?;
        if let Some(expected_path) = expected_path {
            if &actual_path != expected_path {
                return Err(PyBindgenError::CodegenError(format!(
                    "live module resolved to '{actual_path}', expected '{expected_path}'"
                )));
            }
        }
        self.ensure_live_module_path_available(&actual_path)?;
        let parsed = Module::parse_named(&self.cfg, module, actual_path)?;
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

    /// Snapshot stdlib identities used by live introspection.
    ///
    /// [`Self::module_name`] and [`Self::module_from_str`] call this automatically
    /// before importing or executing target code. Call it explicitly before executing
    /// a module which mutates public attributes of `inspect`, `functools`,
    /// `_functools`, `enum`, `typing`, `dataclasses`, `types`, `pkgutil`,
    /// `annotationlib`, or `builtins`, then pass that live module to
    /// [`Self::module`].
    pub fn prime_live_runtime(py: Python<'_>) -> Result<()> {
        crate::runtime_sentinels::prime(py).map_err(Into::into)
    }

    /// Add a Python module to the list of modules for which to generate bindings.
    pub fn module(mut self, module: &pyo3::Bound<pyo3::types::PyModule>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        crate::io_utils::with_suppressed_python_output(
            module.py(),
            suppress_stdout,
            suppress_stderr,
            || {
                crate::runtime_sentinels::prime(module.py())?;
                crate::runtime_sentinels::with_restored(module.py(), || {
                    self.add_live_module(module, None)
                })
            },
        )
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
        let expected_path = Path::from_live_module(module_name)?;
        self.ensure_live_module_path_available(&expected_path)?;
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        #[cfg(not(any(PyPy, GraalPy)))]
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(
                py,
                suppress_stdout,
                suppress_stderr,
                || {
                    crate::runtime_sentinels::prime(py)?;
                    crate::runtime_sentinels::with_restored(py, || {
                        let module = py.import(expected_path.to_py().as_str())?;
                        // Python may expose an imported module through an alias
                        // whose requested path differs from `module.__name__`
                        // (for example, `os.path` resolves to `posixpath`). The
                        // resolved canonical path owns duplicate detection.
                        self.add_live_module(&module, None)
                    })
                },
            )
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
        let expected_path = Path::from_live_module(module_name)?;
        self.ensure_live_module_path_available(&expected_path)?;
        let canonical_name = expected_path.to_py();
        let source_code_c = python_c_string(source_code, "source")?;
        let module_name_c = python_c_string(canonical_name.as_str(), "module name")?;
        let file_name_c =
            python_c_string(format!("{canonical_name}/__init__.py"), "module filename")?;
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        #[cfg(not(any(PyPy, GraalPy)))]
        pyo3::Python::initialize();
        let mut codegen = pyo3::Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(
                py,
                suppress_stdout,
                suppress_stderr,
                || {
                    crate::runtime_sentinels::prime(py)?;
                    crate::runtime_sentinels::with_restored(py, || {
                        let module = pyo3::types::PyModule::from_code(
                            py,
                            source_code_c.as_c_str(),
                            file_name_c.as_c_str(),
                            module_name_c.as_c_str(),
                        )?;
                        self.add_live_module(&module, Some(&expected_path))
                    })
                },
            )
        })?;
        codegen
            .embedded_source_code
            .insert(canonical_name, source_code.to_owned());
        Ok(codegen)
    }

    /// Add multiple Python modules to the list of modules for which to generate bindings.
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
    /// Python interpreter initialization, attachment, import, or introspection. The
    /// engine crate itself still uses PyO3 types and build configuration.
    pub fn modules_from_ir(mut self, schema: SchemaIr) -> Result<Self> {
        let incoming_modules = schema.modules.len();
        let span = tracing::info_span!(
            "pyo3_bindgen.source.load",
            source = "external_ir",
            incoming_modules,
        );
        let _entered = span.enter();
        self.select_source_mode(SourceMode::ExternalIr)?;
        let (combined, modules) = crate::external_ir::merge_validate_lower(
            self.external_ir_schema.take(),
            schema,
            &self.cfg,
        )?;
        self.modules = modules;
        self.external_ir_schema = Some(combined);
        tracing::debug!(
            source = "external_ir",
            modules = self.modules.len(),
            "binding source validated and lowered"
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
    /// through another transport before delegating back to the engine.
    pub fn source<S: BindingSource>(self, source: S) -> Result<Self> {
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
                    tracing::error!(error = %error, "binding source acquisition failed");
                }
            }
            loaded
        }?;
        self.schema_source(loaded)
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
        Ok(self
            .generate_with_report_inner(GenerationOptions {
                token_stream_metadata: false,
            })?
            .tokens)
    }

    /// Generate the Rust FFI bindings and return a structured report describing the generated output.
    pub fn generate_with_report(self) -> Result<GeneratedBindings> {
        self.generate_with_report_inner(GenerationOptions::default())
    }

    /// The shared body of the generation entry points, parameterized by report-only options.
    ///
    /// Kept by-value (`mut self`) exactly like the public wrappers: the pipeline mutates
    /// the module tree in place while canonicalizing, and a borrowing receiver would be a
    /// breaking change to the public surface.
    fn generate_with_report_inner(self, options: GenerationOptions) -> Result<GeneratedBindings> {
        let generated = self.generate_with_report_unemitted(options)?;
        crate::report::emit_warnings(&generated.report);
        Ok(generated)
    }

    /// Build and select the final result without exposing diagnostics from speculative
    /// candidates. The public generation entry points emit the selected warnings exactly
    /// once after this returns.
    fn generate_with_report_unemitted(
        mut self,
        options: GenerationOptions,
    ) -> Result<GeneratedBindings> {
        let source = self.source_mode.as_str();
        let span = tracing::info_span!(
            "pyo3_bindgen.generate",
            source,
            input_modules = self.modules.len(),
            generate_dependencies = self.cfg.generate_dependencies,
            deduplicate_inherited_members = self.cfg.deduplicate_inherited_members,
        );
        let _entered = span.enter();
        tracing::info!("generation started");

        if self.modules.is_empty() {
            let error = PyBindgenError::CodegenError(
                "There are no modules for which to generate bindings".to_string(),
            );
            tracing::error!(error = %error, "generation failed");
            return Err(error);
        }

        // Parse external modules (if enabled). The external-IR path never imports
        // dependencies (that would require a live interpreter).
        if !self.uses_external_ir() && self.cfg.generate_dependencies {
            let dependency_span = tracing::debug_span!(
                "pyo3_bindgen.generate.phase",
                phase = "dependency_discovery",
            );
            let _phase = dependency_span.enter();
            self.parse_dependencies()?;
        }

        // Tag directly registered source modules before dotted paths are wrapped
        // under synthetic parents during canonicalization.
        self.modules.iter_mut().for_each(|module| {
            if let Some(source_code) = self.embedded_source_code.get(&module.name.to_py()) {
                module.source_code = Some(source_code.clone());
            }
        });

        // Canonicalize the module tree
        {
            let canonicalization_span =
                tracing::debug_span!("pyo3_bindgen.generate.phase", phase = "canonicalization",);
            let _phase = canonicalization_span.enter();
            self.canonicalize()?;
        }
        tracing::debug!(modules = self.modules.len(), "module tree canonicalized");

        // Imported-module fingerprints describe the inspected Python input, not a
        // generation optimization. Snapshot them before live inheritance deduplication
        // removes re-emitted members, then reuse the same immutable values for both the
        // adaptive candidate and its flat fallback.
        let input_hashes = {
            let fingerprint_span = tracing::debug_span!(
                "pyo3_bindgen.generate.phase",
                phase = "input_fingerprinting",
            );
            let _phase = fingerprint_span.enter();
            self.snapshot_input_hashes()?
        };

        // Preserve the canonical flat model before the adaptive live pass mutates class
        // hierarchies. If the heuristic elects to deduplicate, the exact formatted
        // candidate sizes are compared below and the flat model wins ties or growth.
        let flat_candidate = (!self.uses_external_ir()
            && self.cfg.deduplicate_inherited_members
            && self.cfg.generate_classes)
            .then(|| self.clone());

        // External-IR path: complete each class's ancestor list so the IR author only
        // has to supply direct bases. The supertrait/ancestor-impl/upcast emission
        // expects the full transitive closure.
        if self.uses_external_ir() {
            self.expand_ir_base_closures()?;
        } else if self.cfg.deduplicate_inherited_members && self.cfg.generate_classes {
            // Deduplicated live path: Python's `__mro__` already gave each class its full
            // ancestor closure at parse time, so no C3 expansion is needed here -- only
            // reconcile the captured hierarchy against the set of generated classes and
            // drop members reachable through an in-scope ancestor's supertrait. Gated on
            // `generate_classes` so a classes-disabled build marks no participants and thus
            // emits no (otherwise dead) root-support block -- mirroring `has_any_class`.
            self.deduplicate_live_inheritance();
        }
        let used_live_dedup = self.has_any_dedup_participant();
        let candidate = self.generate_canonicalized(options, &input_hashes);
        let result = if let Some(mut flat) = flat_candidate.filter(|_| used_live_dedup) {
            // A heuristic keeps the common non-beneficial case cheap. Once it elects to
            // deduplicate, compare the exact canonical Rust bytes against the preserved flat
            // model. This makes the public strict-size-win guarantee authoritative even for
            // unusually long module/class names or signatures that defeat a fixed cost model.
            flat.cfg.deduplicate_inherited_members = false;
            let flat = flat.generate_canonicalized(options, &input_hashes);
            select_live_candidate(candidate, flat, |generated| {
                Ok(crate::RustArtifact::from_tokens(generated.tokens.clone())?.len())
            })
        } else {
            candidate
        };

        let result = if self.cfg.strict_completeness && !self.uses_external_ir() {
            match result {
                Ok(generated) => {
                    let submodule_counts =
                        discovery_counts(&generated.report.diagnostics, "submodule");
                    let dependency_counts =
                        discovery_counts(&generated.report.diagnostics, "dependency");
                    if submodule_counts[2] > 0 || dependency_counts[2] > 0 {
                        Err(PyBindgenError::CodegenError(format!(
                            "strict completeness failed: submodule={};dependency={}",
                            discovery_summary_message(submodule_counts),
                            discovery_summary_message(dependency_counts),
                        )))
                    } else {
                        Ok(generated)
                    }
                }
                Err(error) => Err(error),
            }
        } else {
            result
        };

        match &result {
            Ok(generated) => tracing::info!(
                modules = generated.report.modules.len(),
                diagnostics = generated.report.diagnostics.len(),
                warnings = generated.report.warning_count(),
                errors = generated.report.error_count(),
                "generation completed"
            ),
            Err(error) => tracing::error!(error = %error, "generation failed"),
        }
        result
    }

    /// Generate tokens and a report from an already-canonicalized module tree.
    fn generate_canonicalized(
        &self,
        options: GenerationOptions,
        input_hashes: &HashMap<Path, String>,
    ) -> Result<GeneratedBindings> {
        self.validate_root_type_namespace()?;

        // Select the import-resolution mode. The external-IR path resolves imports
        // purely against the set of module paths known to the IR (no `pyo3`).
        let all_module_paths = if self.uses_external_ir() {
            self.collect_module_paths()
        } else {
            // The live path never reads this set; skip the tree walk and per-module
            // `Path` clones it would otherwise cost on every generation.
            HashSet::default()
        };
        let import_mode = if self.uses_external_ir() {
            ImportMode::Static(&all_module_paths)
        } else if self.cfg.deduplicate_inherited_members {
            // Live introspection, but emit the compact deduplicated object model
            // (supertrait inheritance) rather than redeclaring every inherited member
            // on each subclass.
            ImportMode::LiveDeduped
        } else {
            ImportMode::Live
        };
        let import_mode_name = match &import_mode {
            ImportMode::Live => "live_flat",
            ImportMode::LiveDeduped => "live_deduplicated",
            ImportMode::Static(_) => "static_external_ir",
        };
        let candidate_span = tracing::debug_span!(
            "pyo3_bindgen.generate.candidate",
            import_mode = import_mode_name,
        );
        let _candidate = candidate_span.enter();

        // Generate the bindings for all modules. Include every qualified import alias
        // globally: annotations in a third module may name `pkg.WidgetAlias` without
        // re-importing that alias locally.
        let GeneratedTypeIndex {
            paths: all_types,
            non_newtype_paths: enum_types,
        } = self.get_all_types_with_import_aliases(&import_mode)?;
        // Global class registry (full Python path -> its `Class`), the member-carrying
        // counterpart to `all_types`. The inherent-forwarder diamond resolution needs the
        // ancestor member lists, which `all_types` discards; threaded down the same path so
        // rule (b) can resolve a colliding name against ancestors in ANY module, not just
        // the owning one.
        let all_classes = self.get_all_classes();
        // `enum_types` also includes qualified aliases of every generated base that is
        // not a class newtype (enums and type-vars), keeping aliased type resolution
        // kind-aware.
        // The generic wrapper is an external-IR extension. Compute this once and
        // thread the exact emission decision through module lowering so the synthetic
        // local-type key can never exist without its root definition (or overwrite a
        // user class named `PyCollection` when no wrapper is emitted).
        let emit_collection_wrapper = self.uses_external_ir() && self.has_any_collection();
        let mut generation_diagnostics = Vec::new();
        let mut generation_stats = GenerationStats::with_input_hashes(input_hashes.clone());
        let module_tokens: proc_macro2::TokenStream = {
            let mut generation_state =
                GenerationState::new(&mut generation_diagnostics, &mut generation_stats);
            self.modules
                .iter()
                .map(|module| {
                    module.generate(
                        &self.cfg,
                        &self.modules,
                        &all_types,
                        &all_classes,
                        &enum_types,
                        emit_collection_wrapper,
                        &import_mode,
                        &mut generation_state,
                    )
                })
                .collect::<Result<_>>()?
        };

        // Deduplicated object model (external-IR path and the default live path): emit
        // the synthetic universal base trait (plus the generic type marker and the
        // dotted-path resolver) exactly once, at the generated root (sibling of the
        // top-level modules); per-class supertrait bounds and impls resolve it via a
        // module-relative path. Emitted when at least one class exists *or* a collection
        // type is used. The generic `PyCollection<T>` wrapper is emitted only when a
        // collection type is actually used (external-IR only), so a class-only module
        // does not carry it as dead code. The non-deduplicated live path
        // (`deduplicate_inherited_members = false`) emits none of this support.
        // The `PyCollection<T>` wrapper is only wired up on the external-IR path (the live
        // path always lowers `Type::Collection` to `Bound<PyAny>` -- see the IR-gated
        // local-type key in `module.rs`), so `has_any_collection` only forces root support
        // for external IR. On the live path root support rides solely on there being a
        // deduplication participant, keeping a collection-annotated but participant-free
        // live module byte-identical to its non-deduplicated build.
        let emit_root_support = (self.uses_external_ir()
            && (self.has_any_class() || emit_collection_wrapper))
            || self.has_any_dedup_participant();
        let tokens = if emit_root_support {
            let mut tokens = crate::syntax::class::generate_root_trait();
            if emit_collection_wrapper {
                tokens.extend(crate::syntax::class::generate_collection_wrapper());
            }
            tokens.extend(module_tokens);
            tokens
        } else {
            module_tokens
        };

        let report =
            self.report_for_tokens(&tokens, generation_diagnostics, &generation_stats, options)?;
        Ok(GeneratedBindings { tokens, report })
    }

    fn snapshot_input_hashes(&self) -> Result<HashMap<Path, String>> {
        fn collect(modules: &[Module], hashes: &mut HashMap<Path, String>) -> Result<()> {
            for module in modules {
                hashes.insert(module.name.clone(), module.input_hash()?);
                collect(&module.submodules, hashes)?;
            }
            Ok(())
        }

        let mut hashes = HashMap::default();
        collect(&self.modules, &mut hashes)?;
        Ok(hashes)
    }

    /// Whether any module (recursively) defines at least one class. Gates emission of
    /// the synthetic universal base trait on the external-IR path.
    fn has_any_class(&self) -> bool {
        fn any_class(modules: &[Module], traverse_submodules: bool) -> bool {
            modules.iter().any(|module| {
                !module.classes.is_empty()
                    || (traverse_submodules && any_class(&module.submodules, traverse_submodules))
            })
        }
        self.cfg.generate_classes && any_class(&self.modules, self.cfg.traverse_submodules)
    }

    /// Whether any generated class (recursively) uses the deduplicated object model and
    /// thus references the synthetic root trait. On the adaptive live path a module whose
    /// classes are all isolated (flat) needs no root trait, so it stays byte-identical to
    /// the non-deduplicated output.
    fn has_any_dedup_participant(&self) -> bool {
        fn any_participant(modules: &[Module], traverse_submodules: bool) -> bool {
            modules.iter().any(|module| {
                module
                    .classes
                    .iter()
                    .any(crate::syntax::Class::is_dedup_participant)
                    || (traverse_submodules
                        && any_participant(&module.submodules, traverse_submodules))
            })
        }
        any_participant(&self.modules, self.cfg.traverse_submodules)
    }

    /// Whether any module (recursively) uses a collection-protocol type that lowers to
    /// the generic `PyCollection<T>` wrapper. Gates emission of that wrapper on the
    /// external-IR path even when no class exists.
    fn has_any_collection(&self) -> bool {
        self.modules
            .iter()
            .any(|module| module.mentions_enabled_collection(&self.cfg))
    }

    fn validate_root_type_namespace(&self) -> Result<()> {
        let mut symbols = crate::syntax::naming::SymbolTable::new("type");
        // Reserve the emitted root-support type names whenever root support is emitted:
        // on the external-IR path (any class or collection) OR on the live path once a
        // class participates in deduplication. Kept in lock-step with `emit_root_support`
        // so a Python module literally named `PyObjectBase`/`PyTypeMarker` over a
        // deduplicating hierarchy is rejected here rather than silently emitting a
        // colliding `pub trait` + `pub mod` at the crate root (E0428).
        if (self.uses_external_ir() && (self.has_any_class() || self.has_any_collection()))
            || self.has_any_dedup_participant()
        {
            for generated_name in [
                crate::syntax::class::ROOT_TRAIT_NAME,
                crate::syntax::class::PY_TYPE_MARKER_NAME,
            ] {
                symbols.register(generated_name, "generated root support")?;
            }
        }
        // `PyCollection` is emitted only when a collection type is actually used, so its
        // name is reserved only then -- otherwise a class-only IR containing a user type
        // named `PyCollection` would be falsely rejected for a wrapper never emitted.
        if self.uses_external_ir() && self.has_any_collection() {
            symbols.register(
                crate::syntax::class::COLLECTION_WRAPPER_NAME,
                "generated root support",
            )?;
        }
        for module in &self.modules {
            if let Some(ident) = crate::syntax::naming::rust_ident(
                module.name.name(),
                crate::syntax::naming::SymbolKind::Module,
            ) {
                symbols.register(&ident.to_string(), module.name.to_py())?;
            }
        }
        Ok(())
    }

    /// Collect every module name (recursively, including submodules) into a set,
    /// used by the external-IR path to resolve imports without a live interpreter.
    fn collect_module_paths(&self) -> HashSet<Path> {
        fn collect(modules: &[Module], paths: &mut HashSet<Path>) {
            for module in modules {
                paths.insert(module.name.clone());
                collect(&module.submodules, paths);
            }
        }
        let mut paths = HashSet::default();
        collect(&self.modules, &mut paths);
        paths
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
        let output_path = output_path.as_ref();
        // `report.outputs` is replaced with the written-file entry below, so the
        // token-stream hash would be computed only to be thrown away.
        let GeneratedBindings { tokens, mut report } =
            self.generate_with_report_inner(GenerationOptions {
                token_stream_metadata: false,
            })?;
        let artifact = crate::RustArtifact::from_tokens(tokens)?;
        artifact.write(output_path)?;
        report.outputs = vec![OutputMetadata::from_path_bytes(
            "file",
            Some(output_path),
            artifact.bytes(),
        )];
        Ok(report)
    }

    fn parse_dependencies(&mut self) -> Result<()> {
        fn collect_origins(modules: &[Module], origins: &mut Vec<String>) {
            for module in modules {
                for import in &module.imports {
                    if import.is_external() {
                        origins.push(import.origin.to_py());
                    }
                }
                collect_origins(&module.submodules, origins);
            }
        }

        let mut external_imports = Vec::new();
        collect_origins(&self.modules, &mut external_imports);
        external_imports.sort_unstable();
        external_imports.dedup();
        if external_imports.iter().any(String::is_empty) {
            return Err(PyBindgenError::CodegenError(
                "cannot resolve an empty external import origin".to_owned(),
            ));
        }

        let requested_dependencies = external_imports.len();
        let modules_before = self.modules.len();
        tracing::debug!(
            requested_dependencies,
            "discovering live Python dependencies"
        );

        // Parse the external imports and add them to the module tree
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        let result = pyo3::Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(
                py,
                suppress_stdout,
                suppress_stderr,
                || {
                    crate::runtime_sentinels::prime(py)?;
                    crate::runtime_sentinels::with_restored(py, || {
                        // Multiple imported item origins can resolve to the same containing
                        // module. Parse each module once so its recursive submodule facts are
                        // not duplicated, while retaining one final dependency outcome for
                        // every original origin. Cache failures too; retrying the same module
                        // would make counts depend on origin multiplicity.
                        let mut resolved_modules: HashMap<String, Option<String>> = self
                            .modules
                            .iter()
                            .map(|module| (module.name.to_py(), None))
                            .collect();
                        for origin in &external_imports {
                            self.dependency_diagnostics.push(GenerationDiagnostic::info(
                                "discovery_dependency_attempted",
                                origin,
                                format!("Attempting to discover dependency '{origin}'."),
                            ));

                            let origin_path = Path::from_py(origin);
                            let Some(root) = origin_path.root() else {
                                self.dependency_diagnostics.push(dependency_outcome(
                                    origin,
                                    "skipped",
                                    "Dependency origin is empty and cannot be imported.",
                                ));
                                continue;
                            };

                            let mut last_module = match py.import(root.to_py().as_str()) {
                                Ok(module) => module,
                                Err(error) => {
                                    self.dependency_diagnostics.push(dependency_outcome(
                                        origin,
                                        "failed",
                                        format!(
                                            "Could not import dependency root '{}': {error}",
                                            root
                                        ),
                                    ));
                                    continue;
                                }
                            };

                            let mut truncation = None;
                            for (index, path) in origin_path.iter().enumerate().skip(1) {
                                let is_final = index + 1 == origin_path.len();
                                match last_module.getattr(path.as_py()) {
                                    Ok(attr) => match attr.cast_into::<pyo3::types::PyModule>() {
                                        Ok(module) => last_module = module,
                                        Err(error) if !is_final => {
                                            truncation = Some(format!(
                                            "Intermediate dependency segment '{}' under '{}' is not a module: {error}",
                                            path.as_py(),
                                            last_module
                                                .name()
                                                .map(|name| name.to_string())
                                                .unwrap_or_else(|_| "<unknown>".to_owned()),
                                        ));
                                            break;
                                        }
                                        Err(_) => {
                                            // A final class/function/value is a normal dependency
                                            // origin; the containing module is what can be emitted.
                                        }
                                    },
                                    Err(error) if !is_final => {
                                        truncation = Some(format!(
                                        "Could not resolve intermediate dependency segment '{}' under '{}': {error}",
                                        path.as_py(),
                                        last_module
                                            .name()
                                            .map(|name| name.to_string())
                                            .unwrap_or_else(|_| "<unknown>".to_owned()),
                                    ));
                                        break;
                                    }
                                    Err(_) => {
                                        // A missing final item does not make its module prefix
                                        // incomplete; only failed intermediate segments truncate.
                                    }
                                }
                            }

                            let module_name =
                                match last_module.name() {
                                    Ok(name) => {
                                        let name = name.to_string();
                                        if !name.is_empty() {
                                            name
                                        } else {
                                            self.dependency_diagnostics.push(dependency_outcome(
                                                origin,
                                                "skipped",
                                                "Resolved dependency has no module name.",
                                            ));
                                            continue;
                                        }
                                    }
                                    Err(error) => {
                                        self.dependency_diagnostics.push(dependency_outcome(
                                    origin,
                                    "skipped",
                                    format!("Could not inspect resolved dependency name: {error}"),
                                ));
                                        continue;
                                    }
                                };

                            let module_origin = Path::from_py(
                                &last_module
                                    .getattr(pyo3::intern!(py, "__module__"))
                                    .map(|value| value.to_string())
                                    .unwrap_or_default(),
                            );
                            if !self.cfg.is_attr_allowed(
                                &Ident::from_py(&module_name),
                                &module_origin,
                                &py.get_type::<pyo3::types::PyModule>(),
                            ) {
                                self.dependency_diagnostics.push(dependency_outcome(
                                origin,
                                "skipped",
                                format!(
                                    "Resolved dependency module '{module_name}' was excluded by configuration policy."
                                ),
                            ));
                                continue;
                            }

                            if let Some(previous_failure) = resolved_modules.get(&module_name) {
                                match previous_failure {
                                Some(detail) => self.dependency_diagnostics.push(
                                    dependency_outcome(
                                        origin,
                                        "failed",
                                        format!(
                                            "Dependency module '{module_name}' previously failed to parse: {detail}"
                                        ),
                                    ),
                                ),
                                None => match truncation {
                                    Some(detail) => self.dependency_diagnostics.push(
                                        dependency_outcome(origin, "truncated", detail),
                                    ),
                                    None => self.dependency_diagnostics.push(dependency_outcome(
                                        origin,
                                        "emitted",
                                        format!(
                                            "Dependency origin '{origin}' uses already-emitted module '{module_name}'."
                                        ),
                                    )),
                                },
                            }
                                continue;
                            }

                            match Module::parse(&self.cfg, &last_module) {
                                Ok(module) => {
                                    self.modules.push(module);
                                    resolved_modules.insert(module_name.clone(), None);
                                    match truncation {
                                    Some(detail) => self
                                        .dependency_diagnostics
                                        .push(dependency_outcome(origin, "truncated", detail)),
                                    None => self.dependency_diagnostics.push(dependency_outcome(
                                        origin,
                                        "emitted",
                                        format!(
                                            "Dependency origin '{origin}' was emitted from module '{module_name}'."
                                        ),
                                    )),
                                }
                                }
                                Err(error) => {
                                    let detail = format!(
                                    "Could not parse dependency module '{module_name}': {error}"
                                );
                                    resolved_modules
                                        .insert(module_name.clone(), Some(detail.clone()));
                                    self.dependency_diagnostics
                                        .push(dependency_outcome(origin, "failed", detail));
                                }
                            }
                        }
                        Ok(())
                    })
                },
            )
        });
        if result.is_ok() {
            tracing::debug!(
                requested_dependencies,
                registered_dependencies = self.modules.len().saturating_sub(modules_before),
                "live Python dependency discovery completed"
            );
        }
        result
    }

    fn canonicalize(&mut self) -> Result<()> {
        // Canonicalize the module tree, such that no submodules remain at the top-level
        // Example: If `mod.submod.subsubmod` is currently top-level, it will be embedded as submodule into `mod.submod`
        //          and `mod.submod` will be embedded in top-level `mod`

        // External-IR path: stay fully `pyo3`-free and preserve caller order.
        // For well-formed IR (single-segment top-level names) the wrapping branch
        // never fires; the python-free `Module::empty_local` keeps it safe regardless.
        if self.uses_external_ir() {
            self.modules.iter_mut().for_each(|module| {
                if module.name.len() > 1 {
                    *module =
                        (0..module.name.len() - 1)
                            .rev()
                            .fold(module.clone(), |package, i| {
                                let name = Path::from(&module.name[0..=i]);
                                let mut parent_package = Module::empty_local(name);
                                parent_package.submodules.push(package);
                                parent_package
                            });
                }
            });
            // Collapse the synthetic parent packages that wrapping just produced (e.g.
            // top-level `pkg.a` and `pkg.b` both yield a `pkg` root) so the tree does
            // not emit duplicate `pub mod`s. Uses an order-preserving merge rather than
            // `merge_duplicate_modules` (which sorts) so caller order is honored.
            self.modules = Self::merge_modules_ordered(std::mem::take(&mut self.modules))?;
            return Ok(());
        }

        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        pyo3::Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(
                py,
                suppress_stdout,
                suppress_stderr,
                || {
                    for module in &mut self.modules {
                        if module.name.len() > 1 {
                            let module_name = module.name.clone();
                            *module = (0..module_name.len() - 1).rev().try_fold(
                                module.clone(),
                                |package, i| {
                                    let name = Path::from(&module_name[0..=i]);
                                    let mut parent_package = Module::empty(py, name)?;
                                    parent_package.submodules.push(package);
                                    Ok::<_, PyBindgenError>(parent_package)
                                },
                            )?;
                        }
                    }
                    Ok(())
                },
            )
        })?;

        // Merge duplicate modules in the tree
        self.merge_duplicate_modules();
        Ok(())
    }

    fn merge_duplicate_modules(&mut self) {
        fn get_duplicate_modules(modules: &mut [Module]) -> Vec<std::ops::Range<usize>> {
            modules.sort_by(|a, b| a.name.cmp(&b.name));
            let mut i = 0;
            let mut duplicates = Vec::new();
            while i < modules.len() {
                let name = modules[i].name.clone();
                let span = modules
                    .iter()
                    .skip(i)
                    .take_while(|module| module.name == name)
                    .count();
                if span > 1 {
                    duplicates.push(i..i + span);
                }
                i += span;
            }
            duplicates
        }

        fn merge_duplicate_submodules_recursive(input: &[Module]) -> Module {
            Module {
                prelude: input
                    .iter()
                    .flat_map(|module| module.prelude.iter().cloned())
                    .unique()
                    .collect(),
                imports: input
                    .iter()
                    .flat_map(|module| module.imports.iter().cloned())
                    .unique()
                    .collect(),
                submodules: {
                    let mut submodules =
                        input.iter().fold(Vec::default(), |mut submodule, module| {
                            submodule.extend(module.submodules.iter().cloned());
                            submodule
                        });
                    get_duplicate_modules(&mut submodules)
                        .into_iter()
                        .rev()
                        .for_each(|range| {
                            submodules[range.start] =
                                merge_duplicate_submodules_recursive(&submodules[range.clone()]);
                            submodules.drain(range.start + 1..range.end);
                        });
                    submodules
                },
                enums: input
                    .iter()
                    .flat_map(|module| module.enums.iter().cloned())
                    .unique()
                    .collect(),
                classes: input
                    .iter()
                    .flat_map(|module| module.classes.iter().cloned())
                    .unique()
                    .collect(),
                functions: input
                    .iter()
                    .flat_map(|module| module.functions.iter().cloned())
                    .unique()
                    .collect(),
                type_vars: input
                    .iter()
                    .flat_map(|module| module.type_vars.iter().cloned())
                    .unique()
                    .collect(),
                properties: input
                    .iter()
                    .flat_map(|module| module.properties.iter().cloned())
                    .unique()
                    .collect(),
                diagnostics: input
                    .iter()
                    .flat_map(|module| module.diagnostics.iter().cloned())
                    .collect(),
                ..input[0].clone()
            }
        }

        get_duplicate_modules(&mut self.modules)
            .into_iter()
            .rev()
            .for_each(|range| {
                self.modules[range.start] =
                    merge_duplicate_submodules_recursive(&self.modules[range.clone()]);
                self.modules.drain(range.start + 1..range.end);
            });
    }

    /// Order-preserving merge of same-named sibling modules (external-IR path).
    ///
    /// Unlike [`Self::merge_duplicate_modules`] — which sorts by name and is used by
    /// the live path — this keeps first-seen order so the caller-supplied module
    /// layout is honored. It collapses only genuinely duplicate names (the synthetic
    /// parent packages produced by wrapping dotted top-level names), concatenating
    /// their members in order and recursing into the combined submodule list.
    fn merge_modules_ordered(modules: Vec<Module>) -> Result<Vec<Module>> {
        let mut order: Vec<Path> = Vec::new();
        let mut groups: HashMap<Path, Vec<Module>> = HashMap::default();
        for module in modules {
            if !groups.contains_key(&module.name) {
                order.push(module.name.clone());
            }
            groups.entry(module.name.clone()).or_default().push(module);
        }

        order
            .into_iter()
            .map(|name| {
                let mut group = groups.remove(&name).unwrap_or_else(|| unreachable!());
                if group.len() == 1 {
                    let mut only = group.pop().unwrap_or_else(|| unreachable!());
                    only.submodules = Self::merge_modules_ordered(only.submodules)?;
                    if only.is_synthetic_external_ir_parent {
                        let synthetic_input_hash = only.ir_input_hash.clone().ok_or_else(|| {
                            PyBindgenError::CodegenError(format!(
                                "synthetic external-IR parent '{}' has no input hash",
                                only.name
                            ))
                        })?;
                        only.ir_input_hash = Some(Self::merged_external_ir_input_hash(
                            &only,
                            &synthetic_input_hash,
                        )?);
                    }
                    Ok(only)
                } else {
                    // Synthetic wrappers carry no authored scalar metadata. When an
                    // explicit parent also exists, it must own docstring, package state,
                    // source metadata, and external-IR provenance regardless of whether
                    // the dotted child appeared before or after it in caller order.
                    let authored = group
                        .iter()
                        .find(|module| !module.is_synthetic_external_ir_parent)
                        .unwrap_or(&group[0]);
                    let mut merged = authored.clone();
                    let node_input_hash = merged.ir_input_hash.clone().ok_or_else(|| {
                        PyBindgenError::CodegenError(format!(
                            "external-IR module '{}' has no input hash",
                            merged.name
                        ))
                    })?;
                    merged.submodules = Vec::new();
                    merged.classes = Vec::new();
                    merged.enums = Vec::new();
                    merged.functions = Vec::new();
                    merged.properties = Vec::new();
                    merged.type_vars = Vec::new();
                    merged.prelude = Vec::new();
                    merged.imports = Vec::new();
                    merged.diagnostics = Vec::new();
                    for module in &group {
                        merged.submodules.extend(module.submodules.iter().cloned());
                        merged.classes.extend(module.classes.iter().cloned());
                        merged.enums.extend(module.enums.iter().cloned());
                        merged.functions.extend(module.functions.iter().cloned());
                        merged.properties.extend(module.properties.iter().cloned());
                        merged.type_vars.extend(module.type_vars.iter().cloned());
                        merged.prelude.extend(module.prelude.iter().cloned());
                        merged.imports.extend(module.imports.iter().cloned());
                        merged
                            .diagnostics
                            .extend(module.diagnostics.iter().cloned());
                    }
                    // Recurse so duplicate submodule names nested under the merged
                    // package are collapsed too.
                    merged.submodules = Self::merge_modules_ordered(merged.submodules)?;
                    merged.ir_input_hash = Some(Self::merged_external_ir_input_hash(
                        &merged,
                        &node_input_hash,
                    )?);
                    Ok(merged)
                }
            })
            .collect()
    }

    fn merged_external_ir_input_hash(module: &Module, node_input_hash: &str) -> Result<String> {
        let submodules = module
            .submodules
            .iter()
            .map(|submodule| {
                let input_hash = submodule.ir_input_hash.as_deref().ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external-IR submodule '{}' has no input hash",
                        submodule.name
                    ))
                })?;
                Ok(MergedExternalIrSubmodule {
                    module: &submodule.name,
                    input_hash,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let fingerprint = MergedExternalIrFingerprint {
            kind: MERGED_EXTERNAL_IR_FINGERPRINT_KIND,
            module: &module.name,
            node_input_hash,
            submodules,
        };
        let bytes = serde_json::to_vec(&fingerprint).map_err(|error| {
            PyBindgenError::CodegenError(format!(
                "failed to serialize merged external-IR fingerprint for '{}': {error}",
                module.name
            ))
        })?;
        Ok(crate::report::stable_hash(bytes))
    }

    /// Expand every IR class's `base_classes` to its full ancestor closure in C3
    /// linearization (Python MRO) order (cycle-guarded, deduplicated). Lets an IR
    /// author supply only the direct bases: the emission of supertrait bounds, empty
    /// ancestor impls, and zero-cost upcasts requires every ancestor to be present, so
    /// a partial list would otherwise leave an ancestor trait unimplemented (compile
    /// error). The nearest-first MRO order additionally lets the inherent-forwarder
    /// diamond winner match Python's method resolution exactly.
    fn expand_ir_base_closures(&mut self) -> Result<()> {
        // Full class path -> its author-supplied direct base paths.
        let mut direct: HashMap<Path, Vec<Path>> = HashMap::default();
        fn collect_direct(modules: &[Module], direct: &mut HashMap<Path, Vec<Path>>) {
            for module in modules {
                for class in &module.classes {
                    direct.insert(class.name.clone(), class.direct_base_classes.clone());
                }
                collect_direct(&module.submodules, direct);
            }
        }
        collect_direct(&self.modules, &mut direct);

        // C3 linearization -- Python's MRO. Validation has already rejected cycles
        // and inconsistent hierarchies. Keep this fallible so internal drift returns
        // a normal generation error rather than panicking or silently changing MRO.
        fn merge(mut sequences: Vec<Vec<Path>>, class: &Path) -> Result<Vec<Path>> {
            let mut result = Vec::new();
            loop {
                sequences.retain(|sequence| !sequence.is_empty());
                if sequences.is_empty() {
                    return Ok(result);
                }
                let head = sequences
                    .iter()
                    .map(|sequence| &sequence[0])
                    .find(|candidate| {
                        !sequences
                            .iter()
                            .any(|sequence| sequence[1..].contains(candidate))
                    })
                    .cloned()
                    .ok_or_else(|| {
                        PyBindgenError::CodegenError(format!(
                            "class hierarchy for '{class}' has no consistent Python C3 method resolution order"
                        ))
                    })?;
                for sequence in &mut sequences {
                    if sequence.first() == Some(&head) {
                        sequence.remove(0);
                    }
                }
                result.push(head);
            }
        }

        fn linearize_all(direct: &HashMap<Path, Vec<Path>>) -> Result<HashMap<Path, Vec<Path>>> {
            let mut memo: HashMap<Path, Vec<Path>> = HashMap::default();
            for root in direct.keys() {
                if memo.contains_key(root) {
                    continue;
                }
                let mut stack = vec![(root.clone(), false)];
                while let Some((class, expanded)) = stack.pop() {
                    if memo.contains_key(&class) {
                        continue;
                    }
                    let bases = direct.get(&class).cloned().unwrap_or_default();
                    if !expanded {
                        stack.push((class, true));
                        for base in bases.iter().rev() {
                            if !memo.contains_key(base) {
                                stack.push((base.clone(), false));
                            }
                        }
                        continue;
                    }
                    let mut sequences = bases
                        .iter()
                        .map(|base| {
                            memo.get(base).cloned().ok_or_else(|| {
                                PyBindgenError::CodegenError(format!(
                                    "base '{base}' of class '{class}' was not linearized"
                                ))
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if !bases.is_empty() {
                        sequences.push(bases);
                    }
                    let mut mro = vec![class.clone()];
                    mro.extend(merge(sequences, &class)?);
                    memo.insert(class, mro);
                }
            }
            Ok(memo)
        }

        fn apply(modules: &mut [Module], memo: &HashMap<Path, Vec<Path>>) -> Result<()> {
            for module in modules.iter_mut() {
                for class in module.classes.iter_mut() {
                    let mut mro = memo.get(&class.name).cloned().ok_or_else(|| {
                        PyBindgenError::CodegenError(format!(
                            "class '{}' has no computed method resolution order",
                            class.name
                        ))
                    })?;
                    // `base_classes` is the ancestor closure only; drop the class head.
                    if !mro.is_empty() {
                        mro.remove(0);
                    }
                    class.base_classes = mro;
                }
                apply(&mut module.submodules, memo)?;
            }
            Ok(())
        }
        let memo = linearize_all(&direct)?;
        apply(&mut self.modules, &memo)?;
        Ok(())
    }

    /// Deduplicated live path: filter every class's parse-captured hierarchy to the
    /// in-scope generated class newtypes and drop members that an in-scope ancestor
    /// already carries on its `*Methods` supertrait. Reuses the same supertrait / empty
    /// ancestor-impl / upcast emission as the external-IR path; see
    /// `Class::deduplicate_inherited`.
    fn deduplicate_live_inheritance(&mut self) {
        // Every generated class newtype path (the resolution target of a supertrait bound
        // / ancestor impl). A base or member-owner outside this set is out of scope and
        // stays redeclared. Only classes whose name yields a valid Rust identifier are
        // actually emitted (`Class::generate` skips the rest), so a class that would be
        // skipped is excluded here too -- otherwise a descendant could drop members it
        // inherited from an un-nameable ancestor that emits no trait to inherit through.
        let mut class_paths: HashSet<Path> = HashSet::default();
        fn collect(modules: &[Module], traverse_submodules: bool, out: &mut HashSet<Path>) {
            for module in modules {
                for class in &module.classes {
                    if crate::syntax::naming::rust_ident(
                        class.name.name(),
                        crate::syntax::naming::SymbolKind::Class,
                    )
                    .is_some()
                    {
                        out.insert(class.name.clone());
                    }
                }
                if traverse_submodules {
                    collect(&module.submodules, traverse_submodules, out);
                }
            }
        }
        collect(
            &self.modules,
            self.cfg.traverse_submodules,
            &mut class_paths,
        );

        // Phase 1: filter each class's captured hierarchy to the in-scope classes and
        // record, in a stable order, the stats the per-component cost model needs. Members
        // are NOT dropped yet -- only classes whose whole component is deduplicated may
        // drop them (a flat class has no supertrait to inherit through).
        struct ClassStat {
            path: Path,
            saving: i64,
            own: usize,
            ancestors: usize,
            bases: Vec<Path>,
        }
        let mut stats: Vec<ClassStat> = Vec::new();
        fn gather(
            modules: &mut [Module],
            class_paths: &HashSet<Path>,
            cfg: &crate::Config,
            stats: &mut Vec<ClassStat>,
        ) {
            for module in modules.iter_mut() {
                for class in module.classes.iter_mut() {
                    let (dropped_units, saving) =
                        class.filter_bases_report_droppable(class_paths, cfg);
                    stats.push(ClassStat {
                        path: class.name.clone(),
                        // Estimated bytes the flat model would re-emit for the members this
                        // class would drop -- the direct saving of deduplicating it.
                        saving,
                        // Members that survive deduplication -- each still costs an inherent
                        // forwarder (two for a mutable property). `forwarder_units` is the
                        // pre-drop total (members are only removed later, for deduplicated
                        // components), so subtract the dropped units.
                        own: class.forwarder_units() - dropped_units,
                        ancestors: class.ancestor_count(),
                        bases: class.base_class_paths().to_vec(),
                    });
                }
                if cfg.traverse_submodules {
                    gather(&mut module.submodules, class_paths, cfg, stats);
                }
            }
        }
        gather(&mut self.modules, &class_paths, &self.cfg, &mut stats);

        // Removing an out-of-scope direct base must not sever the Rust trait hierarchy.
        // Build the minimal in-scope ancestor frontier for each class: retain an ancestor
        // exactly when no nearer in-scope ancestor already inherits it. This promotes a
        // generated grandparent across any omitted intermediate, preserves independent
        // multiple-inheritance branches, and removes redundant transitive supertraits.
        let ancestor_sets: HashMap<Path, HashSet<Path>> = stats
            .iter()
            .map(|stat| (stat.path.clone(), stat.bases.iter().cloned().collect()))
            .collect();
        let effective_direct_bases: HashMap<Path, Vec<Path>> = stats
            .iter()
            .map(|stat| {
                let bases = stat
                    .bases
                    .iter()
                    .filter(|base| {
                        !stat.bases.iter().any(|nearer| {
                            nearer != *base
                                && ancestor_sets
                                    .get(nearer)
                                    .is_some_and(|ancestors| ancestors.contains(*base))
                        })
                    })
                    .cloned()
                    .collect();
                (stat.path.clone(), bases)
            })
            .collect();

        // Union-find over class indices: union each class with each of its in-scope bases
        // so one inheritance component ends up under a single representative.
        let index: HashMap<Path, usize> = stats
            .iter()
            .enumerate()
            .map(|(i, stat)| (stat.path.clone(), i))
            .collect();
        let mut parent: Vec<usize> = (0..stats.len()).collect();
        fn find(parent: &mut [usize], mut node: usize) -> usize {
            while parent[node] != node {
                parent[node] = parent[parent[node]];
                node = parent[node];
            }
            node
        }
        for (i, stat) in stats.iter().enumerate() {
            for base in &stat.bases {
                if let Some(&j) = index.get(base) {
                    let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                    if ri != rj {
                        parent[ri] = rj;
                    }
                }
            }
        }
        let roots: Vec<usize> = (0..stats.len()).map(|i| find(&mut parent, i)).collect();

        // Aggregate each component's estimated saving / own-member / ancestor totals and
        // class count.
        let mut totals: HashMap<usize, (i64, usize, usize, usize)> = HashMap::default();
        for (i, stat) in stats.iter().enumerate() {
            let entry = totals.entry(roots[i]).or_default();
            entry.0 += stat.saving;
            entry.1 += stat.own;
            entry.2 += stat.ancestors;
            entry.3 += 1;
        }

        // Byte-scale cost of the deduplicated model, weighed against each component's
        // estimated saving (the flat re-emissions it removes, already byte-estimated per
        // member incl. docstrings) and the one-time root-support block. The costs are the
        // extra inherent forwarder per surviving own member, the per-ancestor empty impl +
        // two upcast impls, and the per-participant root/marker/repr term. Coarse
        // approximations -- a misestimate only costs some size, never correctness.
        const COST_PER_OWN: i64 = 140;
        const COST_PER_ANCESTOR: i64 = 415;
        // Per participant, the deduplicated model ADDS `#[repr(transparent)]`, the root-trait
        // impl and the marker impl, and REMOVES the three inherent
        // wrapper-boilerplate methods `bind`/`as_any`/`clone_ref` that only the flat model
        // still emits per class (`from_py_any` and `into_py_any` stay inherent under both
        // models, so they never enter this term). Measured on real formatted CLI output by
        // averaging, per module, the byte length of every `impl PyObjectBase for _` block,
        // every `impl PyTypeMarker for _` block and every `#[repr(transparent)]` line
        // (additions) against every inherent `#[inline] pub fn bind/as_any/clone_ref` block
        // on that module's flat classes (removals, same nesting depth):
        //   logging  623.8 added - 614.7 removed =  +9.1 B/participant (23 participants)
        //   email    694.7 added - 668.0 removed = +26.7 B/participant (14 participants)
        //   pathlib  547.0 added - 588.0 removed = -41.0 B/participant  (6 participants,
        //            removals taken from argparse's flat classes at the same depth --
        //            pathlib has no flat class of its own)
        // Participant-weighted mean +7.8 B. The additions grow with the `PY_CLASS` dotted
        // path while the removals do not, so the constant is set at the conservative (high)
        // end of the measured range rather than at the mean.
        const COST_PER_CLASS: i64 = 30;
        // `ROOT_SUPPORT_COST` (module scope, guarded by a drift test) is the generation-global
        // fixed cost of the root-support block; see its documentation.

        let component_net: HashMap<usize, i64> = totals
            .iter()
            .map(|(&root, &(saving, own, ancestors, count))| {
                let cost = COST_PER_OWN * own as i64
                    + COST_PER_ANCESTOR * ancestors as i64
                    + COST_PER_CLASS * count as i64;
                (root, saving - cost)
            })
            .collect();
        // Only components that individually shrink contribute; the root block is paid once
        // for all of them, so deduplicate every beneficial component iff their combined
        // saving beats it.
        let total_beneficial: i64 = component_net.values().copied().filter(|net| *net > 0).sum();
        let enable_dedup = total_beneficial > ROOT_SUPPORT_COST;
        let dedup_component: HashMap<usize, bool> = component_net
            .iter()
            .map(|(&root, &net)| (root, enable_dedup && net > 0))
            .collect();

        // Phase 2: for deduplicated components drop the inherited members; for every class
        // record its component's decision so `Class::generate` picks the right model.
        let decision: HashMap<Path, bool> = stats
            .iter()
            .enumerate()
            .map(|(i, stat)| (stat.path.clone(), dedup_component[&roots[i]]))
            .collect();
        fn apply(
            modules: &mut [Module],
            traverse_submodules: bool,
            decision: &HashMap<Path, bool>,
            effective_direct_bases: &HashMap<Path, Vec<Path>>,
        ) {
            for module in modules.iter_mut() {
                for class in module.classes.iter_mut() {
                    let deduplicate = decision.get(&class.name).copied().unwrap_or(false);
                    if deduplicate {
                        class.set_effective_direct_bases(
                            effective_direct_bases
                                .get(&class.name)
                                .cloned()
                                .unwrap_or_default(),
                        );
                        class.apply_inheritance_dedup();
                    }
                    class.set_dedup_participant(deduplicate);
                }
                if traverse_submodules {
                    apply(
                        &mut module.submodules,
                        traverse_submodules,
                        decision,
                        effective_direct_bases,
                    );
                }
            }
        }
        apply(
            &mut self.modules,
            self.cfg.traverse_submodules,
            &decision,
            &effective_direct_bases,
        );
    }

    fn get_all_types(&self) -> Vec<(Path, Path)> {
        fn get_types_recursive(input: &[Module], cfg: &Config) -> Vec<(Path, Path)> {
            let mut types = Vec::new();
            for module in input {
                if cfg.generate_classes {
                    types.extend(module.classes.iter().filter_map(|class| {
                        crate::syntax::naming::rust_path(
                            &class.name,
                            crate::syntax::naming::SymbolKind::Class,
                        )
                        .map(|rust_path| (class.name.clone(), rust_path))
                    }));
                }
                if cfg.generate_enums {
                    types.extend(module.enums.iter().filter_map(|py_enum| {
                        crate::syntax::naming::rust_path(
                            &py_enum.name,
                            crate::syntax::naming::SymbolKind::Enum,
                        )
                        .map(|rust_path| (py_enum.name.clone(), rust_path))
                    }));
                }
                // Type variables are declaration markers, not concrete conversion
                // targets: their generated aliases name `PyAny`, which cannot be used
                // directly as an owned return value or as `&PyAny` input. Keep their
                // annotations on the dynamic fallback instead of registering a local
                // type path that would produce uncompilable consumer code.
                if cfg.traverse_submodules {
                    types.extend(get_types_recursive(&module.submodules, cfg));
                }
            }
            types
        }

        get_types_recursive(&self.modules, &self.cfg)
            .into_iter()
            .unique_by(|(python_path, _)| python_path.clone())
            .collect()
    }

    fn get_all_types_with_import_aliases(
        &self,
        import_mode: &ImportMode<'_>,
    ) -> Result<GeneratedTypeIndex> {
        fn collect_imports<'a>(
            modules: &'a [Module],
            cfg: &Config,
            import_mode: &ImportMode<'_>,
            imports: &mut Vec<&'a Import>,
        ) {
            for module in modules {
                imports.extend(
                    module
                        .imports
                        .iter()
                        .filter(|import| Module::import_is_emitted(import, import_mode)),
                );
                if cfg.traverse_submodules {
                    collect_imports(&module.submodules, cfg, import_mode, imports);
                }
            }
        }

        let direct_types = self.get_all_types();
        let direct_non_newtypes = self.get_non_newtype_base_types();
        if !self.cfg.generate_imports {
            return Ok(GeneratedTypeIndex {
                paths: direct_types,
                non_newtype_paths: direct_non_newtypes,
            });
        }

        let mut all_types = direct_types.clone();
        let mut all_non_newtypes = direct_non_newtypes.clone();
        let mut imports = Vec::new();
        collect_imports(&self.modules, &self.cfg, import_mode, &mut imports);
        for import in imports {
            let Some((canonical_origin, _, _)) = Module::resolve_emitted_rust_path(
                &self.modules,
                &import.origin,
                &self.cfg,
                import_mode,
                &mut Vec::new(),
                &mut Vec::new(),
            )?
            else {
                // The owning module emits the user-facing unresolved-import
                // diagnostic. This global type-indexing pass only augments aliases.
                continue;
            };

            for (python_path, rust_path) in &direct_types {
                if python_path.starts_with(&canonical_origin) {
                    let suffix = Path::from(&python_path[canonical_origin.len()..]);
                    all_types.push((import.target.concat(&suffix), rust_path.clone()));
                }
            }
            for python_path in &direct_non_newtypes {
                if python_path.starts_with(&canonical_origin) {
                    let suffix = Path::from(&python_path[canonical_origin.len()..]);
                    all_non_newtypes.insert(import.target.concat(&suffix));
                }
            }
        }

        Ok(GeneratedTypeIndex {
            paths: all_types
                .into_iter()
                .unique_by(|(python_path, _)| python_path.clone())
                .collect(),
            non_newtype_paths: all_non_newtypes,
        })
    }

    /// Global registry mapping every generated class's full Python path to its
    /// [`crate::syntax::Class`],
    /// recursively across all modules. The member-carrying sibling of [`Self::get_all_types`]:
    /// that map keeps only `(python_path, rust_path)` pairs and discards the method/property
    /// lists that the inherent-forwarder diamond resolution needs. Honors the same
    /// `generate_classes` / `traverse_submodules` gates as `get_all_types`, so a forwarder is
    /// only ever resolved to a trait that was actually generated. First occurrence wins on a
    /// duplicate name, mirroring `get_all_types`'s `unique_by`.
    fn get_all_classes(&self) -> HashMap<Path, &crate::syntax::Class> {
        fn collect<'a>(
            modules: &'a [Module],
            cfg: &Config,
            out: &mut HashMap<Path, &'a crate::syntax::Class>,
        ) {
            for module in modules {
                if cfg.generate_classes {
                    for class in &module.classes {
                        out.entry(class.name.clone()).or_insert(class);
                    }
                }
                if cfg.traverse_submodules {
                    collect(&module.submodules, cfg, out);
                }
            }
        }
        let mut out = HashMap::default();
        collect(&self.modules, &self.cfg, &mut out);
        out
    }

    /// Collect the full paths of every generated base that is NOT a class newtype —
    /// enums and type-vars — recursively. Used to keep base-class resolution
    /// kind-aware: such a base has no `<Base>Methods` trait and is not a
    /// `#[repr(transparent)]` newtype, so it must not become a supertrait/ancestor
    /// of another class.
    fn get_non_newtype_base_types(&self) -> HashSet<Path> {
        fn collect(modules: &[Module], cfg: &Config, acc: &mut HashSet<Path>) {
            for module in modules {
                if cfg.generate_enums {
                    acc.extend(module.enums.iter().map(|py_enum| py_enum.name.clone()));
                }
                if cfg.generate_type_vars {
                    acc.extend(
                        module
                            .type_vars
                            .iter()
                            .map(|type_var| type_var.name.clone()),
                    );
                }
                if cfg.traverse_submodules {
                    collect(&module.submodules, cfg, acc);
                }
            }
        }
        let mut acc = HashSet::default();
        collect(&self.modules, &self.cfg, &mut acc);
        acc
    }

    fn report_for_tokens(
        &self,
        tokens: &proc_macro2::TokenStream,
        mut generation_diagnostics: Vec<GenerationDiagnostic>,
        generation_stats: &GenerationStats,
        options: GenerationOptions,
    ) -> Result<GenerationReport> {
        let mut modules = Vec::<ModuleReport>::new();
        let mut diagnostics = Vec::<GenerationDiagnostic>::new();
        for module in &self.modules {
            module.collect_report_entries(
                &self.cfg,
                generation_stats,
                true,
                &mut modules,
                &mut diagnostics,
            )?;
        }
        diagnostics.append(&mut generation_diagnostics);
        diagnostics.extend(self.dependency_diagnostics.iter().cloned());
        // Recursive submodule parsing stores facts on each owning module, while dependency
        // facts are generation-global. Normalize only these additive facts by full origin so
        // report order is independent of tree depth; preserve every pre-existing diagnostic's
        // relative order. For one origin, the attempt always precedes its final outcome.
        let (mut discovery_facts, mut ordinary_diagnostics): (Vec<_>, Vec<_>) =
            diagnostics.into_iter().partition(|diagnostic| {
                diagnostic.code.starts_with("discovery_submodule_")
                    || diagnostic.code.starts_with("discovery_dependency_")
            });
        discovery_facts.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| {
                    let order = |diagnostic: &GenerationDiagnostic| {
                        u8::from(!diagnostic.code.ends_with("_attempted"))
                    };
                    order(left).cmp(&order(right))
                })
                .then_with(|| left.code.cmp(&right.code))
        });
        ordinary_diagnostics.append(&mut discovery_facts);
        let mut diagnostics = ordinary_diagnostics;
        let submodule_counts = discovery_counts(&diagnostics, "submodule");
        let dependency_counts = discovery_counts(&diagnostics, "dependency");
        if submodule_counts[0] > 0 {
            diagnostics.push(GenerationDiagnostic::info(
                "discovery_submodule_summary",
                "generation",
                discovery_summary_message(submodule_counts),
            ));
        }
        if dependency_counts[0] > 0 {
            diagnostics.push(GenerationDiagnostic::info(
                "discovery_dependency_summary",
                "generation",
                discovery_summary_message(dependency_counts),
            ));
        }
        // Streamed, not materialized: the hash and byte count are identical to those of
        // `tokens.to_string()`, without allocating that (multi-megabyte) rendering.
        let outputs = if options.token_stream_metadata {
            vec![OutputMetadata::from_display("token_stream", None, tokens)]
        } else {
            Vec::new()
        };
        if self.uses_external_ir() {
            // External-IR path: do not attach to a Python interpreter for metadata.
            Ok(GenerationReport::new_with_python(
                modules,
                diagnostics,
                outputs,
                None,
            ))
        } else {
            Ok(GenerationReport::new(modules, diagnostics, outputs))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    fn selection_error(message: &str) -> PyBindgenError {
        PyBindgenError::CodegenError(message.to_owned())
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
        let tolerance = ROOT_SUPPORT_COST / 10;
        assert!(
            (measured - ROOT_SUPPORT_COST).abs() <= tolerance,
            "the emitted root-support block is {measured} bytes but ROOT_SUPPORT_COST is \
             {ROOT_SUPPORT_COST} (tolerance +-{tolerance}). The block changed: re-measure the \
             formatted emission of `syntax::class::generate_root_trait` and update \
             ROOT_SUPPORT_COST (and its documentation) in codegen.rs.",
        );
    }

    #[test]
    fn adaptive_selection_preserves_either_valid_model() {
        let measure = |value: &&str| match *value {
            "candidate" => Ok(10),
            "flat" => Ok(20),
            "bad_candidate_artifact" => Err(selection_error("candidate artifact")),
            "bad_flat_artifact" => Err(selection_error("flat artifact")),
            _ => unreachable!(),
        };

        assert_eq!(
            select_live_candidate(Ok("candidate"), Err(selection_error("flat")), measure).unwrap(),
            "candidate",
        );
        assert_eq!(
            select_live_candidate(Err(selection_error("candidate")), Ok("flat"), measure).unwrap(),
            "flat",
        );
        assert_eq!(
            select_live_candidate(Ok("candidate"), Ok("bad_flat_artifact"), measure).unwrap(),
            "candidate",
        );
        assert_eq!(
            select_live_candidate(Ok("bad_candidate_artifact"), Ok("flat"), measure).unwrap(),
            "flat",
        );
        assert!(
            select_live_candidate(
                Err::<&str, _>(selection_error("candidate")),
                Err(selection_error("flat")),
                measure,
            )
            .unwrap_err()
            .to_string()
            .contains("flat"),
            "when neither model generates, report the historical flat-path error",
        );
        assert!(
            select_live_candidate(
                Ok("bad_candidate_artifact"),
                Ok("bad_flat_artifact"),
                measure,
            )
            .unwrap_err()
            .to_string()
            .contains("flat artifact"),
            "when neither model formats, report the flat-path artifact error",
        );
    }

    #[test]
    fn adaptive_generation_emits_selected_warning_once() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_WARNING_EMISSION_CHILD";
        const TEST_NAME: &str = "codegen::tests::adaptive_generation_emits_selected_warning_once";

        if std::env::var_os(CHILD_ENV).is_some() {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .without_time()
                .with_target(false)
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
            .env(CHILD_ENV, "1")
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
        module
            .imports
            .push(Import::new(Path::default(), Path::from_py("external.Type")));
        let mut codegen = Codegen {
            modules: vec![module],
            source_mode: SourceMode::Live,
            ..Codegen::default()
        };

        let result = catch_unwind(AssertUnwindSafe(|| codegen.parse_dependencies()));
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
}
