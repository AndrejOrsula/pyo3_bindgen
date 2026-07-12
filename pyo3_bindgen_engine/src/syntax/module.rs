use super::naming::{rust_ident, NameAllocator, SymbolKind, SymbolTable};
use super::{
    AttributeVariant, Class, Function, FunctionImplementation, FunctionType, Ident, Import,
    ImportMode, Path, Property, PropertyOwner, PyEnum, PyEnumParse, TypeVar,
};
use crate::{
    report::{GeneratedCounts, GenerationDiagnostic, ModuleReport},
    Config, Result,
};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use serde::Serialize;

const IMPORTED_MODULE_FINGERPRINT_KIND: &str = "pyo3_bindgen.imported_module";

#[derive(Serialize)]
struct ImportedModuleFingerprint<'a> {
    kind: &'static str,
    module: &'a Module,
}

#[derive(Default)]
pub(crate) struct GenerationStats {
    counts: HashMap<Path, GeneratedCounts>,
    emitted_modules: HashSet<Path>,
    emitted_enums: HashSet<Path>,
}

pub(crate) struct GenerationState<'a> {
    diagnostics: &'a mut Vec<GenerationDiagnostic>,
    stats: &'a mut GenerationStats,
}

impl<'a> GenerationState<'a> {
    pub(crate) fn new(
        diagnostics: &'a mut Vec<GenerationDiagnostic>,
        stats: &'a mut GenerationStats,
    ) -> Self {
        Self { diagnostics, stats }
    }
}

/// The valid Rust identifier a class would be generated under (its `s_`-sanitized
/// newtype name), or [`None`] if it would be skipped.
fn class_rust_ident(class: &Class) -> Option<syn::Ident> {
    rust_ident(class.name.name(), SymbolKind::Class)
}

/// The valid Rust identifier an enum would be generated under (its `e_`-sanitized name),
/// or [`None`] if it would be skipped.
fn enum_rust_ident(py_enum: &PyEnum) -> Option<syn::Ident> {
    rust_ident(py_enum.name.name(), SymbolKind::Enum)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Module {
    pub name: Path,
    pub prelude: Vec<Ident>,
    pub imports: Vec<Import>,
    pub submodules: Vec<Module>,
    pub enums: Vec<PyEnum>,
    pub classes: Vec<Class>,
    pub type_vars: Vec<TypeVar>,
    pub functions: Vec<Function>,
    pub properties: Vec<Property>,
    pub docstring: Option<String>,
    pub is_package: bool,
    #[serde(skip)]
    pub source_code: Option<String>,
    #[serde(skip)]
    pub diagnostics: Vec<GenerationDiagnostic>,
    /// Content-derived hash of the source IR (external-IR path only).
    ///
    /// `Some` only when this module was built via [`Self::from_ir`]. Live imported
    /// modules instead derive their drift hash from the complete inspected structure.
    #[serde(skip)]
    pub ir_input_hash: Option<String>,
}

impl Module {
    pub fn empty(py: pyo3::Python, name: Path) -> Result<Self> {
        let module = py.import(name.to_py().as_str())?;

        // Extract the docstring of the module
        let docstring = {
            let docstring = module.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        Ok(Self {
            name,
            prelude: Vec::default(),
            imports: Vec::default(),
            submodules: Vec::default(),
            enums: Vec::default(),
            classes: Vec::default(),
            type_vars: Vec::default(),
            functions: Vec::default(),
            properties: Vec::default(),
            docstring,
            is_package: true,
            source_code: None,
            diagnostics: Vec::default(),
            ir_input_hash: None,
        })
    }

    /// `pyo3`-free empty-parent constructor used while canonicalizing the IR tree.
    ///
    /// Unlike [`Self::empty`], this never imports anything: it produces a bare
    /// package node with no docstring.
    pub fn empty_local(name: Path) -> Self {
        Self {
            name,
            prelude: Vec::default(),
            imports: Vec::default(),
            submodules: Vec::default(),
            enums: Vec::default(),
            classes: Vec::default(),
            type_vars: Vec::default(),
            functions: Vec::default(),
            properties: Vec::default(),
            docstring: None,
            is_package: true,
            source_code: None,
            diagnostics: Vec::default(),
            ir_input_hash: None,
        }
    }

    /// Construct a [`Module`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings, recursing for
    /// submodules. The IR `Vec` order is preserved exactly. `ir_input_hash` is set
    /// to a content-derived hash of the source [`crate::schema::ModuleIr`], making
    /// the drift gate deterministic and independent of any Python interpreter.
    pub fn from_ir(cfg: &Config, ir: &crate::schema::ModuleIr) -> Result<Self> {
        let name = Path::from_py(&ir.name);

        // Every emitted item derives its Rust ident from the last segment of its dotted
        // name via `Path::name()` (`segments.last()`), which panics on an empty path.
        // A blank name in the IR (e.g. `""` or a stray `"."`) would otherwise crash deep
        // in `generate` instead of surfacing here. Reject such names at the ingestion
        // boundary with a clear error.
        for class in &ir.classes {
            if Path::from_py(&class.name).is_empty() {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Class name must not be empty (in module '{}')",
                    ir.name
                )));
            }
            for method in &class.methods {
                if Path::from_py(&method.name).is_empty() {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method name must not be empty (in class '{}')",
                        class.name
                    )));
                }
            }
            for property in &class.properties {
                if Path::from_py(&property.name).is_empty() {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Property name must not be empty (in class '{}')",
                        class.name
                    )));
                }
            }
        }
        for py_enum in &ir.enums {
            if Path::from_py(&py_enum.name).is_empty() {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Enum name must not be empty (in module '{}')",
                    ir.name
                )));
            }
        }

        // Module-level functions and properties are dispatched via their parent module
        // (`self.name.parent()`), so their names must be fully-qualified (dotted).
        // Reject a bare name up front with a clear error instead of panicking on the
        // missing parent deep in `generate`.
        for function in &ir.functions {
            if !matches!(function.kind, crate::schema::FunctionKindIr::Method { .. })
                && Path::from_py(&function.name).len() < 2
            {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Module-level function '{}' must be a fully-qualified dotted name \
                     (e.g. '{}.{}')",
                    function.name, ir.name, function.name
                )));
            }
        }
        for property in &ir.properties {
            if Path::from_py(&property.name).len() < 2 {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Module-level property '{}' must be a fully-qualified dotted name \
                     (e.g. '{}.{}')",
                    property.name, ir.name, property.name
                )));
            }
        }

        let prelude = ir.prelude.iter().map(|item| Ident::from_py(item)).collect();
        let imports = ir
            .imports
            .iter()
            .map(|import| Import::new(Path::from_py(&import.origin), Path::from_py(&import.target)))
            .collect();
        let submodules = ir
            .submodules
            .iter()
            .map(|submodule| Self::from_ir(cfg, submodule))
            .collect::<Result<Vec<_>>>()?;
        let enums = ir
            .enums
            .iter()
            .map(|py_enum| PyEnum::from_ir(cfg, py_enum))
            .collect::<Result<Vec<_>>>()?;
        let classes = ir
            .classes
            .iter()
            .map(|class| Class::from_ir(cfg, class))
            .collect::<Result<Vec<_>>>()?;
        let type_vars = ir
            .type_vars
            .iter()
            .map(|type_var| TypeVar::from_ir(type_var))
            .collect();
        let mut diagnostics = Vec::new();
        let functions = ir
            .functions
            .iter()
            .filter_map(|function| match &function.kind {
                // Methods are meaningless at module scope; match the live path, which
                // warns and emits no binding for them, instead of silently generating
                // a free function from a `Method` kind.
                crate::schema::FunctionKindIr::Method { .. } => {
                    crate::report::warn(
                        &mut diagnostics,
                        "module_method_skipped",
                        function.name.clone(),
                        format!(
                            "Methods in modules are not supported: '{}'. Bindings will not be generated.",
                            function.name
                        ),
                    );
                    None
                }
                kind => Some(Function::from_ir(
                    cfg,
                    function,
                    FunctionType::from_ir_kind(kind, None),
                )),
            })
            .collect::<Result<Vec<_>>>()?;
        let properties = ir
            .properties
            .iter()
            .map(|property| Property::from_ir(cfg, property, PropertyOwner::Module))
            .collect::<Result<Vec<_>>>()?;

        // Content-derived hash of the source IR (stable across regenerations).
        let ir_bytes = serde_json::to_vec(ir).map_err(|error| {
            crate::PyBindgenError::CodegenError(format!(
                "failed to serialize external IR input for module '{}': {error}",
                ir.name
            ))
        })?;
        let ir_input_hash = Some(crate::report::stable_hash(ir_bytes));

        Ok(Self {
            name,
            prelude,
            imports,
            submodules,
            enums,
            classes,
            type_vars,
            functions,
            properties,
            docstring: ir.docstring.clone(),
            is_package: ir.is_package,
            source_code: None,
            diagnostics,
            ir_input_hash,
        })
    }

    /// Whether this module (recursively, including submodules) references a
    /// collection-protocol type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_collection(&self) -> bool {
        self.functions.iter().any(Function::mentions_collection)
            || self.properties.iter().any(Property::mentions_collection)
            || self.classes.iter().any(Class::mentions_collection)
            || self.submodules.iter().any(Self::mentions_collection)
    }

    pub fn parse(cfg: &Config, module: &pyo3::Bound<pyo3::types::PyModule>) -> Result<Self> {
        let name = Path::from_live_module(&module.name()?.to_string())?;
        Self::parse_named(cfg, module, name)
    }

    pub(crate) fn parse_named(
        cfg: &Config,
        module: &pyo3::Bound<pyo3::types::PyModule>,
        name: Path,
    ) -> Result<Self> {
        let py = module.py();

        // Resolve `dir()` once. Custom modules may implement a stateful `__dir__`,
        // and prelude comparison must describe the same attribute snapshot that is
        // subsequently parsed.
        let attr_names = module
            .dir()?
            .iter()
            .map(|attr_name| {
                let attr_name = attr_name.to_string();
                Ident::try_from_py(&attr_name, || {
                    format!("module '{name}' __dir__ returned an empty attribute name")
                })
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .unique()
            .collect_vec();

        // Extract the index of the module as prelude (if enabled)
        let prelude = if cfg.generate_preludes {
            Self::extract_prelude(cfg, module, &name, &attr_names)?
        } else {
            Vec::new()
        };

        // Determine if the module is a package that contains submodules
        let is_package = module.hasattr(pyo3::intern!(py, "__path__"))?;

        // Extract the list of all submodules for packages
        let mut submodules_to_process = if is_package {
            Self::extract_submodules(cfg, module, &name)?
        } else {
            HashSet::default()
        };

        // Initialize lists for all other members of the module
        let mut imports = Vec::new();
        let mut conflicting_imports = Vec::new();
        let mut enums = Vec::new();
        let mut classes: Vec<Class> = Vec::new();
        let mut type_vars = Vec::new();
        let mut functions = Vec::new();
        let mut properties = Vec::new();
        let diagnostics = std::cell::RefCell::new(Vec::new());

        // Extract the list of all attribute names in the module
        attr_names
            .into_iter()
            // TODO: Try to first access the attribute via __dict__ because Python's descriptor protocol might change the attributes obtained via getattr()
            //       - For example, classmethod and staticmethod are converted to method/function
            //       - However, this might also change some of the parsing and it would need to be fixed
            // Expand each attribute to a tuple of (attr, attr_name, attr_module, attr_type)
            .filter_map(|attr_name| {
                if let Ok(attr) = module.getattr(attr_name.as_py()) {

                    let attr_module = Path::from_py(
                        &attr
                        .getattr(pyo3::intern!(py, "__module__"))
                        .map(|a| a.to_string())
                        .unwrap_or_default(),
                    );
                    let attr_type = attr.get_type();

                    Some((attr, attr_name, attr_module, attr_type))
                } else {
                    crate::report::warn(
                        &mut diagnostics.borrow_mut(),
                        "attribute_access_failed",
                        name.to_py(),
                        format!(
                            "Cannot get attribute '{attr_name}' of '{name}' even though it is listed in its `__dir__`. Bindings will not be generated.",
                        ),
                    );
                    None
                }
            })
            // Filter attributes based on various configurable conditions
            .filter(|(_attr, attr_name, attr_module, attr_type)| {
                cfg.is_attr_allowed(attr_name, attr_module, attr_type)
            })
            // Iterate over the remaining attributes and parse them
            .try_for_each(|(attr, attr_name, attr_module, attr_type)| {
                let attr_name_full = name.join(&attr_name.clone().into());
                match AttributeVariant::determine(py, &attr, &attr_type, &attr_module, &name, true)
                    ?
                {
                    AttributeVariant::Import => {
                        let origin = attr_module.join(&Path::from_py(
                            &attr
                                .getattr(pyo3::intern!(py, "__name__"))
                                .map(|a| a.to_string())
                                .unwrap_or(attr_name.as_py().to_owned()),
                        ));

                        // Skip if the origin is the same as the target
                        if origin == attr_name_full {
                            return Ok(());
                        }

                        // Make sure the origin attribute is allowed (each segment of the path)
                        let is_origin_attr_allowed = (0..origin.len()).all(|i| {
                            let attr_name = &origin[i];
                            let attr_module = origin[..i].into();
                            let attr_type = if i == origin.len() - 1 {
                                attr_type.clone()
                            } else {
                                py.get_type::<pyo3::types::PyModule>()
                            };
                            cfg.is_attr_allowed(attr_name, &attr_module, &attr_type)
                        });
                        if !is_origin_attr_allowed {
                            return Ok(());
                        }

                        // Determine if the import overwrites a submodule
                        let import_overwrites_submodule = submodules_to_process.contains(&attr_name);

                        // Generate the import
                        let import = Import::new(origin, attr_name_full);

                        // Add the import to the appropriate list
                        if import_overwrites_submodule {
                            conflicting_imports.push(import);
                        } else {
                            imports.push(import);
                        }
                    }
                    AttributeVariant::Module => {
                        // Note: This should technically not be necessary as `Self::extract_submodules` is supposed to extract all submodules
                        submodules_to_process.insert(attr_name.clone());
                    }
                    AttributeVariant::Class => {
                        let class_type = attr.cast().unwrap_or_else(|_| unreachable!(
                            "The attribute is known to be a class at this point"
                        ));
                        let force_raw_enum_fallback = cfg
                            .enum_raw_fallback_paths
                            .iter()
                            .any(|path| path == &attr_name_full.to_py());
                        if cfg.generate_enums && !force_raw_enum_fallback {
                            match PyEnum::classify(class_type)? {
                                PyEnumParse::Supported => {
                                    match PyEnum::parse(cfg, class_type, attr_name_full.clone()) {
                                        Ok(py_enum) => {
                                            enums.push(py_enum);
                                            return Ok(());
                                        }
                                        Err(err) => {
                                            crate::report::warn(
                                                &mut diagnostics.borrow_mut(),
                                                "enum_mirror_fallback",
                                                attr_name_full.to_py(),
                                                format!(
                                                    "Python enum '{name}.{attr_name}' could not be generated as a Rust enum ({err}). Falling back to a Python object wrapper.",
                                                ),
                                            );
                                        }
                                    }
                                }
                                PyEnumParse::Unsupported => {
                                    crate::report::warn(
                                        &mut diagnostics.borrow_mut(),
                                        "enum_flag_fallback",
                                        attr_name_full.to_py(),
                                        format!(
                                            "Flag-style enum '{name}.{attr_name}' is not yet supported as a Rust enum. Falling back to a Python object wrapper.",
                                        ),
                                    );
                                }
                                PyEnumParse::NotEnum => {}
                            }
                        } else if force_raw_enum_fallback
                            && matches!(PyEnum::classify(class_type)?, PyEnumParse::Supported)
                        {
                            crate::report::warn(
                                &mut diagnostics.borrow_mut(),
                                "enum_configured_raw_fallback",
                                attr_name_full.to_py(),
                                format!(
                                    "Python enum '{name}.{attr_name}' is configured for raw fallback. Generating a Python object wrapper.",
                                ),
                            );
                        }
                        let class = Class::parse(
                            cfg,
                            class_type,
                            attr_name_full,
                            &mut diagnostics.borrow_mut(),
                        )?;
                        classes.push(class);
                    }
                    AttributeVariant::TypeVar => {
                        let type_var = TypeVar::new(attr_name_full);
                        type_vars.push(type_var);
                    }
                    AttributeVariant::Function | AttributeVariant::Method => {
                        let function = Function::parse(
                            cfg,
                            &attr,
                            attr_name_full,
                            FunctionType::Function,
                            &mut diagnostics.borrow_mut(),
                        )?;
                        functions.push(function);
                    }
                    AttributeVariant::Closure => {
                        let function = Function::parse(
                            cfg,
                            &attr,
                            attr_name_full,
                            FunctionType::Closure,
                            &mut diagnostics.borrow_mut(),
                        )?;
                        functions.push(function);
                    }
                    AttributeVariant::Property => {
                        let property = Property::parse(
                            cfg,
                            &attr,
                            attr_name_full,
                            PropertyOwner::Module,
                        )
                        ?;
                        properties.push(property);
                    }
                }
                Result::Ok(())
            })?;

        // Process submodules
        let submodules = if cfg.traverse_submodules {
            let mut submodules_to_process = submodules_to_process.into_iter().collect_vec();
            submodules_to_process.sort_unstable();
            submodules_to_process
                .into_iter()
                .filter_map(|submodule_name| {
                    let full_submodule_name = name.join(&submodule_name.clone().into());

                    // Handle submodules that are overwritten by imports separately
                    if let Some(conflicting_import) = conflicting_imports
                        .iter()
                        .find(|import| import.target == full_submodule_name)
                    {
                        if let Ok(submodule) = py
                            .import(full_submodule_name.to_py().as_str())
                            .map_err(crate::PyBindgenError::from)
                            .map(|attr| {
                                <pyo3::Bound<'_, PyAny> as Clone>::clone(&attr)
                                    .cast_into::<pyo3::types::PyModule>()
                                    .unwrap()
                            })
                            .and_then(|module| Self::parse(cfg, &module))
                        {
                            // It could be any attribute, so all of them need to be checked
                            if let Some(mut import) = submodule
                                .imports
                                .into_iter()
                                .find(|import| import.target == conflicting_import.origin)
                            {
                                import.target = conflicting_import.target.clone();
                                imports.push(import);
                            }
                            if let Some(mut class) = submodule
                                .classes
                                .into_iter()
                                .find(|class| class.name == conflicting_import.origin)
                            {
                                class.name = conflicting_import.target.clone();
                                classes.push(class);
                            }
                            if let Some(mut py_enum) = submodule
                                .enums
                                .into_iter()
                                .find(|py_enum| py_enum.name == conflicting_import.origin)
                            {
                                py_enum.name = conflicting_import.target.clone();
                                enums.push(py_enum);
                            }
                            if let Some(mut type_var) = submodule
                                .type_vars
                                .into_iter()
                                .find(|type_var| type_var.name == conflicting_import.origin)
                            {
                                type_var.name = conflicting_import.target.clone();
                                type_vars.push(type_var);
                            }
                            if let Some(mut function) = submodule
                                .functions
                                .into_iter()
                                .find(|function| function.name == conflicting_import.origin)
                            {
                                function.name = conflicting_import.target.clone();
                                functions.push(function);
                            }
                            if let Some(mut property) = submodule
                                .properties
                                .into_iter()
                                .find(|property| property.name == conflicting_import.origin)
                            {
                                property.name = conflicting_import.target.clone();
                                properties.push(property);
                            }
                        }
                        return None;
                    }

                    // Try to import both as a package and as a attribute of the current module
                    py.import(full_submodule_name.to_py().as_str())
                        .or_else(|_| {
                            module
                                .getattr(submodule_name.as_py())
                                .and_then(|attr| Ok(attr.cast_into::<pyo3::types::PyModule>()?))
                        })
                        .ok()
                })
                .map(|submodule| Self::parse(cfg, &submodule))
                .collect::<Result<_>>()?
        } else {
            Vec::default()
        };

        // Extract the docstring of the module
        let docstring = {
            let docstring = module.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        Ok(Self {
            name,
            prelude,
            imports,
            submodules,
            enums,
            classes,
            type_vars,
            functions,
            properties,
            docstring,
            is_package,
            source_code: None,
            diagnostics: diagnostics.into_inner(),
            ir_input_hash: None,
        })
    }

    pub fn generate(
        &self,
        cfg: &Config,
        top_level_modules: &[Self],
        all_types: &[Path],
        enum_types: &HashSet<Path>,
        import_mode: &ImportMode,
        state: &mut GenerationState<'_>,
    ) -> Result<proc_macro2::TokenStream> {
        self.validate_type_namespace(cfg, top_level_modules)?;
        let mut counts = GeneratedCounts::default();
        let mut output = proc_macro2::TokenStream::new();

        // Extra configuration for top-level modules
        let is_top_level = top_level_modules.contains(self);
        if is_top_level {
            output.extend(quote::quote! {
                #[allow(
                    clippy::all,
                    clippy::nursery,
                    clippy::pedantic,
                    non_camel_case_types,
                    non_snake_case,
                    non_upper_case_globals,
                    unused
                )]
            });
        }

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                output.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Get the names of all functions to avoid name clashes
        let mut scoped_function_names = NameAllocator::from_python_names(
            self.functions.iter().map(|function| function.name.name()),
            SymbolKind::Function,
        );
        scoped_function_names
            .reserve_generated_module_values(cfg.generate_provenance, self.source_code.is_some());

        // Get all local types mapped to the full path
        let local_types = all_types
            .iter()
            .cloned()
            .map(|path| {
                let relative_path = self.name.relative_to(&path, false);
                (path, relative_path)
            })
            .chain(self.imports.iter().flat_map(|import| {
                all_types
                    .iter()
                    .filter(|&path| path.starts_with(&import.origin))
                    .map(|path| {
                        let imported_path = {
                            if let Some(stripped_path) = path
                                .to_py()
                                .strip_prefix(&format!("{}.", import.origin.to_py()))
                            {
                                let mut path = Path::from_py(stripped_path);
                                // Overwrite the first segment with the target name to support aliasing
                                import.target.name().clone_into(&mut path[0]);
                                path
                            } else {
                                import.target.name().to_owned().into()
                            }
                        };
                        let relative_path = self.name.relative_to(path, false);
                        (imported_path, relative_path)
                    })
            }))
            // On the external-IR path, expose the generic `PyCollection<T>`
            // wrapper (emitted once at the generated root) under a reserved key so
            // `typing::into_rs` can lower `Type::Collection` to a module-relative
            // path, exactly like any other cross-type reference. Gated to the IR path
            // so the live introspection output stays byte-identical (the live path
            // never produces `Type::Collection`, but the entry is omitted regardless).
            .chain(import_mode.is_static().then(|| {
                let key = Path::from_rs(crate::syntax::class::COLLECTION_WRAPPER_NAME);
                let relative_path = self.name.relative_to(&key, false);
                (key, relative_path)
            }))
            .collect();

        // Generate the module content
        let mut module_content = proc_macro2::TokenStream::new();
        // Imports
        if cfg.generate_imports {
            for import in self.imports.iter().filter(|import| {
                top_level_modules
                    .iter()
                    .any(|module| module.check_path_exists_recursive(&import.origin, false))
            }) {
                let generated = import.generate(cfg)?;
                if !generated.is_empty() {
                    counts.imports += 1;
                    module_content.extend(generated);
                }
            }
        }
        // Type variables
        if cfg.generate_type_vars {
            for type_var in &self.type_vars {
                let generated = type_var.generate(cfg, state.diagnostics)?;
                if !generated.is_empty() {
                    counts.type_vars += 1;
                    module_content.extend(generated);
                }
            }
        }
        // Enums
        if cfg.generate_enums {
            for py_enum in &self.enums {
                let generated = py_enum.generate(cfg, import_mode, state.diagnostics)?;
                if !generated.is_empty() {
                    counts.enums += 1;
                    state.stats.emitted_enums.insert(py_enum.name.clone());
                    module_content.extend(generated);
                }
            }
        }
        // Classes
        if cfg.generate_classes {
            for class in &self.classes {
                let generated = class.generate(
                    cfg,
                    &local_types,
                    enum_types,
                    state.diagnostics,
                    import_mode,
                )?;
                if !generated.is_empty() {
                    counts.classes += 1;
                    module_content.extend(generated);
                }
            }
        }
        // Functions
        if cfg.generate_functions {
            for function in &self.functions {
                let generated = function.generate(
                    cfg,
                    &mut scoped_function_names,
                    &local_types,
                    state.diagnostics,
                    import_mode,
                )?;
                let FunctionImplementation::Function(generated) = generated else {
                    unreachable!("Methods in modules are not possible")
                };
                if !generated.is_empty() {
                    counts.functions += 1;
                    module_content.extend(generated);
                }
            }
        }
        // Properties
        if cfg.generate_properties {
            for property in &self.properties {
                let generated = property.generate(
                    cfg,
                    &mut scoped_function_names,
                    &local_types,
                    import_mode,
                )?;
                let FunctionImplementation::Function(generated) = generated else {
                    unreachable!("Methods in modules are not possible")
                };
                if !generated.is_empty() {
                    counts.properties += 1;
                    module_content.extend(generated);
                }
            }
        }
        scoped_function_names.validate_resolutions()?;
        // Prelude. Generated after functions/properties so aliases allocated by the
        // naming plan are re-exported instead of their original colliding names.
        if cfg.generate_preludes {
            module_content.extend(self.generate_prelude(cfg, &scoped_function_names)?);
        }
        // Submodules
        if cfg.traverse_submodules {
            for module in &self.submodules {
                let generated = module.generate(
                    cfg,
                    top_level_modules,
                    all_types,
                    enum_types,
                    import_mode,
                    state,
                )?;
                if !generated.is_empty() {
                    counts.submodules += 1;
                    module_content.extend(generated);
                }
            }
        }

        // Embed the source code if the module was parsed directly from source code
        let embed_source_code_fn = if let Some(source_code) = &self.source_code {
            let module_name = self.name.to_py();
            let file_name = format!("{module_name}/__init__.py");
            quote::quote! {
                /// Embed the Python source code of the module into the Python interpreter
                /// in order to enable the use of the generated Rust bindings.
                pub fn pyo3_embed_python_source_code<'py>(py: ::pyo3::marker::Python<'py>) -> ::pyo3::PyResult<()> {
                    pyo3::types::PyAnyMethods::set_item(
                        &pyo3::types::PyAnyMethods::getattr(
                            py.import(pyo3::intern!(py, "sys"))?.as_any(),
                            pyo3::intern!(py, "modules"),
                        )?,
                        #module_name,
                        pyo3::types::PyModule::from_code(
                            py,
                            ::pyo3::ffi::c_str!(#source_code),
                            ::pyo3::ffi::c_str!(#file_name),
                            ::pyo3::ffi::c_str!(#module_name),
                        )?,
                    )
                }
            }
        } else {
            proc_macro2::TokenStream::new()
        };
        let provenance = if cfg.generate_provenance {
            let generator_version = env!("CARGO_PKG_VERSION");
            let module_name = self.name.to_py();
            let input_hash = self.input_hash()?;
            quote::quote! {
                #[doc(hidden)]
                pub const PYO3_BINDGEN_GENERATOR_VERSION: &str = #generator_version;
                #[doc(hidden)]
                pub const PYO3_BINDGEN_MODULE_NAME: &str = #module_name;
                #[doc(hidden)]
                pub const PYO3_BINDGEN_INPUT_HASH: &str = #input_hash;
            }
        } else {
            proc_macro2::TokenStream::new()
        };

        // Finalize the module with its content
        let name = self.name.name();
        let module_ident: syn::Ident = match rust_ident(name, SymbolKind::Module) {
            Some(ident) => {
                if TryInto::<syn::Ident>::try_into(name).is_err() {
                    crate::report::warn(
                        state.diagnostics,
                        "module_invalid_ident_renamed",
                        self.name.to_py(),
                        format!(
                            "Module '{}' is an invalid Rust ident for a module name. Renamed to '{ident}'.",
                            self.name,
                        ),
                    );
                }
                ident
            }
            None => {
                crate::report::warn(
                    state.diagnostics,
                    "module_invalid_ident_skipped",
                    self.name.to_py(),
                    format!(
                        "Module '{}' is an invalid Rust ident for a module name. Renaming failed. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(proc_macro2::TokenStream::new());
            }
        };
        output.extend(quote::quote! {
            pub mod #module_ident {
                #provenance
                #embed_source_code_fn
                #module_content
            }
        });

        state.stats.emitted_modules.insert(self.name.clone());
        state.stats.counts.insert(self.name.clone(), counts);

        Ok(output)
    }

    fn validate_type_namespace(&self, cfg: &Config, top_level_modules: &[Self]) -> Result<()> {
        let mut symbols = SymbolTable::new("type");

        if cfg.generate_classes {
            for class in &self.classes {
                if let Some(ident) = class_rust_ident(class) {
                    symbols.register(&ident.to_string(), class.name.to_py())?;
                    symbols.register(
                        &format!("{ident}Methods"),
                        format!("{} methods trait", class.name.to_py()),
                    )?;
                }
            }
        }
        if cfg.generate_enums {
            for py_enum in &self.enums {
                if let Some(ident) = enum_rust_ident(py_enum) {
                    symbols.register(&ident.to_string(), py_enum.name.to_py())?;
                }
            }
        }
        if cfg.generate_type_vars {
            for type_var in &self.type_vars {
                if let Some(ident) = rust_ident(type_var.name.name(), SymbolKind::TypeVar) {
                    symbols.register(&ident.to_string(), type_var.name.to_py())?;
                }
            }
        }
        if cfg.generate_imports {
            for import in self.imports.iter().filter(|import| {
                top_level_modules
                    .iter()
                    .any(|module| module.check_path_exists_recursive(&import.origin, false))
            }) {
                if !import.generate(cfg)?.is_empty() {
                    let alias: syn::Ident = import.target.name().try_into()?;
                    symbols.register(
                        &alias.to_string(),
                        format!("import {} as {}", import.origin, import.target),
                    )?;
                }
            }
        }
        if cfg.traverse_submodules {
            for submodule in &self.submodules {
                if let Some(ident) = rust_ident(submodule.name.name(), SymbolKind::Module) {
                    symbols.register(&ident.to_string(), submodule.name.to_py())?;
                }
            }
        }

        Ok(())
    }

    pub(crate) fn collect_report_entries(
        &self,
        cfg: &Config,
        stats: &GenerationStats,
        parent_emitted: bool,
        modules: &mut Vec<ModuleReport>,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<()> {
        let emitted = parent_emitted && stats.emitted_modules.contains(&self.name);
        modules.push(ModuleReport {
            name: self.name.to_py(),
            input_kind: if self.ir_input_hash.is_some() {
                "external_ir".to_owned()
            } else if self.source_code.is_some() {
                "embedded_source".to_owned()
            } else {
                "imported_module".to_owned()
            },
            input_hash: self.input_hash()?,
            source_hash: self
                .source_code
                .as_ref()
                .map(|source_code| crate::report::stable_hash(source_code.as_bytes())),
            enums: if emitted {
                self.enums
                    .iter()
                    .filter(|py_enum| stats.emitted_enums.contains(&py_enum.name))
                    .map(PyEnum::report)
                    .collect()
            } else {
                Vec::new()
            },
            counts: if emitted {
                stats.counts.get(&self.name).cloned().unwrap_or_default()
            } else {
                GeneratedCounts::default()
            },
        });
        diagnostics.extend(self.diagnostics.iter().cloned());
        if cfg.traverse_submodules {
            for submodule in &self.submodules {
                submodule.collect_report_entries(cfg, stats, emitted, modules, diagnostics)?;
            }
        }
        Ok(())
    }

    fn input_hash(&self) -> Result<String> {
        if let Some(ir_input_hash) = &self.ir_input_hash {
            Ok(ir_input_hash.clone())
        } else if let Some(source_code) = &self.source_code {
            Ok(crate::report::stable_hash(source_code.as_bytes()))
        } else {
            self.imported_module_fingerprint()
        }
    }

    fn imported_module_fingerprint(&self) -> Result<String> {
        let fingerprint = ImportedModuleFingerprint {
            kind: IMPORTED_MODULE_FINGERPRINT_KIND,
            module: self,
        };
        let bytes = serde_json::to_vec(&fingerprint).map_err(|error| {
            crate::PyBindgenError::CodegenError(format!(
                "failed to serialize imported-module fingerprint for '{}': {error}",
                self.name
            ))
        })?;
        Ok(crate::report::stable_hash(bytes))
    }

    fn extract_submodules(
        cfg: &Config,
        module: &pyo3::Bound<pyo3::types::PyModule>,
        module_name: &Path,
    ) -> Result<HashSet<Ident>> {
        let py = module.py();
        let pkgutil = py.import(pyo3::intern!(py, "pkgutil"))?;

        // Extract the paths of the module
        let module_paths = module
            .getattr(pyo3::intern!(py, "__path__"))?
            .try_iter()?
            .map(|x| Ok(x?.to_string()))
            .collect::<Result<Vec<_>>>()?;

        // Extract the names of all submodules via `pkgutil.iter_modules`
        pkgutil
            .call_method1(pyo3::intern!(py, "iter_modules"), (module_paths,))?
            .try_iter()?
            .map(|submodule| {
                let submodule_name = submodule?.getattr(pyo3::intern!(py, "name"))?.to_string();
                Ident::try_from_py(&submodule_name, || {
                    format!("pkgutil returned an empty submodule name for module '{module_name}'")
                })
            })
            // Filter based on various configurable conditions
            .filter_map(|submodule_name| match submodule_name {
                Ok(submodule_name)
                    if cfg.is_attr_allowed(
                        &submodule_name,
                        module_name,
                        &py.get_type::<pyo3::types::PyModule>(),
                    ) =>
                {
                    Some(Ok(submodule_name))
                }
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    fn extract_prelude(
        cfg: &Config,
        module: &pyo3::Bound<pyo3::types::PyModule>,
        module_name: &Path,
        attr_names: &[Ident],
    ) -> Result<Vec<Ident>> {
        // Extract the index (__all__) of the module if it exists
        let mut index_attr_names = if let Ok(index) = module.index() {
            index
                .iter()
                .map(|x| {
                    let attr_name = x.to_string();
                    Ident::try_from_py(&attr_name, || {
                        format!("module '{module_name}' __all__ contains an empty attribute name")
                    })
                })
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .unique()
                .collect()
        } else {
            Vec::default()
        };

        // Compare the index with public attrs of the module
        // Return an empty vector if they are identical (no need to generate a prelude)
        {
            let public_attr_names_set: HashSet<_> = attr_names
                .iter()
                .filter(|attr_name| !attr_name.as_py().starts_with('_'))
                .cloned()
                .collect();
            let index_attr_names_set: HashSet<_> = index_attr_names.iter().cloned().collect();

            if index_attr_names_set == public_attr_names_set {
                return Ok(Vec::new());
            }
        }

        // If the generation of dependencies is disabled, retain only reexports
        if !cfg.generate_dependencies {
            index_attr_names.retain(|attr_name| {
                if let Ok(attr) = module.getattr(attr_name.as_py()) {
                    let is_reexport = module_name.root().is_some_and(|root_module| {
                        let attr_module = Path::from_py(
                            &attr
                                .getattr(pyo3::intern!(module.py(), "__module__"))
                                .map(|a| a.to_string())
                                .unwrap_or_default(),
                        );
                        attr_module.starts_with(&root_module)
                    });
                    is_reexport
                } else {
                    false
                }
            });
        }

        // Retain only allowed attributes
        index_attr_names.retain(|attr_name| {
            if let Ok(attr) = module.getattr(attr_name.as_py()) {
                let attr_type = attr.get_type();
                cfg.is_attr_allowed(attr_name, module_name, &attr_type)
            } else {
                false
            }
        });

        Ok(index_attr_names)
    }

    fn generate_prelude(
        &self,
        cfg: &Config,
        name_plan: &NameAllocator,
    ) -> Result<proc_macro2::TokenStream> {
        // Skip if the prelude is empty
        if self.prelude.is_empty() {
            return Ok(proc_macro2::TokenStream::new());
        }

        // Generate the prelude content (re-export all prelude items)
        let exports = self
            .prelude
            .iter()
            .filter_map(|ident| self.prelude_rust_ident(ident, cfg, name_plan))
            .map(|ident| {
                quote::quote! {
                    #ident,
                }
            })
            .collect::<proc_macro2::TokenStream>();

        // Return empty prelude if there are no exports
        if exports.is_empty() {
            return Ok(proc_macro2::TokenStream::new());
        }

        // Finalize the prelude with its content
        let mut names = super::naming::NameAllocator::default();
        for (name, kind) in self
            .submodules
            .iter()
            .map(|item| (item.name.name(), SymbolKind::Module))
            .chain(
                self.classes
                    .iter()
                    .map(|item| (item.name.name(), SymbolKind::Class)),
            )
            .chain(
                self.enums
                    .iter()
                    .map(|item| (item.name.name(), SymbolKind::Enum)),
            )
            .chain(
                self.functions
                    .iter()
                    .map(|item| (item.name.name(), SymbolKind::Function)),
            )
            .chain(
                self.properties
                    .iter()
                    .map(|item| (item.name.name(), SymbolKind::Function)),
            )
            .chain(
                self.type_vars
                    .iter()
                    .map(|item| (item.name.name(), SymbolKind::TypeVar)),
            )
            .chain(
                self.imports
                    .iter()
                    .map(|item| (item.target.name(), SymbolKind::Function)),
            )
        {
            if let Some(ident) = rust_ident(name, kind) {
                names.reserve_ident(&ident);
            }
        }
        let prelude_ident = names.allocate("prelude");
        Ok(quote::quote! {
            pub mod #prelude_ident {
                pub use super::{#exports};
            }
        })
    }

    fn prelude_rust_ident(
        &self,
        name: &Ident,
        cfg: &Config,
        name_plan: &NameAllocator,
    ) -> Option<syn::Ident> {
        if cfg.traverse_submodules
            && self
                .submodules
                .iter()
                .any(|module| module.name.name() == name)
        {
            return rust_ident(name, SymbolKind::Module);
        }
        if cfg.generate_enums && self.enums.iter().any(|py_enum| py_enum.name.name() == name) {
            return rust_ident(name, SymbolKind::Enum);
        }
        if cfg.generate_classes && self.classes.iter().any(|class| class.name.name() == name) {
            return rust_ident(name, SymbolKind::Class);
        }
        if cfg.generate_functions
            && self
                .functions
                .iter()
                .any(|function| function.name.name() == name)
        {
            return name_plan
                .resolved(name)
                .or_else(|| rust_ident(name, SymbolKind::Function));
        }
        if cfg.generate_type_vars
            && self
                .type_vars
                .iter()
                .any(|type_var| type_var.name.name() == name)
        {
            return rust_ident(name, SymbolKind::TypeVar);
        }
        if cfg.generate_properties
            && self
                .properties
                .iter()
                .any(|property| property.name.name() == name)
        {
            return name_plan
                .resolved(name)
                .or_else(|| rust_ident(name, SymbolKind::Function));
        }
        None
    }

    fn check_path_exists_recursive(&self, path: &Path, consider_imports: bool) -> bool {
        (consider_imports && self.imports.iter().any(|import| import.target == *path))
            || self.submodules.iter().any(|module| module.name == *path)
            || self.enums.iter().any(|py_enum| py_enum.name == *path)
            || self.classes.iter().any(|class| class.name == *path)
            || self.functions.iter().any(|function| function.name == *path)
            || self.type_vars.iter().any(|type_var| type_var.name == *path)
            || self
                .properties
                .iter()
                .any(|property| property.name == *path)
            || self
                .submodules
                .iter()
                .any(|module| module.check_path_exists_recursive(path, consider_imports))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn imported_fingerprint_fixture() -> Module {
        let ir = serde_json::from_value(serde_json::json!({
            "name": "fingerprint_fixture",
            "docstring": "fixed fixture",
            "is_package": true,
            "prelude": ["Widget", "Mode"],
            "imports": [{
                "origin": "fingerprint_fixture.child.Item",
                "target": "fingerprint_fixture.Item"
            }],
            "type_vars": ["fingerprint_fixture.T"],
            "enums": [{
                "name": "fingerprint_fixture.Mode",
                "kind": "StrEnum",
                "variants": [{"py_name": "FAST", "value_repr": "'fast'"}],
                "aliases": [{
                    "py_name": "QUICK",
                    "target_py_name": "FAST",
                    "value_repr": "'fast'"
                }]
            }],
            "classes": [{
                "name": "fingerprint_fixture.Widget",
                "docstring": "fixture class",
                "methods": [{
                    "name": "fingerprint_fixture.Widget.render",
                    "kind": {"Method": {"method_type": "Instance"}},
                    "params": [
                        {
                            "name": "self",
                            "kind": "PositionalOrKeyword",
                            "annotation": "fingerprint_fixture.Widget"
                        },
                        {
                            "name": "values",
                            "kind": "PositionalOrKeyword",
                            "annotation": "list[int]",
                            "has_default": true
                        }
                    ],
                    "return_type": "str",
                    "docstring": "render values"
                }],
                "properties": [{
                    "name": "fingerprint_fixture.Widget.enabled",
                    "py_type": "bool",
                    "setter_type": "bool",
                    "readonly": false,
                    "docstring": "enabled state",
                    "setter_docstring": "set enabled state"
                }]
            }],
            "functions": [{
                "name": "fingerprint_fixture.make_widget",
                "kind": "Function",
                "params": [{
                    "name": "name",
                    "kind": "KeywordOnly",
                    "annotation": "str"
                }],
                "return_type": "fingerprint_fixture.Widget"
            }],
            "properties": [{
                "name": "fingerprint_fixture.version",
                "py_type": "int",
                "readonly": true
            }],
            "submodules": [{
                "name": "fingerprint_fixture.child",
                "is_package": false,
                "type_vars": ["fingerprint_fixture.child.Item"]
            }]
        }))
        .unwrap();
        let mut module = Module::from_ir(&Config::default(), &ir).unwrap();

        fn mark_imported(module: &mut Module) {
            module.ir_input_hash = None;
            module.submodules.iter_mut().for_each(mark_imported);
        }
        mark_imported(&mut module);
        module
    }

    #[test]
    fn imported_module_fingerprint_has_golden_value() {
        let module = imported_fingerprint_fixture();

        assert_eq!(
            module.input_hash().unwrap(),
            "fnv1a64:a57225823a4fa0e7",
            "changing the imported-module fingerprint alters input hashes",
        );
    }

    #[test]
    fn imported_module_fingerprint_ignores_non_shape_fields() {
        let module = imported_fingerprint_fixture();
        let expected = module.imported_module_fingerprint().unwrap();

        let mut changed = module.clone();
        changed.source_code = Some("print('not part of imported shape')".to_owned());
        changed.ir_input_hash = Some("fnv1a64:ffffffffffffffff".to_owned());
        changed.diagnostics.push(GenerationDiagnostic {
            severity: crate::DiagnosticSeverity::Warning,
            code: "fixture_warning".to_owned(),
            path: Some("fingerprint_fixture".to_owned()),
            message: "not part of imported shape".to_owned(),
        });

        assert_eq!(changed.imported_module_fingerprint().unwrap(), expected);
    }

    #[test]
    fn imported_module_fingerprint_tracks_shape_fields() {
        let module = imported_fingerprint_fixture();
        let expected = module.imported_module_fingerprint().unwrap();

        let mut changed = module.clone();
        changed.docstring = Some("changed fixture".to_owned());
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut changed = module.clone();
        let mut import = changed.imports[0].clone();
        import.target = Path::from_py("fingerprint_fixture.OtherItem");
        changed.imports.push(import);
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut changed = module.clone();
        let mut submodule = changed.submodules[0].clone();
        submodule.name = Path::from_py("fingerprint_fixture.other_child");
        changed.submodules.push(submodule);
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut changed = module.clone();
        let mut py_enum = changed.enums[0].clone();
        py_enum.name = Path::from_py("fingerprint_fixture.OtherMode");
        changed.enums.push(py_enum);
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut changed = module.clone();
        let mut class = changed.classes[0].clone();
        class.name = Path::from_py("fingerprint_fixture.OtherWidget");
        changed.classes.push(class);
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut changed = module.clone();
        let mut function = changed.functions[0].clone();
        function.name = Path::from_py("fingerprint_fixture.other_widget");
        changed.functions.push(function);
        assert_ne!(changed.imported_module_fingerprint().unwrap(), expected);

        let mut reordered = module.clone();
        let mut function = reordered.functions[0].clone();
        function.name = Path::from_py("fingerprint_fixture.other_widget");
        reordered.functions.push(function);
        let ordered_hash = reordered.imported_module_fingerprint().unwrap();
        reordered.functions.swap(0, 1);
        assert_ne!(
            reordered.imported_module_fingerprint().unwrap(),
            ordered_hash,
            "fingerprints must preserve generation-relevant vector order",
        );
    }
}
