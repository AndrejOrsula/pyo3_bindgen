use crate::{
    report::{GenerationDiagnostic, GenerationReport, ModuleReport, OutputMetadata},
    schema::{SchemaIr, SchemaSource},
    schema_validation::validate_schema,
    syntax::{GenerationState, GenerationStats, Ident, Import, ImportMode, Module, Path},
    Config, PyBindgenError, Result,
};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum SourceMode {
    #[default]
    Unset,
    Live,
    ExternalIr,
}

fn python_c_string(value: impl Into<Vec<u8>>, description: &str) -> Result<std::ffi::CString> {
    std::ffi::CString::new(value).map_err(|err| {
        PyBindgenError::CodegenError(format!(
            "Python {description} contains a NUL byte at offset {}",
            err.nul_position()
        ))
    })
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
}

#[derive(Debug, Clone)]
pub struct GeneratedBindings {
    pub tokens: proc_macro2::TokenStream,
    pub report: GenerationReport,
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

    /// Add a Python module to the list of modules for which to generate bindings.
    pub fn module(mut self, module: &pyo3::Bound<pyo3::types::PyModule>) -> Result<Self> {
        self.select_source_mode(SourceMode::Live)?;
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        crate::io_utils::with_suppressed_python_output(
            module.py(),
            suppress_stdout,
            suppress_stderr,
            || self.add_live_module(module, None),
        )
    }

    /// Add a Python module by its name to the list of modules for which to generate bindings.
    pub fn module_name(mut self, module_name: &str) -> Result<Self> {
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
                    let module = py.import(expected_path.to_py().as_str())?;
                    // Python may expose an imported module through an alias
                    // whose requested path differs from `module.__name__`
                    // (for example, `os.path` resolves to `posixpath`). The
                    // resolved canonical path owns duplicate detection.
                    self.add_live_module(&module, None)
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
                    let module = pyo3::types::PyModule::from_code(
                        py,
                        source_code_c.as_c_str(),
                        file_name_c.as_c_str(),
                        module_name_c.as_c_str(),
                    )?;
                    self.add_live_module(&module, Some(&expected_path))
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
        self.select_source_mode(SourceMode::ExternalIr)?;
        let mut combined = self.external_ir_schema.take().unwrap_or(SchemaIr {
            modules: Vec::new(),
        });
        combined.modules.extend(schema.modules.iter().cloned());
        let combined = validate_schema(combined, &self.cfg)?.into_schema();
        self.modules.reserve(schema.modules.len());
        for module_ir in &schema.modules {
            self.modules.push(Module::from_ir(&self.cfg, module_ir)?);
        }
        self.external_ir_schema = Some(combined);
        Ok(self)
    }

    /// Add a single module from a pre-built external schema ([`crate::ModuleIr`]).
    pub fn module_from_ir(self, module_ir: crate::schema::ModuleIr) -> Result<Self> {
        self.modules_from_ir(SchemaIr {
            modules: vec![module_ir],
        })
    }

    /// Add modules from either a live source (module names) or a pre-built external
    /// schema, via the [`SchemaSource`] discriminator.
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
        Ok(self.generate_with_report()?.tokens)
    }

    /// Generate the Rust FFI bindings and return a structured report describing the generated output.
    pub fn generate_with_report(mut self) -> Result<GeneratedBindings> {
        if self.modules.is_empty() {
            return Err(PyBindgenError::CodegenError(
                "There are no modules for which to generate bindings".to_string(),
            ));
        }

        // Parse external modules (if enabled). The external-IR path never imports
        // dependencies (that would require a live interpreter).
        if !self.uses_external_ir() && self.cfg.generate_dependencies {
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
        self.canonicalize()?;

        // External-IR path: complete each class's ancestor list so the IR author only
        // has to supply direct bases. The supertrait/ancestor-impl/upcast emission
        // expects the full transitive closure.
        if self.uses_external_ir() {
            self.expand_ir_base_closures();
        }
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
        } else {
            ImportMode::Live
        };

        // Generate the bindings for all modules
        let all_types = self.get_all_types();
        // Full paths of every generated base that is not a class newtype (enums and
        // type-vars), used to keep base-class resolution kind-aware (neither can be a
        // newtype supertrait/ancestor). The parameter is threaded as `enum_types`.
        let enum_types = self.get_non_newtype_base_types();
        let mut generation_diagnostics = Vec::new();
        let mut generation_stats = GenerationStats::default();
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
                        &enum_types,
                        &import_mode,
                        &mut generation_state,
                    )
                })
                .collect::<Result<_>>()?
        };

        // External-IR path: emit the synthetic universal base trait exactly once, at
        // the generated root (sibling of the top-level modules). Per-class supertrait
        // bounds and impls resolve it via a module-relative path, and it also defines
        // the generic `PyCollection<T>` wrapper. Emitted when at least one class exists
        // *or* a collection type is used (otherwise `Type::Collection` would reference
        // an undefined `PyCollection`). A class-free, collection-free IR module stays
        // byte-identical to the live path. The live path never emits the root trait.
        let tokens =
            if self.uses_external_ir() && (self.has_any_class() || self.has_any_collection()) {
                let mut tokens = crate::syntax::class::generate_root_trait();
                tokens.extend(module_tokens);
                tokens
            } else {
                module_tokens
            };

        let report = self.report_for_tokens(&tokens, generation_diagnostics, &generation_stats)?;
        Ok(GeneratedBindings { tokens, report })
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
        if self.uses_external_ir() && (self.has_any_class() || self.has_any_collection()) {
            for generated_name in [
                crate::syntax::class::ROOT_TRAIT_NAME,
                crate::syntax::class::PY_TYPE_MARKER_NAME,
                crate::syntax::class::COLLECTION_WRAPPER_NAME,
            ] {
                symbols.register(generated_name, "generated root support")?;
            }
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
        let GeneratedBindings { tokens, mut report } = self.generate_with_report()?;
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
        fn get_imports_recursive(input: &[Module]) -> Vec<Import> {
            let mut imports = Vec::new();
            for module in input {
                imports.extend(
                    module
                        .imports
                        .iter()
                        .filter(|import| import.is_external())
                        .cloned(),
                );
                imports.extend(get_imports_recursive(&module.submodules));
            }
            imports
        }

        // Get a unique list of all external imports (these could be modules, classes, functions, etc.)
        let external_imports = get_imports_recursive(&self.modules)
            .into_iter()
            .filter(super::syntax::import::Import::is_external)
            .map(|import| import.origin.clone())
            .unique()
            .collect_vec();
        if external_imports.iter().any(|origin| origin.is_empty()) {
            return Err(PyBindgenError::CodegenError(
                "cannot resolve an empty external import origin".to_owned(),
            ));
        }

        // Parse the external imports and add them to the module tree
        let suppress_stdout = self.cfg.suppress_python_stdout;
        let suppress_stderr = self.cfg.suppress_python_stderr;
        pyo3::Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(
                py,
                suppress_stdout,
                suppress_stderr,
                || {
                    external_imports
                        .iter()
                        // Resolve each import to the last importable module on its path. This is
                        // best-effort dependency discovery: a dependency whose root cannot be
                        // imported is SKIPPED (not a panic) so it never aborts generation of the
                        // target modules.
                        .filter_map(|import| {
                            let root = import.root().unwrap_or_else(|| unreachable!());
                            let mut last_module = py.import(root.to_py().as_str()).ok()?;
                            for path in &import[1..] {
                                match last_module.getattr(path.as_py()) {
                                    Ok(attr) => match attr.cast_into::<pyo3::types::PyModule>() {
                                        Ok(module) => last_module = module,
                                        Err(_) => break,
                                    },
                                    Err(_) => break,
                                }
                            }
                            Some(last_module)
                        })
                        // Parse the module and add it to the module tree
                        .unique_by(|module| {
                            module
                                .name()
                                .map(|name| name.to_string())
                                .unwrap_or_default()
                        })
                        // Filter attributes based on various configurable conditions
                        .filter(|module| {
                            let name = module
                                .name()
                                .map(|name| name.to_string())
                                .unwrap_or_default();
                            self.cfg.is_attr_allowed(
                                &Ident::from_py(&name),
                                &Path::from_py(
                                    &module
                                        .getattr(pyo3::intern!(py, "__module__"))
                                        .map(|a| a.to_string())
                                        .unwrap_or_default(),
                                ),
                                &py.get_type::<pyo3::types::PyModule>(),
                            )
                        })
                        .try_for_each(|module| {
                            self.modules.push(Module::parse(&self.cfg, &module)?);
                            Ok(())
                        })
                },
            )
        })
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

    /// Expand every IR class's `base_classes` to its full nearest-first transitive
    /// ancestor closure (cycle-guarded, deduplicated). Lets an IR author supply only
    /// the direct bases: the emission of supertrait bounds, empty ancestor impls, and
    /// zero-cost upcasts requires every ancestor to be present, so a partial list would
    /// otherwise leave an ancestor trait unimplemented (compile error).
    fn expand_ir_base_closures(&mut self) {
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

        fn visit(
            bases: &[Path],
            direct: &HashMap<Path, Vec<Path>>,
            ordered: &mut Vec<Path>,
            seen: &mut HashSet<Path>,
        ) {
            for base in bases {
                if seen.insert(base.clone()) {
                    ordered.push(base.clone());
                    if let Some(next) = direct.get(base) {
                        visit(next, direct, ordered, seen);
                    }
                }
            }
        }

        fn closure(owner: &Path, start: &[Path], direct: &HashMap<Path, Vec<Path>>) -> Vec<Path> {
            let mut ordered = Vec::new();
            let mut seen = HashSet::default();
            // Seed with the owner so a base that cycles back never lists the class as
            // its own ancestor.
            seen.insert(owner.clone());
            visit(start, direct, &mut ordered, &mut seen);
            ordered
        }

        fn apply(modules: &mut [Module], direct: &HashMap<Path, Vec<Path>>) {
            for module in modules.iter_mut() {
                for class in module.classes.iter_mut() {
                    class.base_classes = closure(&class.name, &class.direct_base_classes, direct);
                }
                apply(&mut module.submodules, direct);
            }
        }
        apply(&mut self.modules, &direct);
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
        let token_text = tokens.to_string();
        let outputs = vec![OutputMetadata::from_bytes(
            "token_stream",
            None,
            token_text.as_bytes(),
        )];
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
