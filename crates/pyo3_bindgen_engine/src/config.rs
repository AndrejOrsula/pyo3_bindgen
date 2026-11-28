use crate::syntax::{Ident, Path};

/// Array of forbidden type names.
pub const FORBIDDEN_TYPE_NAMES: [&str; 7] = [
    "_collections._tuplegetter",
    "AsyncState",
    "getset_descriptor",
    "member_descriptor",
    "method_descriptor",
    "property",
    "py",
];

/// Default array of blocklisted attribute names.
const DEFAULT_BLOCKLIST_ATTRIBUTE_NAMES: [&str; 4] = ["builtins", "testing", "tests", "test"];

/// Options for [`crate::Codegen`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, typed_builder::TypedBuilder)]
pub struct Config {
    /// Recursively generate bindings for target submodules.
    #[builder(default = true)]
    pub traverse_submodules: bool,

    /// Generate bindings for names in Python's `__all__`.
    #[builder(default = true)]
    pub generate_preludes: bool,
    /// Generate bindings for imports.
    #[builder(default = true)]
    pub generate_imports: bool,
    /// Generate bindings for classes.
    #[builder(default = true)]
    pub generate_classes: bool,
    /// Generate enum bindings.
    ///
    /// When disabled, neither Rust mirror enums nor owning-class fallbacks are emitted in
    /// live-introspection or external-IR mode. Ordinary classes remain enabled according to
    /// [`Config::generate_classes`].
    #[builder(default = true)]
    pub generate_enums: bool,
    /// Exact live Python enum paths to emit as owning wrappers instead of Rust mirror enums.
    ///
    /// Live-introspection only. External IR ignores this list; model an owning wrapper as
    /// `ClassIr`, or use `enum_ir_class_fallback` for an unrepresentable `EnumIr`.
    #[builder(default = Vec::new())]
    pub enum_raw_fallback_paths: Vec<String>,
    /// External-IR only: emit an owning Python wrapper when an `EnumIr` cannot become a mirror
    /// enum (invalid or colliding names, dangling aliases, or no members). Reports
    /// `enum_ir_mirror_fallback`, distinct from the live fallback code.
    ///
    /// Off by default. Signatures use the newtype, and `set[E]` becomes `Bound<PySet>`
    /// instead of `HashSet<E>`. Independent of `lenient_external_ir`.
    #[builder(default = false)]
    pub enum_ir_class_fallback: bool,
    /// External-IR only: treat mirror enums as member strings rather than Python `enum.Enum`
    /// classes, for sources such as Blender RNA properties.
    ///
    /// String-backed enums round-trip through their string value (`as_py_name`/
    /// `from_py_name`) instead of importing a nonexistent Python enum class.
    ///
    /// This whole-run override enables string backing for every mirror enum. Prefer the
    /// per-enum [`crate::schema::EnumIr::string_backed`] field when the producer can set it;
    /// either setting enables string backing.
    ///
    /// Off by default. Has no effect on live introspection.
    #[builder(default = false)]
    pub enum_ir_string_backed: bool,
    /// Generate bindings for type variables.
    #[builder(default = true)]
    pub generate_type_vars: bool,
    /// Generate bindings for module functions and class methods.
    #[builder(default = true)]
    pub generate_functions: bool,
    /// Generate bindings for module and class properties.
    #[builder(default = true)]
    pub generate_properties: bool,
    /// Whether to include available Python or IR docstrings in generated Rust documentation.
    /// Live capture also uses this flag to retain or omit docstrings in its schema.
    /// Replay independently selects whether retained docstrings appear in generated Rust.
    #[builder(default = true)]
    pub generate_docs: bool,
    /// Embed lightweight provenance metadata in generated modules.
    #[builder(default = true)]
    pub generate_provenance: bool,

    /// Attribute names to skip during generation.
    ///
    /// Only applies to the live-introspection path; the external-IR path emits exactly
    /// the members present in the supplied schema.
    #[builder(default = DEFAULT_BLOCKLIST_ATTRIBUTE_NAMES.iter().map(|&s| s.to_owned()).collect())]
    pub blocklist_names: Vec<String>,
    /// Include private attributes during live introspection.
    ///
    /// Only applies to the live-introspection path; the external-IR path emits exactly
    /// the members present in the supplied schema.
    #[builder(default = false)]
    pub include_private: bool,

    /// Use the deduplicated object model for live hierarchies: classes carry their own members
    /// and inherit ancestor members through `*Methods` supertraits. When disabled, subclasses
    /// redeclare inherited members using the flat interface.
    ///
    /// Only applies to the live-introspection path; the external-IR path always emits the
    /// deduplicated model.
    ///
    /// Python's C3 order resolves same-named ancestor members, including across modules.
    /// A callable generated trait method can receive a forwarder when it wins.
    #[builder(default = true)]
    pub deduplicate_inherited_members: bool,

    /// Add an inherent forwarder for each callable own or inherited method, allowing concrete
    /// generated types to call `obj.name(py)` without importing a `*Methods` trait. In generic
    /// code with only `T: *Methods`, use UFCS to select among same-named supertrait methods.
    ///
    /// When disabled, call members through their `*Methods` traits. This reduces output size
    /// by omitting one inherent method per callable member.
    ///
    /// Applies wherever the deduplicated object model is emitted: the external-IR path (always)
    /// and the deduplicated live-introspection path. A flat live class has no `*Methods` trait
    /// indirection and is unaffected.
    #[builder(default = true)]
    pub generate_inherent_forwarders: bool,

    /// External-IR only: accept flag (`is_flag`) or open (`is_open`) enums without
    /// per-enum `plain_mirror`. They become plain Rust enums, which cannot represent bitwise
    /// combinations or unknown future values.
    ///
    /// Off by default because this drops enum semantics. Required positional parameters after
    /// defaults are accepted in either mode. Live introspection is unaffected.
    #[builder(default = false)]
    pub lenient_external_ir: bool,

    /// Also generate bindings for dependencies discovered from target imports.
    ///
    /// Live-introspection only and best-effort: unimportable dependencies are skipped, and
    /// cross-package re-exports may be missed.
    #[builder(default = false)]
    pub generate_dependencies: bool,

    /// Live discovery is best-effort by default; enable this to fail when submodule or dependency
    /// discovery is incomplete. Has no effect on external IR.
    #[builder(default = false)]
    pub strict_completeness: bool,

    /// Suppress Python stdout during parsing.
    #[builder(default = true)]
    pub suppress_python_stdout: bool,
    /// Suppress Python stderr during parsing.
    #[builder(default = true)]
    pub suppress_python_stderr: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self::builder().build()
    }
}

impl Config {
    /// Clone the portions of configuration whose identity is a canonical set.
    pub(crate) fn canonicalized_identity(&self) -> Self {
        let mut config = self.clone();
        config.enum_raw_fallback_paths.sort();
        config.enum_raw_fallback_paths.dedup();
        config.blocklist_names.sort();
        config.blocklist_names.dedup();
        config
    }

    pub(crate) fn is_attr_allowed(&self, attr_name: &Ident, attr_module: &Path) -> bool {
        self.is_name_allowed(attr_name) && self.is_module_allowed(attr_module)
    }

    /// Name-only half of [`Config::is_attr_allowed`]: the rejections that depend solely on
    /// the attribute's own name -- a private `_` prefix (when `include_private` is disabled)
    /// or a blocklisted name. Split out so a caller can discard an attribute -- the majority
    /// on a class, dominated by dunders -- by name alone, before paying for the
    /// `__module__` lookup and type object the module-path checks would otherwise require.
    pub(crate) fn is_name_allowed(&self, attr_name: &Ident) -> bool {
        if !self.include_private && attr_name.as_py().starts_with('_') {
            return false;
        }
        !self
            .blocklist_names
            .iter()
            .any(|blocklist_match| attr_name.as_py() == blocklist_match)
    }

    /// Module-path half of [`Config::is_attr_allowed`]: the rejections that depend on the
    /// attribute type's defining module -- a private segment (when `include_private` is
    /// disabled), or the top-level `__future__` or `typing` module itself. A package's own
    /// submodule of that name, such as `numpy.typing`, is ordinary API. Apply only after
    /// [`Config::is_name_allowed`].
    pub(crate) fn is_module_allowed(&self, attr_module: &Path) -> bool {
        if !self.include_private
            && attr_module
                .iter()
                .any(|segment| segment.as_py().starts_with('_'))
        {
            return false;
        }
        !matches!(
            attr_module.first().map(Ident::as_py),
            Some("__future__" | "typing")
        )
    }
}
