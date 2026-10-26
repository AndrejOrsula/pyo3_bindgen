//! Private ownership boundary for live-Python operations.
//!
//! A [`LiveSession`] is the only production context that performs engine-owned Python
//! acquisition outside the syntax parsers. It owns attachment and initialization, runtime
//! priming, imports, source execution, dynamic dependency access, parent construction, and
//! emission-time host facts. [`LiveSession::finish`] is the explicit completion boundary: normal
//! returns finish both process-global stream restoration and stdlib-sentinel restoration, while
//! the lower-level guards retain their unwind fallback.
//!
//! Session contract: same-thread output coordination is reentrant, while same-thread first-use
//! sentinel initialization is rejected before entering `PyOnceLock`; first use also validates
//! stable stdlib anchor provenance before accepting a restoration baseline. A different thread waits for the process-wide coordination permit
//! for at most the guard's 300-second bound, then receives an error. The session and its permit
//! are thread-owned (`!Send`), so Python access and cleanup stay on the acquiring thread. Normal
//! completion explicitly restores streams and sentinel dictionaries; callback, setup, and
//! cleanup errors propagate (cleanup errors take precedence or are aggregated), and `Drop` is
//! retained only as the best-effort partial-setup or panic/unwind fallback.

use crate::planning::{ImportPrefixes, Path};
use crate::report::{
    DiagnosticCode, DiscoveryOutcome, DiscoverySubject, DomainDiagnostic, PythonMetadata,
};
use crate::syntax::{Ident, Module};
use crate::{Config, PyBindgenError, Result};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use rustc_hash::FxHashMap as HashMap;

// PyO3's process-global caches are valid for exactly one interpreter. Keep a private
// token on the first attached `sys` module and reject an interpreter whose `sys` lacks it.
// `PyOnceLock` waits for a concurrent first binding with the interpreter released, so the
// Python calls below cannot deadlock against another attached thread.
static LIVE_INTERPRETER_IDENTITY: pyo3::sync::PyOnceLock<String> = pyo3::sync::PyOnceLock::new();
const LIVE_INTERPRETER_TOKEN: &str = "__pyo3_bindgen_interpreter_token__";

fn verify_interpreter(py: Python<'_>) -> Result<()> {
    verify_interpreter_sys(&py.import(pyo3::intern!(py, "sys"))?)
}

/// Bind the process to the interpreter whose `sys` module is seen first, and reject any
/// other one: a subinterpreter or a reinitialized interpreter has a fresh `sys` without
/// the token.
fn verify_interpreter_sys(sys: &Bound<'_, PyModule>) -> Result<()> {
    let py = sys.py();
    let mut bound_here = false;
    let expected = LIVE_INTERPRETER_IDENTITY.get_or_try_init(py, || -> PyResult<String> {
        let token = format!("{}:{:p}", std::process::id(), &LIVE_INTERPRETER_IDENTITY);
        sys.setattr(pyo3::intern!(py, LIVE_INTERPRETER_TOKEN), token.as_str())?;
        bound_here = true;
        Ok(token)
    })?;
    if bound_here {
        return Ok(());
    }
    let token = sys
        .getattr(pyo3::intern!(py, LIVE_INTERPRETER_TOKEN))
        .and_then(|token| token.extract::<String>());
    if token.as_deref().ok() == Some(expected.as_str()) {
        Ok(())
    } else {
        Err(PyBindgenError::CodegenError(
            "live generation supports one Python interpreter per process; this interpreter is not the one the process first used".to_owned(),
        ))
    }
}

const EMBEDDED_MODULE_MARKER: &str = "__pyo3_bindgen_embedded__";

fn execute_embedded_source<'py>(
    py: Python<'py>,
    source: &str,
    module_name: &str,
    file_name: &str,
) -> Result<Bound<'py, PyModule>> {
    python_c_string(source, "source")?;
    python_c_string(module_name, "module name")?;
    python_c_string(file_name, "module filename")?;
    let source_hash = crate::report::stable_hash(source.as_bytes());
    let modules = py
        .import(pyo3::intern!(py, "sys"))?
        .getattr(pyo3::intern!(py, "modules"))?
        .cast_into::<PyDict>()
        .map_err(PyErr::from)?;
    if let Some(existing) = PyDictMethods::get_item(&modules, module_name)? {
        // Reuse only a module this engine executed from the same source; anything else
        // under the name belongs to other code and stays untouched.
        let marker = existing
            .getattr(EMBEDDED_MODULE_MARKER)
            .and_then(|marker| marker.extract::<String>());
        if marker.as_deref().ok() != Some(source_hash.as_str()) {
            return Err(PyBindgenError::CodegenError(format!(
                "sys.modules already holds '{module_name}', and it was not executed from this embedded source"
            )));
        }
        return existing
            .cast_into::<PyModule>()
            .map_err(|error| PyBindgenError::from(PyErr::from(error)));
    }

    let module = PyModule::new(py, module_name)?;
    module.setattr(pyo3::intern!(py, "__file__"), file_name)?;
    PyDictMethods::set_item(&modules, module_name, &module)?;

    let executed = (|| -> PyResult<()> {
        let builtins = py.import(pyo3::intern!(py, "builtins"))?;
        let code = builtins
            .getattr(pyo3::intern!(py, "compile"))?
            .call1((source, file_name, "exec"))?;
        builtins
            .getattr(pyo3::intern!(py, "exec"))?
            .call1((code, module.dict()))?;
        module.setattr(EMBEDDED_MODULE_MARKER, source_hash)?;
        Ok(())
    })();
    if let Err(error) = executed {
        // Remove the entry only while it is still the module inserted above; the source
        // may have replaced it with another object, which is no longer ours to delete.
        if PyDictMethods::get_item(&modules, module_name)
            .ok()
            .flatten()
            .is_some_and(|current| current.is(&module))
        {
            let _ = PyDictMethods::del_item(&modules, module_name);
        }
        return Err(error.into());
    }
    Ok(module)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LivePolicy {
    suppress_stdout: bool,
    suppress_stderr: bool,
}

impl LivePolicy {
    pub(crate) const fn from_config(config: &Config) -> Self {
        Self {
            suppress_stdout: config.suppress_python_stdout,
            suppress_stderr: config.suppress_python_stderr,
        }
    }

    const fn unsuppressed() -> Self {
        Self {
            suppress_stdout: false,
            suppress_stderr: false,
        }
    }
}

/// Pure domain values acquired for the remaining live generation phases.
pub(crate) struct LiveGenerationContext {
    parent_modules: Vec<Module>,
    import_prefixes: ImportPrefixes,
}

impl LiveGenerationContext {
    pub(crate) fn into_parts(self) -> (Vec<Module>, ImportPrefixes) {
        (self.parent_modules, self.import_prefixes)
    }
}

/// Python-free dependency-domain values and typed discovery facts.
///
/// Operation-owned annotation facts separately retain opaque live type identity pins
/// until final hierarchy reconciliation; these are never used for later introspection.
pub(crate) struct LiveDependencyOutput {
    pub(crate) modules: Vec<Module>,
    pub(crate) diagnostics: Vec<DomainDiagnostic>,
}

#[must_use = "dependency resolution carries discovery failures and skip outcomes"]
enum DependencyResolution<'py> {
    Resolved(ResolvedDependency<'py>),
    Failed(String),
    Skipped(String),
}

struct ResolvedDependency<'py> {
    module: Bound<'py, PyModule>,
    module_name: String,
    truncation: Option<String>,
}

fn dependency_outcome(
    origin: &str,
    outcome: DiscoveryOutcome,
    message: impl Into<String>,
) -> DomainDiagnostic {
    let code = DiagnosticCode::discovery(DiscoverySubject::Dependency, outcome);
    if outcome == DiscoveryOutcome::Emitted {
        DomainDiagnostic::info(code, origin, message)
    } else {
        DomainDiagnostic::warning(code, origin, message)
    }
}

/// Typed private context for one attached, primed, and cleanup-scoped live operation.
pub(crate) struct LiveSession<'py> {
    py: Python<'py>,
    policy: LivePolicy,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl<'py> LiveSession<'py> {
    fn new(py: Python<'py>, policy: LivePolicy) -> Self {
        Self {
            py,
            policy,
            _thread_bound: std::marker::PhantomData,
        }
    }

    #[cfg(test)]
    fn python(&self) -> Python<'py> {
        self.py
    }

    /// Complete one live operation under output suppression and stdlib restoration.
    ///
    /// The callback is intentionally the only way callers receive a session. Production
    /// adapters return Python-free domain values. Their operation-owned annotation facts
    /// may retain opaque type identity pins across acquisition scopes to prevent pointer
    /// reuse from hiding a class-path collision. Those pins permit identity comparison
    /// only and are released after final reconciliation; no session or borrowed Python
    /// access escapes this boundary.
    fn finish<T>(
        &self,
        prepare: impl FnOnce(&Self) -> Result<()>,
        operation: impl FnOnce(&Self) -> Result<T>,
    ) -> Result<T> {
        crate::io_utils::with_suppressed_python_output(
            self.py,
            self.policy.suppress_stdout,
            self.policy.suppress_stderr,
            || {
                prepare(self)?;
                crate::runtime_sentinels::with_restored(self.py, || operation(self))
            },
        )
    }

    fn prime_runtime(&self) -> Result<()> {
        crate::runtime_sentinels::prime(self.py).map_err(Into::into)
    }

    fn require_primed(&self) -> Result<()> {
        if crate::runtime_sentinels::is_primed(self.py) {
            Ok(())
        } else {
            Err(PyBindgenError::CodegenError(
                "preloaded live modules require Codegen::prime_live_runtime(py) before target import or execution"
                    .to_owned(),
            ))
        }
    }

    fn import_module_value(&self, path: &Path) -> Result<Bound<'py, PyModule>> {
        Ok(self.py.import(path.to_py().as_str())?)
    }

    pub(crate) fn import_module_with_enum_values(
        &self,
        config: &Config,
        path: &Path,
        facts: &mut crate::annotation::AnnotationFacts,
        options: &crate::GenerationOptions,
        observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Module> {
        let module = self.import_module_value(path)?;
        Self::inspect_module_with_enum_values(
            config,
            &module,
            None,
            facts,
            options,
            observations,
            remaining_members,
        )
    }

    /// Execute and parse source as a module without exposing the live Python object.
    #[cfg(test)]
    pub(crate) fn execute_module(
        &self,
        config: &Config,
        source_code: &str,
        module_path: &Path,
        facts: &mut crate::annotation::AnnotationFacts,
    ) -> Result<Module> {
        let canonical_name = module_path.to_py();
        let file_name = format!("{canonical_name}/__init__.py");
        let module =
            execute_embedded_source(self.py, source_code, canonical_name.as_str(), &file_name)?;
        Self::inspect_module(config, &module, Some(module_path), facts)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "keeps per-call observation state explicit at the live boundary"
    )]
    pub(crate) fn execute_module_with_enum_values(
        &self,
        config: &Config,
        source_code: &str,
        module_path: &Path,
        facts: &mut crate::annotation::AnnotationFacts,
        options: &crate::GenerationOptions,
        observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Module> {
        let canonical_name = module_path.to_py();
        let file_name = format!("{canonical_name}/__init__.py");
        let module =
            execute_embedded_source(self.py, source_code, canonical_name.as_str(), &file_name)?;
        Self::inspect_module_with_enum_values(
            config,
            &module,
            Some(module_path),
            facts,
            options,
            observations,
            remaining_members,
        )
    }

    /// Parse a caller-created module into a Python-free domain value.
    #[cfg(test)]
    pub(crate) fn inspect_module(
        config: &Config,
        module: &Bound<'py, PyModule>,
        expected_path: Option<&Path>,
        facts: &mut crate::annotation::AnnotationFacts,
    ) -> Result<Module> {
        let actual_path = Path::from_live_module(&module.name()?.to_string())?;
        if let Some(expected_path) = expected_path {
            if &actual_path != expected_path {
                return Err(PyBindgenError::CodegenError(format!(
                    "live module resolved to '{actual_path}', expected '{expected_path}'"
                )));
            }
        }
        Module::parse_named(config, module, actual_path, facts)
    }

    pub(crate) fn inspect_module_with_enum_values(
        config: &Config,
        module: &Bound<'py, PyModule>,
        expected_path: Option<&Path>,
        facts: &mut crate::annotation::AnnotationFacts,
        options: &crate::GenerationOptions,
        observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<Module> {
        let actual_path = Path::from_live_module(&module.name()?.to_string())?;
        if let Some(expected_path) = expected_path {
            if &actual_path != expected_path {
                return Err(PyBindgenError::CodegenError(format!(
                    "live module resolved to '{actual_path}', expected '{expected_path}'"
                )));
            }
        }
        Module::parse_named_with_enum_values(
            config,
            module,
            actual_path,
            facts,
            options,
            observations,
            remaining_members,
        )
    }

    /// Construct the live synthetic parents requested by normalization.
    pub(crate) fn make_parent_modules(&self, paths: &[Path]) -> Result<Vec<Module>> {
        paths
            .iter()
            .cloned()
            .map(|path| Module::empty(self.py, path))
            .collect()
    }

    /// Resolve one dotted dependency origin, including segment access and policy filtering.
    fn resolve_dependency(&self, config: &Config, origin: &Path) -> DependencyResolution<'py> {
        let Some(root) = origin.root() else {
            return DependencyResolution::Skipped(
                "Dependency origin is empty and cannot be imported.".to_owned(),
            );
        };

        let mut last_module = match self.import_module_value(&root) {
            Ok(module) => module,
            Err(error) => {
                return DependencyResolution::Failed(format!(
                    "Could not import dependency root '{root}': {error}"
                ));
            }
        };

        let mut truncation = None;
        let origin_segments = origin.iter().enumerate().skip(1);
        for (index, path) in origin_segments {
            let is_final = index + 1 == origin.len();
            match last_module.getattr(path.as_py()) {
                Ok(attr) => match attr.cast_into::<PyModule>() {
                    Ok(module) => last_module = module,
                    Err(error) if !is_final => {
                        truncation = Some(format!(
                            "Intermediate dependency segment '{}' under '{}' is not a module: {error}",
                            path.as_py(),
                            last_module
                                .name()
                                .map_or_else(|_| "<unknown>".to_owned(), |name| name.to_string()),
                        ));
                        break;
                    }
                    Err(_) => {
                        // A final class/function/value is a normal dependency origin; the
                        // containing module is what can be emitted.
                    }
                },
                Err(error) if !is_final => {
                    truncation = Some(format!(
                        "Could not resolve intermediate dependency segment '{}' under '{}': {error}",
                        path.as_py(),
                        last_module
                            .name()
                            .map_or_else(|_| "<unknown>".to_owned(), |name| name.to_string()),
                    ));
                    break;
                }
                Err(_) => {
                    // A missing final item does not make its module prefix incomplete; only
                    // failed intermediate segments truncate.
                }
            }
        }

        let module_name = match last_module.name() {
            Ok(name) => {
                let name = name.to_string();
                if name.is_empty() {
                    return DependencyResolution::Skipped(
                        "Resolved dependency has no module name.".to_owned(),
                    );
                }
                name
            }
            Err(error) => {
                return DependencyResolution::Skipped(format!(
                    "Could not inspect resolved dependency name: {error}"
                ));
            }
        };

        // Dependency policy follows the resolved module's dotted `__name__`. A module object
        // normally has no `__module__`, and a class reachable through a public alias can spoof
        // that field anyway; neither is a reliable identity for the module we are about to
        // parse. Segment-wise filtering of `module_name` preserves the ordinary name/blocklist
        // check while rejecting private module segments unless explicitly enabled.
        let module_origin = match Path::from_live_module(&module_name) {
            Ok(path) => path,
            Err(error) => {
                return DependencyResolution::Skipped(format!(
                    "Resolved dependency module '{module_name}' has invalid module name: {error}"
                ));
            }
        };
        if !config.is_attr_allowed(&Ident::from_py(&module_name), &module_origin) {
            return DependencyResolution::Skipped(format!(
                "Resolved dependency module '{module_name}' was excluded by configuration policy."
            ));
        }

        DependencyResolution::Resolved(ResolvedDependency {
            module: last_module,
            module_name,
            truncation,
        })
    }

    /// Resolve and parse every external import while this session owns all Python access.
    #[cfg(test)]
    pub(crate) fn discover_dependencies(
        &self,
        config: &Config,
        existing_modules: &[Module],
        facts: &mut crate::annotation::AnnotationFacts,
    ) -> Result<LiveDependencyOutput> {
        let options = crate::GenerationOptions::new();
        let mut observations = Vec::new();
        let mut remaining_members = crate::enum_metadata::MAX_MEMBERS;
        self.discover_dependencies_with_enum_values(
            config,
            existing_modules,
            facts,
            &options,
            &mut observations,
            &mut remaining_members,
        )
    }

    pub(crate) fn discover_dependencies_with_enum_values(
        &self,
        config: &Config,
        existing_modules: &[Module],
        facts: &mut crate::annotation::AnnotationFacts,
        options: &crate::GenerationOptions,
        enum_observations: &mut Vec<(String, crate::live_enum_values::LiveEnumValuesResult)>,
        remaining_members: &mut usize,
    ) -> Result<LiveDependencyOutput> {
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
        collect_origins(existing_modules, &mut external_imports);
        external_imports.sort_unstable();
        external_imports.dedup();
        if external_imports.iter().any(String::is_empty) {
            return Err(PyBindgenError::CodegenError(
                "cannot resolve an empty external import origin".to_owned(),
            ));
        }

        tracing::debug!(
            requested_dependencies = external_imports.len(),
            "discovering live Python dependencies"
        );
        let mut modules = Vec::new();
        let mut diagnostics = Vec::new();
        // Cache successes and failures: repeated origins must not make completeness counts
        // depend on origin multiplicity.
        let mut resolved_modules: HashMap<String, Option<String>> = existing_modules
            .iter()
            .map(|module| (module.name.to_py(), None))
            .collect();

        for origin in &external_imports {
            diagnostics.push(DomainDiagnostic::info(
                DiagnosticCode::discovery(
                    DiscoverySubject::Dependency,
                    DiscoveryOutcome::Attempted,
                ),
                origin,
                format!("Attempting to discover dependency '{origin}'."),
            ));

            let origin_path = Path::from_py(origin);
            let resolved = match self.resolve_dependency(config, &origin_path) {
                DependencyResolution::Failed(detail) => {
                    #[cfg(test)]
                    record_selection_boundary(
                        facts,
                        &origin_path,
                        crate::selection::acquisition::BlockedKind::Unacquired,
                        crate::selection::acquisition::DescendantScope::Subtree,
                    );
                    diagnostics.push(dependency_outcome(origin, DiscoveryOutcome::Failed, detail));
                    continue;
                }
                DependencyResolution::Skipped(detail) => {
                    #[cfg(test)]
                    record_selection_boundary(
                        facts,
                        &origin_path,
                        if detail.contains("excluded by configuration policy") {
                            crate::selection::acquisition::BlockedKind::Disabled
                        } else {
                            crate::selection::acquisition::BlockedKind::Unacquired
                        },
                        crate::selection::acquisition::DescendantScope::Subtree,
                    );
                    diagnostics.push(dependency_outcome(
                        origin,
                        DiscoveryOutcome::Skipped,
                        detail,
                    ));
                    continue;
                }
                DependencyResolution::Resolved(resolved) => resolved,
            };

            let module_name = resolved.module_name;
            if let Some(previous_failure) = resolved_modules.get(&module_name) {
                match previous_failure {
                    Some(detail) => {
                        #[cfg(test)]
                        record_selection_boundary(
                            facts,
                            &Path::from_py(&module_name),
                            crate::selection::acquisition::BlockedKind::Unacquired,
                            crate::selection::acquisition::DescendantScope::Subtree,
                        );
                        diagnostics.push(dependency_outcome(
                            origin,
                            DiscoveryOutcome::Failed,
                            format!(
                                "Dependency module '{module_name}' previously failed to parse: {detail}"
                            ),
                        ));
                    }
                    None => match resolved.truncation {
                        Some(detail) => {
                            #[cfg(test)]
                            record_selection_boundary(
                                facts,
                                &origin_path,
                                crate::selection::acquisition::BlockedKind::Unacquired,
                                crate::selection::acquisition::DescendantScope::Subtree,
                            );
                            diagnostics.push(dependency_outcome(
                                origin,
                                DiscoveryOutcome::Truncated,
                                detail,
                            ));
                        }
                        None => diagnostics.push(dependency_outcome(
                            origin,
                            DiscoveryOutcome::Emitted,
                            format!(
                                "Dependency origin '{origin}' uses already-emitted module '{module_name}'."
                            ),
                        )),
                    },
                }
                continue;
            }

            match Module::parse_with_enum_values(
                config,
                &resolved.module,
                facts,
                options,
                enum_observations,
                remaining_members,
            ) {
                Ok(module) => {
                    modules.push(module);
                    resolved_modules.insert(module_name.clone(), None);
                    match resolved.truncation {
                        Some(detail) => {
                            #[cfg(test)]
                            record_selection_boundary(
                                facts,
                                &origin_path,
                                crate::selection::acquisition::BlockedKind::Unacquired,
                                crate::selection::acquisition::DescendantScope::Subtree,
                            );
                            diagnostics.push(dependency_outcome(
                                origin,
                                DiscoveryOutcome::Truncated,
                                detail,
                            ));
                        }
                        None => diagnostics.push(dependency_outcome(
                            origin,
                            DiscoveryOutcome::Emitted,
                            format!(
                                "Dependency origin '{origin}' was emitted from module '{module_name}'."
                            ),
                        )),
                    }
                }
                Err(error) => {
                    #[cfg(test)]
                    record_selection_boundary(
                        facts,
                        &Path::from_py(&module_name),
                        crate::selection::acquisition::BlockedKind::Unacquired,
                        crate::selection::acquisition::DescendantScope::Subtree,
                    );
                    let detail =
                        format!("Could not parse dependency module '{module_name}': {error}");
                    resolved_modules.insert(module_name, Some(detail.clone()));
                    diagnostics.push(dependency_outcome(origin, DiscoveryOutcome::Failed, detail));
                }
            }
        }

        tracing::debug!(
            requested_dependencies = external_imports.len(),
            registered_dependencies = modules.len(),
            "live Python dependency discovery completed"
        );
        Ok(LiveDependencyOutput {
            modules,
            diagnostics,
        })
    }

    /// Read only portable runtime fields and explicitly selected distribution versions.
    pub(crate) fn capture_environment(
        &self,
        distributions: &[String],
        budget: &crate::resource::BudgetTracker,
    ) -> Result<(
        crate::capture::CaptureRuntime,
        Vec<crate::capture::CapturePackage>,
    )> {
        let version = self.py.version_info();
        let runtime = crate::capture::CaptureRuntime {
            implementation: if cfg!(PyPy) {
                "pypy"
            } else if cfg!(GraalPy) {
                "graalpy"
            } else {
                "cpython"
            },
            version: (version.major, version.minor, version.patch),
            suffix: version
                .suffix
                .filter(|suffix| {
                    suffix.len() <= 64
                        && suffix
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b".+-_".contains(&byte))
                })
                .map(str::to_owned),
            free_threaded_build: cfg!(Py_GIL_DISABLED),
        };
        let lookup = if distributions.is_empty() {
            None
        } else {
            self.py
                .import("importlib.metadata")
                .and_then(|module| module.getattr("version"))
                .ok()
        };
        let mut packages = Vec::new();
        for distribution in distributions {
            crate::syntax::capture::checkpoint(budget)?;
            let version = lookup
                .as_ref()
                .and_then(|lookup| lookup.call1((distribution,)).ok())
                .and_then(|value| {
                    let value = value.cast::<pyo3::types::PyString>().ok()?.to_str().ok()?;
                    (!value.is_empty()
                        && value.len() <= 4096
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b".!+-_".contains(&byte)))
                    .then(|| value.to_owned())
                });
            packages.push(crate::capture::CapturePackage {
                distribution: distribution.clone(),
                version,
            });
        }
        crate::syntax::capture::checkpoint(budget)?;
        Ok((runtime, packages))
    }

    /// Acquire every live-only value needed by pure normalization and planning.
    pub(crate) fn generation_context(
        &self,
        config: &Config,
        modules: &[Module],
    ) -> Result<LiveGenerationContext> {
        let parent_paths = crate::normalized::required_live_parent_paths(modules);
        let parent_modules = self.make_parent_modules(&parent_paths)?;
        let paths = crate::normalized::required_import_paths(modules, config);
        let entries = paths.iter().map(|path| {
            let mut package = path.root().expect("a required import path is never empty");
            for index in (1..path.len()).rev() {
                let candidate = Path::from(&path[..index]);
                if self.import_module_value(&candidate).is_ok() {
                    package = candidate;
                    break;
                }
            }
            (path.clone(), package)
        });
        Ok(LiveGenerationContext {
            parent_modules,
            import_prefixes: ImportPrefixes::new(entries)?,
        })
    }
}

/// Record only bounded ownership shape, never an arbitrary Python spelling.
#[derive(Clone, Copy)]
pub(crate) enum DefinitionOwner {
    ClassDefinition,
    ClassMember,
}

pub(crate) fn observe_capture_definition(
    value: &Bound<'_, PyAny>,
    path: &Path,
    owner: DefinitionOwner,
    facts: &mut crate::annotation::AnnotationFacts,
) {
    use crate::annotation::{CaptureKey, CaptureMember, CaptureObservation};
    let nested_classes = facts.nested_classes_enabled();
    let Some(capture) = facts.capture_mut() else {
        return;
    };
    capture.observations.insert(
        CaptureKey {
            path: path.to_py(),
            member: CaptureMember::Definition,
        },
        CaptureObservation {
            ownership: capture_qualified_ownership(value, path, owner, nested_classes),
            overloads: None,
        },
    );
}

#[cfg(test)]
fn record_selection_boundary(
    facts: &mut crate::annotation::AnnotationFacts,
    path: &Path,
    kind: crate::selection::acquisition::BlockedKind,
    descendants: crate::selection::acquisition::DescendantScope,
) {
    if path.is_empty() {
        return;
    }
    if let Some(selection) = facts.selection_mut() {
        selection.record_blocked(path.clone(), kind, descendants);
    }
}

fn capture_qualified_ownership(
    value: &Bound<'_, PyAny>,
    path: &Path,
    owner: DefinitionOwner,
    nested_classes: bool,
) -> crate::annotation::QualifiedOwnership {
    use crate::annotation::QualifiedOwnership;
    value
        .getattr(pyo3::intern!(value.py(), "__qualname__"))
        .ok()
        .and_then(|name| {
            let name = name.cast::<pyo3::types::PyString>().ok()?;
            let name = name.to_str().ok()?;
            if name.is_empty() || name.len() > 4096 {
                return None;
            }
            let fits = if matches!(owner, DefinitionOwner::ClassMember) && nested_classes {
                let module = value
                    .getattr(pyo3::intern!(value.py(), "__module__"))
                    .ok()?
                    .extract::<String>()
                    .ok()?;
                let module = Path::from_live_metadata(&module).ok()?;
                let relative_depth = path.len().checked_sub(module.len())?;
                name.split('.').count() == relative_depth
            } else {
                name.matches('.').count()
                    <= usize::from(matches!(owner, DefinitionOwner::ClassMember))
            };
            Some(if fits {
                QualifiedOwnership::FitsBinding
            } else {
                QualifiedOwnership::Nested
            })
        })
        .unwrap_or(QualifiedOwnership::Unavailable)
}

/// Additional trusted inspection exists only when capture was enabled before registration.
pub(crate) fn observe_capture_callable(
    value: &Bound<'_, PyAny>,
    path: &Path,
    owner: DefinitionOwner,
    member: crate::annotation::CaptureMember,
    facts: &mut crate::annotation::AnnotationFacts,
) -> Result<()> {
    observe_capture_callable_with_overloads(value, path, owner, member, None, facts)
}

pub(crate) fn observe_capture_callable_with_overloads(
    value: &Bound<'_, PyAny>,
    path: &Path,
    owner: DefinitionOwner,
    member: crate::annotation::CaptureMember,
    overloads: Option<crate::annotation::OverloadObservation>,
    facts: &mut crate::annotation::AnnotationFacts,
) -> Result<()> {
    use crate::annotation::{CaptureKey, CaptureObservation, OverloadObservation};
    if facts.capture().is_none() {
        return Ok(());
    }
    let observation = if let Some(observation) = overloads {
        observation
    } else {
        let inspection = crate::runtime_sentinels::optional_attr(
            value.py(),
            crate::runtime_sentinels::StdlibModule::Typing,
            "get_overloads",
        )?;
        match inspection {
            None => OverloadObservation::Unavailable,
            Some(inspection) => match inspection.call1((value,)) {
                Ok(overloads) => overloads.cast_exact::<pyo3::types::PyList>().map_or(
                    OverloadObservation::Unreadable,
                    |overloads| {
                        if overloads.is_empty() {
                            OverloadObservation::Empty
                        } else {
                            OverloadObservation::Present
                        }
                    },
                ),
                Err(_) => OverloadObservation::Unreadable,
            },
        }
    };
    let nested_classes = facts.nested_classes_enabled();
    if let Some(capture) = facts.capture_mut() {
        capture.observations.insert(
            CaptureKey {
                path: path.to_py(),
                member,
            },
            CaptureObservation {
                ownership: capture_qualified_ownership(value, path, owner, nested_classes),
                overloads: Some(observation),
            },
        );
    }
    Ok(())
}

fn python_c_string(value: impl Into<Vec<u8>>, description: &str) -> Result<std::ffi::CString> {
    std::ffi::CString::new(value).map_err(|error| {
        PyBindgenError::CodegenError(format!(
            "Python {description} contains a NUL byte at offset {}",
            error.nul_position()
        ))
    })
}

/// Prime the process-local live runtime for a caller-created module.
pub(crate) fn prime(py: Python<'_>) -> Result<()> {
    verify_interpreter(py)?;
    LiveSession::new(py, LivePolicy::unsuppressed()).prime_runtime()
}

/// Initialize and attach to Python, prime sentinels before target work, then finish cleanup.
pub(crate) fn with_session<T>(
    policy: LivePolicy,
    operation: impl for<'py> FnOnce(&LiveSession<'py>) -> Result<T>,
) -> Result<T> {
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    Python::attach(|py| {
        verify_interpreter(py)?;
        LiveSession::new(py, policy).finish(LiveSession::prime_runtime, operation)
    })
}

/// Run a generation acquisition session and sample report metadata after coordinated cleanup.
///
/// Metadata reads intentionally occur after the output/sentinel permit is released. They only
/// inspect `platform` and `sys`, so they do not need sentinel restoration, and allowing them to
/// overlap another thread's stream suppression preserves the report contract on free-threaded
/// Python without making an unsuppressed live operation observe mutable target state.
pub(crate) fn with_generation_session<T>(
    policy: LivePolicy,
    operation: impl for<'py> FnOnce(&LiveSession<'py>) -> Result<T>,
) -> Result<(T, Option<PythonMetadata>)> {
    #[cfg(not(any(PyPy, GraalPy)))]
    Python::initialize();
    Python::attach(|py| {
        verify_interpreter(py)?;
        let session = LiveSession::new(py, policy);
        let value = session.finish(LiveSession::prime_runtime, operation)?;
        Ok((value, crate::report::python_metadata(py)))
    })
}

/// Compatibility harness for the existing emission unit fixture.
///
/// Production Codegen paths use [`with_session`] so raw Python values do not cross the live
/// operation boundary. The fixture is intentionally kept source-compatible until its parser
/// callback is migrated with the rest of the test helpers.
#[cfg(test)]
pub(crate) fn with_attached<T>(
    policy: LivePolicy,
    operation: impl for<'py> FnOnce(Python<'py>) -> Result<T>,
) -> Result<T> {
    with_session(policy, |session| operation(session.python()))
}

/// Run against a caller-created module only after the caller explicitly primed the runtime.
pub(crate) fn with_preloaded<'py, T>(
    module: &Bound<'py, PyModule>,
    policy: LivePolicy,
    operation: impl FnOnce(&LiveSession<'py>) -> Result<T>,
) -> Result<T> {
    let session = LiveSession::new(module.py(), policy);
    verify_interpreter(module.py())?;
    session.require_primed()?;
    session.finish(|_| Ok(()), operation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreter_identity_rejects_another_sys_before_cache_use() {
        #[cfg(not(any(PyPy, GraalPy)))]
        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            verify_interpreter(py).expect("current interpreter identity must be accepted");
            let sys = py.import(pyo3::intern!(py, "sys"))?;
            let token = sys.getattr(pyo3::intern!(py, LIVE_INTERPRETER_TOKEN))?;
            // A fresh `sys` stands in for a subinterpreter's or a reinitialized one's; it
            // never touches the process `sys`, which other tests use concurrently.
            let other = PyModule::new(py, "sys")?;
            assert!(
                verify_interpreter_sys(&other).is_err(),
                "a sys without the token must be rejected"
            );
            other.setattr(
                pyo3::intern!(py, LIVE_INTERPRETER_TOKEN),
                "another interpreter",
            )?;
            assert!(
                verify_interpreter_sys(&other).is_err(),
                "a different token must be rejected"
            );
            other.setattr(pyo3::intern!(py, LIVE_INTERPRETER_TOKEN), &token)?;
            verify_interpreter_sys(&other).expect("copied interpreter token must be accepted");
            verify_interpreter(py).expect("current interpreter identity must remain accepted");
            Ok(())
        })
        .expect("interpreter identity test must complete in Python");
    }

    #[test]
    fn embedded_source_inserts_reuses_and_cleans_up_by_identity() {
        with_session(LivePolicy::from_config(&Config::default()), |session| {
            let py = session.py;
            let modules = py.import(pyo3::intern!(py, "sys"))?.getattr("modules")?
                .cast_into::<PyDict>().map_err(PyErr::from)?;
            let name = "pyo3_bindgen_test_embedded_reuse";
            let file = "pyo3_bindgen_test_embedded_reuse/__init__.py";
            let source = "runs = globals().get('runs', 0) + 1";
            let module = execute_embedded_source(py, source, name, file)?;
            assert_eq!(module.getattr("__file__")?.extract::<String>()?, file);
            assert_eq!(module.getattr(EMBEDDED_MODULE_MARKER)?.extract::<String>()?, crate::report::stable_hash(source.as_bytes()));
            let reused = execute_embedded_source(py, source, name, file)?;
            assert!(module.is(&reused));
            assert_eq!(module.getattr("runs")?.extract::<u8>()?, 1);
            PyDictMethods::del_item(&modules, name)?;

            let failing = "pyo3_bindgen_test_embedded_failure";
            assert!(execute_embedded_source(py, "raise RuntimeError('failed')", failing, "failure.py").is_err());
            assert!(PyDictMethods::get_item(&modules, failing)?.is_none());

            let foreign = PyModule::new(py, "pyo3_bindgen_test_foreign")?;
            PyDictMethods::set_item(&modules, "pyo3_bindgen_test_foreign", &foreign)?;
            for (name, marker) in [("pyo3_bindgen_test_unmarked", None), ("pyo3_bindgen_test_mismatch", Some("other hash"))] {
                let existing = PyModule::new(py, name)?;
                if let Some(marker) = marker { existing.setattr(EMBEDDED_MODULE_MARKER, marker)?; }
                PyDictMethods::set_item(&modules, name, &existing)?;
                let result = execute_embedded_source(py, "runs = 1", name, "foreign.py");
                assert!(result.is_err());
                assert!(PyDictMethods::get_item(&modules, name)?.is_some_and(|current| current.is(&existing)));
                PyDictMethods::del_item(&modules, name)?;
            }

            let source_replaces = "pyo3_bindgen_test_embedded_replace";
            let replacement = foreign.clone();
            let code = format!("import sys\nsys.modules[{source_replaces:?}] = sys.modules['pyo3_bindgen_test_foreign']\nraise RuntimeError('failed')");
            assert!(execute_embedded_source(py, &code, source_replaces, "replace.py").is_err());
            assert!(PyDictMethods::get_item(&modules, source_replaces)?.is_some_and(|current| current.is(&replacement)));
            PyDictMethods::del_item(&modules, source_replaces)?;
            PyDictMethods::del_item(&modules, "pyo3_bindgen_test_foreign")?;
            Ok(())
        }).expect("embedded-source lifecycle test must complete in Python");
    }

    #[test]
    fn capture_disabled_metadata_performs_no_python_attribute_reads() {
        with_session(LivePolicy::from_config(&Config::default()), |session| {
            let py = session.py;
            let fixture = PyModule::from_code(
                py,
                pyo3::ffi::c_str!("reads = []\nclass Bomb:\n    def __getattribute__(self, name):\n        reads.append(name)\n        raise RuntimeError('must not inspect')\nvalue = Bomb()\n"),
                pyo3::ffi::c_str!("capture_disabled.py"),
                pyo3::ffi::c_str!("capture_disabled"),
            )?;
            let value = fixture.getattr("value")?;
            let mut facts = crate::annotation::AnnotationFacts::default();
            let path = Path::from_py("capture_disabled.value");
            observe_capture_definition(
                &value,
                &path,
                DefinitionOwner::ClassDefinition,
                &mut facts,
            );
            observe_capture_callable(
                &value,
                &path,
                DefinitionOwner::ClassDefinition,
                crate::annotation::CaptureMember::Callable,
                &mut facts,
            )?;
            assert_eq!(fixture.getattr("reads")?.len()?, 0);
            assert!(facts.capture().is_none());
            Ok(())
        }).expect("disabled capture test must complete in Python");
    }

    #[test]
    fn capture_metadata_failure_keeps_unknowns_and_preserves_mutations_on_error() {
        use crate::annotation::{
            CaptureKey, CaptureMember, OverloadObservation, QualifiedOwnership,
        };
        #[cfg(not(any(PyPy, GraalPy)))]
        Python::initialize();
        Python::attach(|py| {
            let _permit = crate::io_utils::acquire_python_runtime(py)
                .expect("capture failure test must acquire the runtime permit");
            prime(py).expect("capture failure test must prime runtime sentinels");
            let inspect = py.import("inspect").expect("inspect module must import");
            let typing = py.import("typing").expect("typing module must import");
            let _signature_restore =
                crate::runtime_sentinels::TestAttributeRestore::new(py, &inspect, "signature")
                    .expect("inspect.signature restoration guard must be created");
            let _overloads_restore =
                crate::runtime_sentinels::TestAttributeRestore::new(py, &typing, "get_overloads")
                    .expect("typing.get_overloads restoration guard must be created");
            let mut facts = crate::annotation::AnnotationFacts::default();
            facts.enable_capture();
            let result: Result<()> = with_session(
                LivePolicy::from_config(&Config::default()),
                |session| {
                    let fixture = PyModule::from_code(
                        session.py,
                        pyo3::ffi::c_str!(
                            "class Broken:\n    def __getattribute__(self, name):\n        if name in ('__module__', '__qualname__'):\n            import inspect, typing\n            inspect.signature = object()\n            typing.get_overloads = lambda value: [object()]\n            raise RuntimeError('private environment detail')\n        return super().__getattribute__(name)\nvalue = Broken()\n"
                        ),
                        pyo3::ffi::c_str!("capture_failure.py"),
                        pyo3::ffi::c_str!("capture_failure"),
                    )?;
                    observe_capture_callable(
                        &fixture.getattr("value")?,
                        &Path::from_py("capture_failure.value"),
                        DefinitionOwner::ClassDefinition,
                        CaptureMember::Callable,
                        &mut facts,
                    )?;
                    Err(PyBindgenError::CodegenError(
                        "intentional capture failure".into(),
                    ))
                },
            );
            assert!(result.is_err());
            // Raw readback under the permit, without a restoration helper that could
            // repair a broken cleanup and hide the regression.
            assert!(
                !inspect
                    .getattr("signature")
                    .expect("restored inspect.signature must remain readable")
                    .is_callable()
            );
            assert_eq!(
                typing
                    .getattr("get_overloads")
                    .expect("restored typing.get_overloads must be readable")
                    .call1((py.None(),))
                    .expect("restored overload function must accept a value")
                    .len()
                    .expect("restored overload result must be sized"),
                1
            );
            let observation = &facts
                .capture()
                .expect("capture mode must retain its observations")
                .observations[&CaptureKey {
                path: "capture_failure.value".into(),
                member: CaptureMember::Callable,
            }];
            assert_eq!(observation.ownership, QualifiedOwnership::Unavailable);
            assert_eq!(
                observation.overloads,
                Some(if cfg!(Py_3_11) {
                    OverloadObservation::Unreadable
                } else {
                    OverloadObservation::Unavailable
                })
            );
            assert!(!format!("{facts:?}").contains("private environment detail"));
        });
    }

    #[test]
    fn capture_overloads_use_the_snapshotted_public_function() {
        use crate::annotation::{CaptureKey, CaptureMember, OverloadObservation};
        Python::initialize();
        Python::attach(|py| {
            let _permit = crate::io_utils::acquire_python_runtime(py)
                .expect("overload capture test must acquire the runtime permit");
            let typing = py.import("typing").expect("typing module must import");
            let _overloads_restore =
                crate::runtime_sentinels::TestAttributeRestore::new(py, &typing, "get_overloads")
                    .expect("typing.get_overloads restoration guard must be created");
            with_session(LivePolicy::from_config(&Config::default()), |session| {
            let fixture = PyModule::from_code(
                session.py,
                pyo3::ffi::c_str!("import typing\ndef plain(): pass\ntyping.get_overloads = lambda value: [object()]\n"),
                pyo3::ffi::c_str!("capture_replaced_api.py"),
                pyo3::ffi::c_str!("capture_replaced_api"),
            )?;
            let mut facts = crate::annotation::AnnotationFacts::default();
            facts.enable_capture();
            observe_capture_callable(
                &fixture.getattr("plain")?,
                &Path::from_py("capture_replaced_api.plain"),
                DefinitionOwner::ClassDefinition,
                CaptureMember::Callable,
                &mut facts,
            )?;
            assert_eq!(facts
                .capture()
                .expect("capture mode must retain its observations")
                .observations[&CaptureKey {
                path: "capture_replaced_api.plain".into(), member: CaptureMember::Callable
            }].overloads, Some(if cfg!(Py_3_11) { OverloadObservation::Empty } else { OverloadObservation::Unavailable }));
            Ok(())
        }).expect("overload capture observation must complete");
        });
    }

    #[test]
    fn preloaded_operation_requires_explicit_priming() {
        #[cfg(not(any(PyPy, GraalPy)))]
        Python::initialize();

        // The assertion is meaningful in a fresh test process. If another test has already
        // primed the process-global snapshot, the preloaded contract is already satisfied and
        // this order-independent unit test has nothing further to reject.
        Python::attach(|py| {
            if !crate::runtime_sentinels::is_primed(py) {
                let error = with_preloaded(
                    &PyModule::new(py, "unprimed_target")
                        .expect("unprimed target fixture module must be created"),
                    LivePolicy::from_config(&Config::default()),
                    |_| Ok(()),
                )
                .unwrap_err();
                assert!(error.to_string().contains("prime_live_runtime"));
            }
        });
    }
}
