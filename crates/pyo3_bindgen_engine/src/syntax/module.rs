use super::naming::{self, SymbolKind};
use super::{Class, Function, Ident, Import, Path, Property, PyEnum, TypeVar};
use crate::Config;
use crate::annotation::AnnotationFacts;
use crate::report::{DomainDiagnostic, GeneratedCounts};
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use serde::Serialize;

mod generate;
mod imports;
mod ir;
mod namespace;
mod parse;
mod report;
mod submodules;
#[cfg(test)]
mod tests;

pub(crate) use crate::planning::{LocalType, LocalTypes};
pub(crate) use ir::{IrAnnotationTypes, IrSchemaAnnotations};
pub(super) use parse::live_attribute_module_path;

#[derive(Default)]
pub(crate) struct GenerationStats {
    counts: HashMap<Path, GeneratedCounts>,
    emitted_modules: HashSet<Path>,
    emitted_enums: HashSet<Path>,
    /// `Module::input_hash()` results memoized by module name, recorded during
    /// `generate()` and reused by `collect_report_entries()`. The live path's
    /// imported-module fingerprint serializes the module's whole subtree, and both
    /// call sites would otherwise compute the identical value twice per module.
    /// Keyed by name, like `counts`/`emitted_modules`: names are unique after
    /// normalized canonicalization (see `get_duplicate_modules`).
    input_hashes: HashMap<Path, String>,
    pub(crate) signatures: Vec<super::common::function_definition::ModuleSignatures>,
    pub(crate) async_tasks: Vec<crate::emission::AsyncTaskAnalysisDecision>,
    pub(crate) enum_mappings: Vec<crate::emission::EnumMappingDecision>,
}

pub(crate) struct GenerationState<'a> {
    call_builders: bool,
    explicit_none: bool,
    typed_numpy: bool,
    literal_unions: bool,
    async_adapters: bool,
    annotations: Option<&'a AnnotationFacts>,
    enum_values:
        Option<&'a std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>>,
    enum_value_observations: Option<
        &'a std::collections::BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    >,
    flag_enum_values: bool,
    open_enum_values: bool,
    enum_alias_identity: bool,
    overload_groups: Option<&'a crate::overload::OverloadEmissionMap>,
    builder_names: Option<super::class::BuilderNames>,
    diagnostics: &'a mut Vec<DomainDiagnostic>,
    stats: &'a mut GenerationStats,
    inherited_members: &'a HashMap<Path, super::class::InheritedMemberPlan>,
    selected: Option<&'a crate::emission::selected::SelectedEmission>,
}

struct EmittedImport<'a> {
    import: &'a Import,
    resolved_python_origin: Path,
    emitted_origin: Path,
    alias: syn::Ident,
    kind: SymbolKind,
}

#[derive(Default)]
struct PreludeExtraction<'py> {
    names: Vec<Ident>,
    resolved_attrs: HashMap<Ident, Bound<'py, PyAny>>,
    failed_names: HashSet<Ident>,
}

impl<'a> GenerationState<'a> {
    #[must_use]
    pub(crate) fn new(
        diagnostics: &'a mut Vec<DomainDiagnostic>,
        stats: &'a mut GenerationStats,
        inherited_members: &'a HashMap<Path, super::class::InheritedMemberPlan>,
    ) -> Self {
        Self {
            call_builders: false,
            explicit_none: false,
            typed_numpy: false,
            literal_unions: false,
            async_adapters: false,
            annotations: None,
            enum_values: None,
            enum_value_observations: None,
            flag_enum_values: false,
            open_enum_values: false,
            enum_alias_identity: false,
            overload_groups: None,
            builder_names: None,
            diagnostics,
            stats,
            inherited_members,
            selected: None,
        }
    }

    #[must_use]
    pub(crate) fn with_builder_names(mut self, names: Option<super::class::BuilderNames>) -> Self {
        self.call_builders = names.is_some();
        self.builder_names = names;
        self
    }

    #[must_use]
    pub(crate) fn with_annotation_policy(
        mut self,
        explicit_none: bool,
        typed_numpy: bool,
        literal_unions: bool,
        annotations: &'a AnnotationFacts,
    ) -> Self {
        self.explicit_none = explicit_none;
        self.typed_numpy = typed_numpy;
        self.literal_unions = literal_unions;
        self.annotations = Some(annotations);
        self
    }

    #[must_use]
    pub(crate) fn with_async_adapters(mut self, enabled: bool) -> Self {
        self.async_adapters = enabled;
        self
    }

    #[must_use]
    pub(crate) fn async_callable_handle(
        &self,
        path: &str,
        role: crate::annotation::AsyncRole,
    ) -> bool {
        self.async_adapters
            && self
                .annotations
                .is_some_and(|facts| facts.get_async_callable(path, role).is_some())
    }

    #[must_use]
    pub(crate) fn with_selection(
        mut self,
        selected: Option<&'a crate::emission::selected::SelectedEmission>,
    ) -> Self {
        self.selected = selected;
        self
    }

    #[must_use]
    pub(crate) fn with_overload_groups(
        mut self,
        groups: Option<&'a crate::overload::OverloadEmissionMap>,
    ) -> Self {
        self.overload_groups = groups;
        self
    }

    #[must_use]
    pub(crate) fn with_enum_values(
        mut self,
        values: Option<
            &'a std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
        >,
        observations: Option<
            &'a std::collections::BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
        >,
        options: &crate::GenerationOptions,
    ) -> Self {
        self.enum_values = values;
        self.enum_value_observations = observations;
        self.flag_enum_values = options.flag_enum_values();
        self.open_enum_values = options.open_enum_values();
        self.enum_alias_identity = options.enum_alias_identity();
        self
    }
}

impl GenerationStats {
    #[must_use]
    pub(crate) fn with_input_hashes(input_hashes: HashMap<Path, String>) -> Self {
        Self {
            input_hashes,
            ..Self::default()
        }
    }
}

/// The valid Rust identifier a class would be generated under (its `s_`-sanitized
/// newtype name), or [`None`] if it would be skipped.
#[must_use]
pub(super) fn class_rust_ident(class: &Class) -> Option<syn::Ident> {
    class
        .nested_rust_segments
        .as_ref()
        .and_then(|segments| segments.last())
        .and_then(|name| syn::parse_str(name).ok())
        .or_else(|| naming::rust_ident(class.name.name(), SymbolKind::Class))
}

/// The valid Rust identifier an enum would be generated under (its `e_`-sanitized name),
/// or [`None`] if it would be skipped.
#[must_use]
fn enum_rust_ident(py_enum: &PyEnum) -> Option<syn::Ident> {
    naming::rust_ident(py_enum.name.name(), SymbolKind::Enum)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub(crate) struct Module {
    pub(crate) name: Path,
    pub(crate) prelude: Vec<Ident>,
    pub(crate) imports: Vec<Import>,
    pub(crate) submodules: Vec<Self>,
    pub(crate) enums: Vec<PyEnum>,
    pub(crate) classes: Vec<Class>,
    /// Live Python class names reserved for the opt-in companion namespace.
    #[serde(skip)]
    pub(crate) nested_reserved_names: Vec<Ident>,
    pub(crate) type_vars: Vec<TypeVar>,
    pub(crate) functions: Vec<Function>,
    pub(crate) properties: Vec<Property>,
    pub(crate) docstring: Option<String>,
    pub(crate) is_package: bool,
    #[serde(skip)]
    pub(crate) source_code: Option<String>,
    #[serde(skip)]
    pub(crate) diagnostics: Vec<DomainDiagnostic>,
    /// Content-derived hash of the source IR (external-IR path only).
    ///
    /// `Some` only when this module was built via [`Self::from_ir_in_schema`]. Live
    /// imported modules instead derive their drift hash from the complete inspected
    /// structure.
    #[serde(skip)]
    pub(crate) ir_input_hash: Option<String>,
    /// Whether canonicalization synthesized this node solely to own dotted IR modules.
    /// Authored nodes take precedence when same-named siblings are merged.
    #[serde(skip)]
    pub(crate) is_synthetic_external_ir_parent: bool,
}

impl Module {
    /// Structural resources directly owned by this module (excluding submodules).
    ///
    /// Imports and preludes are references rather than definitions. Enum variants and aliases,
    /// class members, module members, type variables, and every module node are definitions.
    pub(crate) fn direct_resource_shape(&self) -> crate::resource::StructuralResources {
        let mut resources = crate::resource::StructuralResources {
            definitions: 1 + self.type_vars.len(),
            recursion_depth: 1,
            model_nodes: 1
                + self.prelude.len()
                + self.imports.len()
                + self.type_vars.len()
                + self.nested_reserved_names.len()
                + self.diagnostics.len(),
        };
        let resource_shapes = self
            .enums
            .iter()
            .map(PyEnum::resource_shape)
            .chain(self.classes.iter().map(Class::resource_shape))
            .chain(self.functions.iter().map(Function::resource_shape))
            .chain(self.properties.iter().map(Property::resource_shape));
        for shape in resource_shapes {
            resources.definitions += shape.definitions;
            resources.model_nodes += shape.model_nodes;
            resources.recursion_depth = resources.recursion_depth.max(shape.recursion_depth);
        }
        resources
    }

    /// Whether this module (recursively, including submodules) references a
    /// collection-protocol type that lowers to the generic `PyCollection<T>` wrapper.
    #[must_use]
    pub(crate) fn mentions_enabled_collection(&self, cfg: &Config) -> bool {
        (cfg.generate_functions && self.functions.iter().any(Function::mentions_collection))
            || (cfg.generate_properties
                && self.properties.iter().any(Property::mentions_collection))
            || (cfg.generate_classes
                && self
                    .classes
                    .iter()
                    .any(|class| class.mentions_enabled_collection(cfg)))
            || (cfg.traverse_submodules
                && self
                    .submodules
                    .iter()
                    .any(|module| module.mentions_enabled_collection(cfg)))
    }
}
