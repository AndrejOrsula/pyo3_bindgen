use crate::syntax::{Ident, Path};

/// Array of forbidden attribute names that are reserved for internal use by derived traits
/// and the generated inherent class API.
///
/// The trailing five (`as_any`, `bind`, `clone_ref`, `from_py_any`, `into_py_any`) are the
/// inherent methods emitted on every generated class newtype (see `syntax::class`). A Python
/// attribute sharing one of these names would emit a second `pub fn` in the same inherent
/// `impl` block and fail to compile (`E0592`), so it must be skipped.
pub const FORBIDDEN_FUNCTION_NAMES: [&str; 10] = [
    "get_type",
    "obj",
    "py",
    "repr",
    "str",
    "as_any",
    "bind",
    "clone_ref",
    "from_py_any",
    "into_py_any",
];
/// Array of forbidden type names
pub const FORBIDDEN_TYPE_NAMES: [&str; 7] = [
    "_collections._tuplegetter",
    "AsyncState",
    "getset_descriptor",
    "member_descriptor",
    "method_descriptor",
    "property",
    "py",
];

/// Default array of blocklisted attribute names
const DEFAULT_BLOCKLIST_ATTRIBUTE_NAMES: [&str; 4] = ["builtins", "testing", "tests", "test"];

/// Configuration for `Codegen` engine.
#[derive(Debug, Clone, PartialEq, Eq, Hash, typed_builder::TypedBuilder)]
pub struct Config {
    /// Flag that determines whether to recursively generate code for all submodules of the target modules.
    #[builder(default = true)]
    pub traverse_submodules: bool,

    /// Flag that determines whether to generate code for prelude modules (Python `__all__` attribute).
    #[builder(default = true)]
    pub generate_preludes: bool,
    /// Flag that determines whether to generate code for imports.
    #[builder(default = true)]
    pub generate_imports: bool,
    /// Flag that determines whether to generate code for classes.
    #[builder(default = true)]
    pub generate_classes: bool,
    /// Flag that determines whether to generate Rust mirror enums for supported Python enum classes.
    #[builder(default = true)]
    pub generate_enums: bool,
    /// Exact Python enum paths that should keep using owning Python object wrappers instead of Rust mirror enums.
    #[builder(default)]
    pub enum_raw_fallback_paths: Vec<String>,
    /// Flag that determines whether to generate code for type variables.
    #[builder(default = true)]
    pub generate_type_vars: bool,
    /// Flag that determines whether to generate code for functions.
    #[builder(default = true)]
    pub generate_functions: bool,
    /// Flag that determines whether to generate code for properties.
    #[builder(default = true)]
    pub generate_properties: bool,
    /// Flag that determines whether to documentation for the generate code.
    /// The documentation is based on Python docstrings.
    #[builder(default = true)]
    pub generate_docs: bool,
    /// Flag that determines whether to embed lightweight provenance metadata in generated modules.
    #[builder(default = true)]
    pub generate_provenance: bool,

    /// List of blocklisted attribute names that are skipped during the code generation.
    #[builder(default = DEFAULT_BLOCKLIST_ATTRIBUTE_NAMES.iter().map(|&s| s.to_string()).collect())]
    pub blocklist_names: Vec<String>,
    /// Flag that determines whether private attributes are considered while parsing the Python code.
    #[builder(default = false)]
    pub include_private: bool,

    /// Flag that determines whether to also generate code for the dependencies of the target
    /// modules. The dependent modules are discovered from the (external) imports of the targets.
    ///
    /// Best-effort: a dependency whose module cannot be imported is skipped rather than aborting
    /// generation, and cross-package re-export coverage is incomplete — treat generated dependency
    /// bindings as a convenience, not a guarantee. Only applies to the live-introspection path.
    #[builder(default = false)]
    pub generate_dependencies: bool,

    /// Flag that suppresses the generation of Python STDOUT while parsing the Python code.
    #[builder(default = true)]
    pub suppress_python_stdout: bool,
    /// Flag that suppresses the generation of Python STDERR while parsing the Python code.
    #[builder(default = true)]
    pub suppress_python_stderr: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self::builder().build()
    }
}

impl Config {
    pub(crate) fn is_attr_allowed(
        &self,
        attr_name: &Ident,
        attr_module: &Path,
        _attr_type: &pyo3::Bound<pyo3::types::PyType>,
    ) -> bool {
        if
        // Skip always forbidden attribute names
        FORBIDDEN_FUNCTION_NAMES.contains(&attr_name.as_py()) ||
        // Skip private attributes if `include_private` is disabled
        (!self.include_private &&
            (attr_name.as_py().starts_with('_') ||
             attr_module.iter().any(|segment| segment.as_py().starts_with('_')))) ||
        // Skip blocklisted attributes
        self.blocklist_names.iter().any(|blocklist_match| {
            attr_name.as_py() == blocklist_match
        }) ||
        // Skip `__future__` attributes
        attr_module.iter().any(|segment| segment.as_py() == "__future__") ||
        // Skip `typing` attributes
        attr_module.iter().any(|segment| segment.as_py() == "typing")
        {
            false
        } else {
            true
        }
    }
}
