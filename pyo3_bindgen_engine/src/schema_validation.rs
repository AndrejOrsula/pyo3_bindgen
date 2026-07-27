use crate::{schema::SchemaIr, PyBindgenError, Result};

#[derive(Clone, Copy)]
enum DefinitionKind {
    Module,
    Class,
    Enum,
    Function,
    Property,
    TypeVar,
}

impl DefinitionKind {
    const fn symbol_kind(self) -> crate::syntax::naming::SymbolKind {
        match self {
            Self::Module => crate::syntax::naming::SymbolKind::Module,
            Self::Class => crate::syntax::naming::SymbolKind::Class,
            Self::Enum => crate::syntax::naming::SymbolKind::Enum,
            Self::Function | Self::Property => crate::syntax::naming::SymbolKind::Function,
            Self::TypeVar => crate::syntax::naming::SymbolKind::TypeVar,
        }
    }

    const fn is_value(self) -> bool {
        matches!(self, Self::Function | Self::Property)
    }
}

fn emitted_definition_kind(
    module: &crate::schema::ModuleIr,
    path: &str,
    cfg: &crate::Config,
) -> Option<DefinitionKind> {
    if module.name == path {
        return Some(DefinitionKind::Module);
    }
    if cfg.generate_classes && module.classes.iter().any(|item| item.name == path) {
        return Some(DefinitionKind::Class);
    }
    if cfg.generate_enums && module.enums.iter().any(|item| item.name == path) {
        return Some(DefinitionKind::Enum);
    }
    if cfg.generate_functions && module.functions.iter().any(|item| item.name == path) {
        return Some(DefinitionKind::Function);
    }
    if cfg.generate_properties && module.properties.iter().any(|item| item.name == path) {
        return Some(DefinitionKind::Property);
    }
    if cfg.generate_type_vars && module.type_vars.iter().any(|item| item == path) {
        return Some(DefinitionKind::TypeVar);
    }
    cfg.traverse_submodules.then(|| {
        module
            .submodules
            .iter()
            .find_map(|submodule| emitted_definition_kind(submodule, path, cfg))
    })?
}

/// External schema proven safe to lower into syntax modules.
///
/// Validation is centralized here so every IR entry point observes the same
/// invariants before `Path::from_py` can normalize malformed input.
pub(crate) struct ValidatedSchema(SchemaIr);

impl ValidatedSchema {
    pub(crate) fn into_schema(self) -> SchemaIr {
        self.0
    }
}

pub(crate) fn validate_schema(schema: SchemaIr, cfg: &crate::Config) -> Result<ValidatedSchema> {
    let mut module_paths = rustc_hash::FxHashSet::default();
    let mut definition_paths = rustc_hash::FxHashMap::default();
    let mut class_paths = rustc_hash::FxHashSet::default();
    validate_modules(
        &schema.modules,
        None,
        cfg,
        true,
        &mut module_paths,
        &mut definition_paths,
        &mut class_paths,
        0,
    )?;
    if cfg.generate_preludes {
        let canonical_module_paths = module_paths
            .iter()
            .flat_map(|path| {
                let segments = path.split('.').collect::<Vec<_>>();
                (1..=segments.len()).map(move |length| segments[..length].join("."))
            })
            .collect::<rustc_hash::FxHashSet<_>>();
        validate_prelude_targets(&schema.modules, cfg, &canonical_module_paths, true, true)?;
    }

    let mut root_type_symbols = crate::syntax::naming::SymbolTable::new("type");
    if schema_requires_root_support(&schema.modules, cfg) {
        for generated_name in [
            crate::syntax::class::ROOT_TRAIT_NAME,
            crate::syntax::class::PY_TYPE_MARKER_NAME,
        ] {
            register_rust_type_symbol(
                &mut root_type_symbols,
                generated_name,
                "<generated root support>",
            )?;
        }
        // The `PyCollection` wrapper is emitted (and thus reserved) ONLY when a
        // collection type is actually used -- mirroring `Codegen::has_any_collection`
        // and the conditional `generate_collection_wrapper` emission. Reserving it for
        // every class-bearing schema would falsely reject a class-only IR that defines a
        // user type literally named `PyCollection`.
        if schema_mentions_collection(&schema.modules, cfg) {
            register_rust_type_symbol(
                &mut root_type_symbols,
                crate::syntax::class::COLLECTION_WRAPPER_NAME,
                "<generated root support>",
            )?;
        }
    }
    let mut root_modules = rustc_hash::FxHashSet::default();
    for module in &schema.modules {
        let root = module
            .name
            .split_once('.')
            .map_or(module.name.as_str(), |(root, _)| root);
        if !root_modules.insert(root) {
            continue;
        }
        let python_ident = crate::syntax::Ident::from_py(root);
        let rust_ident = crate::syntax::naming::rust_ident(
            &python_ident,
            crate::syntax::naming::SymbolKind::Module,
        )
        .ok_or_else(|| {
            PyBindgenError::CodegenError(format!(
                "external IR module '{}' cannot be represented as a Rust type symbol",
                root
            ))
        })?;
        register_rust_type_symbol(&mut root_type_symbols, &rust_ident.to_string(), root)?;
    }
    validate_class_bases(&schema.modules, &class_paths)?;
    validate_acyclic_inheritance(&schema.modules)?;
    Ok(ValidatedSchema(schema))
}

fn function_mentions_collection(function: &crate::schema::FunctionIr) -> bool {
    function.return_type.contains("Collection[")
        || function
            .params
            .iter()
            .any(|parameter| parameter.annotation.contains("Collection["))
}

fn property_mentions_collection(property: &crate::schema::PropertyIr) -> bool {
    property.py_type.contains("Collection[")
        || property
            .setter_type
            .as_deref()
            .is_some_and(|annotation| annotation.contains("Collection["))
}

/// Walk the emitted module tree looking for what needs generated root-type support.
/// `count_classes` selects the reservation scope: with it set, the mere presence of an
/// emitted class counts (the root trait + type marker back every class); with it clear,
/// only an actually-used collection counts (the `PyCollection` wrapper). Collection use
/// inside a class's own methods/properties always counts regardless.
fn scan_root_support(
    modules: &[crate::schema::ModuleIr],
    cfg: &crate::Config,
    parent_emitted: bool,
    top_level: bool,
    count_classes: bool,
) -> bool {
    modules.iter().any(|module| {
        let emits_namespace = !top_level || !module.name.contains('.') || cfg.traverse_submodules;
        let emitted = parent_emitted && emits_namespace;
        (emitted
            && ((count_classes && cfg.generate_classes && !module.classes.is_empty())
                || (cfg.generate_functions
                    && module.functions.iter().any(function_mentions_collection))
                || (cfg.generate_properties
                    && module.properties.iter().any(property_mentions_collection))
                || (cfg.generate_classes
                    && module.classes.iter().any(|class| {
                        (cfg.generate_functions
                            && class.methods.iter().any(function_mentions_collection))
                            || (cfg.generate_properties
                                && class.properties.iter().any(property_mentions_collection))
                    }))))
            || scan_root_support(
                &module.submodules,
                cfg,
                emitted && cfg.traverse_submodules,
                false,
                count_classes,
            )
    })
}

/// Whether the crate needs the root trait + type marker: any emitted class or any used
/// collection. Matches `Codegen`'s `has_any_class() || has_any_collection()` gate.
fn schema_requires_root_support(modules: &[crate::schema::ModuleIr], cfg: &crate::Config) -> bool {
    scan_root_support(modules, cfg, true, true, true)
}

/// Whether the crate actually uses a collection type (so the `PyCollection` wrapper is
/// emitted). Matches `Codegen::has_any_collection`.
fn schema_mentions_collection(modules: &[crate::schema::ModuleIr], cfg: &crate::Config) -> bool {
    scan_root_support(modules, cfg, true, true, false)
}

#[allow(clippy::too_many_arguments)]
fn validate_modules(
    modules: &[crate::schema::ModuleIr],
    parent_module: Option<&str>,
    cfg: &crate::Config,
    namespace_emitted: bool,
    module_paths: &mut rustc_hash::FxHashSet<String>,
    definition_paths: &mut rustc_hash::FxHashMap<String, &'static str>,
    class_paths: &mut rustc_hash::FxHashSet<String>,
    depth: usize,
) -> Result<()> {
    // Bound submodule-nesting recursion so a pathologically deep in-memory `SchemaIr` (the
    // JSON path is already capped by serde's recursion limit) fails with a clear error
    // instead of overflowing the stack.
    const MAX_SUBMODULE_DEPTH: usize = 256;
    if depth > MAX_SUBMODULE_DEPTH {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR submodule nesting exceeds the supported depth ({MAX_SUBMODULE_DEPTH})"
        )));
    }
    for module in modules {
        // Flat dotted top-level IR is canonicalized under a synthetic root before
        // generation. With traversal disabled, that authored child is structural
        // input only and contributes no Rust namespace.
        let namespace_emitted = namespace_emitted
            && (parent_module.is_some() || !module.name.contains('.') || cfg.traverse_submodules);
        let mut rust_type_symbols = crate::syntax::naming::SymbolTable::new("type");
        let mut rust_value_symbols = crate::syntax::naming::SymbolTable::new("value");
        validate_dotted_path("module", &module.name)?;
        validate_prelude(&module.name, &module.prelude)?;
        if let Some(parent_module) = parent_module {
            validate_owner("module", &module.name, "module", parent_module)?;
        }
        if !module_paths.insert(module.name.clone()) {
            return Err(PyBindgenError::CodegenError(format!(
                "duplicate module path '{}' in external IR",
                module.name
            )));
        }
        register_definition(definition_paths, &module.name, "module")?;
        for class in &module.classes {
            let mut rust_value_symbols = crate::syntax::naming::SymbolTable::new("value");
            validate_dotted_path("class", &class.name)?;
            validate_owner("class", &class.name, "module", &module.name)?;
            register_definition(definition_paths, &class.name, "class")?;
            class_paths.insert(class.name.clone());
            if namespace_emitted && cfg.generate_classes {
                let python_ident = crate::syntax::Ident::from_py(
                    class
                        .name
                        .rsplit_once('.')
                        .map_or(&class.name, |(_, name)| name),
                );
                let rust_ident = crate::syntax::naming::rust_ident(
                    &python_ident,
                    crate::syntax::naming::SymbolKind::Class,
                )
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external IR class '{}' cannot be represented as a Rust type symbol",
                        class.name
                    ))
                })?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &rust_ident.to_string(),
                    &class.name,
                )?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &format!("{rust_ident}Methods"),
                    &class.name,
                )?;
            }
            for method in &class.methods {
                let method_path = owned_member_path("method", &method.name, &class.name)?;
                validate_function_parameters(
                    &method_path,
                    &method.params,
                    cfg.lenient_external_ir,
                )?;
                register_definition(definition_paths, &method_path, "method")?;
                let method_name = method_path
                    .rsplit_once('.')
                    .map_or(method_path.as_str(), |(_, name)| name);
                if namespace_emitted
                    && cfg.generate_classes
                    && cfg.generate_functions
                    && !matches!(
                        method.kind,
                        crate::schema::FunctionKindIr::Method {
                            method_type: crate::schema::MethodKindIr::Constructor
                                | crate::schema::MethodKindIr::Callable
                        }
                    )
                {
                    let python_ident = crate::syntax::Ident::from_py(method_name);
                    let rust_ident = crate::syntax::naming::rust_ident(
                        &python_ident,
                        crate::syntax::naming::SymbolKind::Function,
                    )
                    .ok_or_else(|| {
                        PyBindgenError::CodegenError(format!(
                            "external IR method '{method_path}' cannot be represented as a Rust value symbol"
                        ))
                    })?;
                    register_rust_value_symbol(
                        &mut rust_value_symbols,
                        &rust_ident.to_string(),
                        &method_path,
                    )?;
                }
            }
            for property in &class.properties {
                let property_path = owned_member_path("property", &property.name, &class.name)?;
                register_definition(definition_paths, &property_path, "property")?;
                if namespace_emitted && cfg.generate_classes && cfg.generate_properties {
                    let property_name = property_path
                        .rsplit_once('.')
                        .map_or(property_path.as_str(), |(_, name)| name);
                    register_rust_value_symbol(
                        &mut rust_value_symbols,
                        property_name,
                        &property_path,
                    )?;
                    if !property.readonly {
                        register_rust_value_symbol(
                            &mut rust_value_symbols,
                            &format!("set_{property_name}"),
                            &property_path,
                        )?;
                    }
                }
            }
        }
        for py_enum in &module.enums {
            validate_dotted_path("enum", &py_enum.name)?;
            validate_owner("enum", &py_enum.name, "module", &module.name)?;
            if !cfg.lenient_external_ir && (py_enum.is_flag || py_enum.is_open) {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR enum '{}' requests unsupported enum semantics (is_flag={}, is_open={}); use a raw class wrapper until these semantics are implemented, or enable lenient external IR to emit a plain mirror enum with the flag/open semantics dropped",
                    py_enum.name, py_enum.is_flag, py_enum.is_open
                )));
            }
            register_definition(definition_paths, &py_enum.name, "enum")?;
            if namespace_emitted && cfg.generate_enums {
                let python_ident = crate::syntax::Ident::from_py(
                    py_enum
                        .name
                        .rsplit_once('.')
                        .map_or(&py_enum.name, |(_, name)| name),
                );
                let rust_ident = crate::syntax::naming::rust_ident(
                    &python_ident,
                    crate::syntax::naming::SymbolKind::Enum,
                )
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external IR enum '{}' cannot be represented as a Rust type symbol",
                        py_enum.name
                    ))
                })?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &rust_ident.to_string(),
                    &py_enum.name,
                )?;
            }
        }
        for function in &module.functions {
            validate_dotted_path("function", &function.name)?;
            validate_owner("function", &function.name, "module", &module.name)?;
            validate_function_parameters(
                &function.name,
                &function.params,
                cfg.lenient_external_ir,
            )?;
            register_definition(definition_paths, &function.name, "function")?;
            if namespace_emitted && cfg.generate_functions {
                let python_ident = crate::syntax::Ident::from_py(
                    function
                        .name
                        .rsplit_once('.')
                        .map_or(&function.name, |(_, name)| name),
                );
                let rust_ident = crate::syntax::naming::rust_ident(
                    &python_ident,
                    crate::syntax::naming::SymbolKind::Function,
                )
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external IR function '{}' cannot be represented as a Rust value symbol",
                        function.name
                    ))
                })?;
                register_rust_value_symbol(
                    &mut rust_value_symbols,
                    &rust_ident.to_string(),
                    &function.name,
                )?;
            }
        }
        for property in &module.properties {
            validate_dotted_path("property", &property.name)?;
            validate_owner("property", &property.name, "module", &module.name)?;
            register_definition(definition_paths, &property.name, "property")?;
            if namespace_emitted && cfg.generate_properties {
                let property_name = property
                    .name
                    .rsplit_once('.')
                    .map_or(property.name.as_str(), |(_, name)| name);
                register_rust_value_symbol(&mut rust_value_symbols, property_name, &property.name)?;
                if !property.readonly {
                    register_rust_value_symbol(
                        &mut rust_value_symbols,
                        &format!("set_{property_name}"),
                        &property.name,
                    )?;
                }
            }
        }
        for type_var in &module.type_vars {
            validate_dotted_path("type variable", type_var)?;
            validate_owner("type variable", type_var, "module", &module.name)?;
            register_definition(definition_paths, type_var, "type variable")?;
            if namespace_emitted && cfg.generate_type_vars {
                let python_ident = crate::syntax::Ident::from_py(
                    type_var
                        .rsplit_once('.')
                        .map_or(type_var.as_str(), |(_, name)| name),
                );
                let rust_ident = crate::syntax::naming::rust_ident(
                    &python_ident,
                    crate::syntax::naming::SymbolKind::TypeVar,
                )
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external IR type variable '{type_var}' cannot be represented as a Rust type symbol"
                    ))
                })?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &rust_ident.to_string(),
                    type_var,
                )?;
            }
        }
        for import in &module.imports {
            validate_dotted_path("import origin", &import.origin)?;
            validate_dotted_path("import target", &import.target)?;
            validate_owner("import target", &import.target, "module", &module.name)?;
            let parsed = crate::syntax::Import::new(
                crate::syntax::Path::from_py(&import.origin),
                crate::syntax::Path::from_py(&import.target),
            );
            if namespace_emitted
                && cfg.generate_imports
                && parsed.import_type == crate::syntax::import::ImportType::SubmoduleReexport
                && parsed.origin != parsed.target
            {
                if let Some(kind) = emitted_definition_kind(module, &import.origin, cfg) {
                    let alias =
                        crate::syntax::naming::rust_ident(parsed.target.name(), kind.symbol_kind())
                            .ok_or_else(|| {
                                PyBindgenError::CodegenError(format!(
                            "external IR import target '{}' cannot be represented as a Rust symbol",
                            import.target
                        ))
                            })?;
                    let origin = format!("import '{}' as '{}'", import.origin, import.target);
                    if kind.is_value() {
                        register_rust_value_symbol(
                            &mut rust_value_symbols,
                            &alias.to_string(),
                            &origin,
                        )?;
                    } else {
                        register_rust_type_symbol(
                            &mut rust_type_symbols,
                            &alias.to_string(),
                            &origin,
                        )?;
                    }
                }
            }
        }
        if namespace_emitted && cfg.traverse_submodules {
            for submodule in &module.submodules {
                // Validate the raw submodule name before lowering it to an `Ident`,
                // exactly as every sibling item kind above does. The recursive
                // `validate_modules` call below re-checks it, but only after this loop
                // has already constructed an `Ident` from it -- and `Ident::from_py`
                // asserts non-emptiness, so an empty submodule name would abort here
                // instead of returning this clean error.
                validate_dotted_path("module", &submodule.name)?;
                let python_ident = crate::syntax::Ident::from_py(
                    submodule
                        .name
                        .rsplit_once('.')
                        .map_or(&submodule.name, |(_, name)| name),
                );
                let rust_ident = crate::syntax::naming::rust_ident(
                    &python_ident,
                    crate::syntax::naming::SymbolKind::Module,
                )
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "external IR module '{}' cannot be represented as a Rust type symbol",
                        submodule.name
                    ))
                })?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &rust_ident.to_string(),
                    &submodule.name,
                )?;
            }
        }
        validate_modules(
            &module.submodules,
            Some(&module.name),
            cfg,
            namespace_emitted && cfg.traverse_submodules,
            module_paths,
            definition_paths,
            class_paths,
            depth + 1,
        )?;
    }
    Ok(())
}

fn validate_prelude(module: &str, prelude: &[String]) -> Result<()> {
    let mut names = rustc_hash::FxHashSet::default();
    for name in prelude {
        if name.is_empty() || name.contains('.') {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR prelude name '{name}' in module '{module}' must be a non-empty identifier, not a dotted path"
            )));
        }
        if !names.insert(name) {
            return Err(PyBindgenError::CodegenError(format!(
                "duplicate external IR prelude name '{name}' in module '{module}'"
            )));
        }
    }
    Ok(())
}

fn validate_prelude_targets(
    modules: &[crate::schema::ModuleIr],
    cfg: &crate::Config,
    canonical_module_paths: &rustc_hash::FxHashSet<String>,
    parent_emitted: bool,
    top_level: bool,
) -> Result<()> {
    use crate::schema::FunctionKindIr;

    for module in modules {
        let emitted =
            parent_emitted && (!top_level || !module.name.contains('.') || cfg.traverse_submodules);
        if !emitted {
            continue;
        }
        for name in &module.prelude {
            let direct_child = format!("{}.{name}", module.name);
            let target = if canonical_module_paths.contains(&direct_child) {
                Some(("module", cfg.traverse_submodules))
            } else if module.classes.iter().any(|item| {
                item.name
                    .rsplit_once('.')
                    .map_or(item.name.as_str(), |(_, name)| name)
                    == name
            }) {
                Some(("class", cfg.generate_classes))
            } else if module.enums.iter().any(|item| {
                item.name
                    .rsplit_once('.')
                    .map_or(item.name.as_str(), |(_, name)| name)
                    == name
            }) {
                Some(("enum", cfg.generate_enums))
            } else if module.functions.iter().any(|item| {
                !matches!(item.kind, FunctionKindIr::Method { .. })
                    && item
                        .name
                        .rsplit_once('.')
                        .map_or(item.name.as_str(), |(_, name)| name)
                        == name
            }) {
                Some(("function", cfg.generate_functions))
            } else if module.properties.iter().any(|item| {
                item.name
                    .rsplit_once('.')
                    .map_or(item.name.as_str(), |(_, name)| name)
                    == name
            }) {
                Some(("property", cfg.generate_properties))
            } else if module.type_vars.iter().any(|item| {
                item.rsplit_once('.')
                    .map_or(item.as_str(), |(_, name)| name)
                    == name
            }) {
                Some(("type variable", cfg.generate_type_vars))
            } else if module.imports.iter().any(|item| {
                item.target
                    .rsplit_once('.')
                    .map_or(item.target.as_str(), |(_, name)| name)
                    == name
            }) {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR prelude target '{}.{name}' is an import, which prelude generation does not support",
                    module.name
                )));
            } else {
                None
            };

            let Some((kind, enabled)) = target else {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR prelude target '{}.{name}' does not resolve to a declared module member",
                    module.name
                )));
            };
            if !enabled {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR prelude target '{}.{name}' is a {kind} disabled by generation configuration",
                    module.name
                )));
            }
        }
        validate_prelude_targets(
            &module.submodules,
            cfg,
            canonical_module_paths,
            emitted && cfg.traverse_submodules,
            false,
        )?;
    }

    Ok(())
}

fn validate_function_parameters(
    function: &str,
    parameters: &[crate::schema::ParameterIr],
    lenient: bool,
) -> Result<()> {
    use crate::schema::ParameterKindIr;

    let mut names = rustc_hash::FxHashSet::default();
    let mut rust_names = rustc_hash::FxHashSet::default();
    let mut previous_rank = None;
    let mut saw_var_positional = false;
    let mut saw_var_keyword = false;
    let mut saw_positional_default = false;

    for parameter in parameters {
        if parameter.name.is_empty() {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR function '{function}' parameter name must be non-empty"
            )));
        }
        if !names.insert(&parameter.name) {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR function '{function}' has duplicate parameter '{}'",
                parameter.name
            )));
        }

        let generated_name = crate::syntax::Ident::from_py(&format!("p_{}", parameter.name));
        let generated_ident: syn::Ident = (&generated_name).try_into().map_err(|_| {
            PyBindgenError::CodegenError(format!(
                "external IR function '{function}' parameter '{}' cannot be represented as a Rust identifier",
                parameter.name
            ))
        })?;
        let canonical_name =
            crate::syntax::naming::canonical_rust_name(&generated_ident.to_string());
        if !rust_names.insert(canonical_name.clone()) {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR function '{function}' has colliding Rust parameter name '{canonical_name}'"
            )));
        }

        let rank = match parameter.kind {
            ParameterKindIr::PositionalOnly => 0,
            ParameterKindIr::PositionalOrKeyword => 1,
            ParameterKindIr::VarPositional => 2,
            ParameterKindIr::KeywordOnly => 3,
            ParameterKindIr::VarKeyword => 4,
        };
        if previous_rank.is_some_and(|previous| rank < previous) {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR function '{function}' has invalid parameter kind order at '{}'",
                parameter.name
            )));
        }
        previous_rank = Some(rank);

        match parameter.kind {
            ParameterKindIr::VarPositional => {
                if std::mem::replace(&mut saw_var_positional, true) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR function '{function}' has multiple variadic positional parameters"
                    )));
                }
                if parameter.has_default {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR function '{function}' variadic parameter '{}' cannot have a default",
                        parameter.name
                    )));
                }
            }
            ParameterKindIr::VarKeyword => {
                if std::mem::replace(&mut saw_var_keyword, true) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR function '{function}' has multiple variadic keyword parameters"
                    )));
                }
                if parameter.has_default {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR function '{function}' variadic parameter '{}' cannot have a default",
                        parameter.name
                    )));
                }
            }
            ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword => {
                if parameter.has_default {
                    saw_positional_default = true;
                } else if saw_positional_default && !lenient {
                    // A required positional after a defaulted one is Python-invalid, but a
                    // default never reaches the emitted Rust signature (`has_default` is
                    // metadata only), so the lowering is order-independent -- lenient IR
                    // accepts it and emits the same code the pinned generator did.
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR function '{function}' required positional parameter '{}' follows a defaulted parameter",
                        parameter.name
                    )));
                }
            }
            ParameterKindIr::KeywordOnly => {}
        }
    }

    Ok(())
}

fn owned_member_path(kind: &str, path: &str, owner: &str) -> Result<String> {
    validate_dotted_path(kind, path)?;
    if path.contains('.') {
        validate_owner(kind, path, "class", owner)?;
        Ok(path.to_owned())
    } else {
        Ok(format!("{owner}.{path}"))
    }
}

fn register_rust_type_symbol(
    symbols: &mut crate::syntax::naming::SymbolTable,
    rust_ident: &str,
    python_path: &str,
) -> Result<()> {
    symbols.register(rust_ident, python_path)
}

fn register_rust_value_symbol(
    symbols: &mut crate::syntax::naming::SymbolTable,
    rust_ident: &str,
    python_path: &str,
) -> Result<()> {
    symbols.register(rust_ident, python_path)
}

fn validate_class_bases(
    modules: &[crate::schema::ModuleIr],
    class_paths: &rustc_hash::FxHashSet<String>,
) -> Result<()> {
    for module in modules {
        for class in &module.classes {
            for base in &class.base_classes {
                validate_dotted_path("class base", base)?;
                if !class_paths.contains(base) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "base '{base}' of class '{}' does not resolve to a class in external IR",
                        class.name
                    )));
                }
            }
        }
        validate_class_bases(&module.submodules, class_paths)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Complete,
}

fn validate_acyclic_inheritance(modules: &[crate::schema::ModuleIr]) -> Result<()> {
    fn collect(
        modules: &[crate::schema::ModuleIr],
        graph: &mut rustc_hash::FxHashMap<String, Vec<String>>,
    ) {
        for module in modules {
            for class in &module.classes {
                graph.insert(class.name.clone(), class.base_classes.clone());
            }
            collect(&module.submodules, graph);
        }
    }

    fn visit(
        node: &str,
        graph: &rustc_hash::FxHashMap<String, Vec<String>>,
        states: &mut rustc_hash::FxHashMap<String, VisitState>,
        stack: &mut Vec<String>,
    ) -> Result<()> {
        match states.get(node) {
            Some(VisitState::Complete) => return Ok(()),
            Some(VisitState::Visiting) => {
                let cycle_start = stack.iter().position(|item| item == node).unwrap_or(0);
                let mut cycle = stack[cycle_start..].to_vec();
                cycle.push(node.to_owned());
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR inheritance cycle: {}",
                    cycle.join(" -> ")
                )));
            }
            None => {}
        }

        states.insert(node.to_owned(), VisitState::Visiting);
        stack.push(node.to_owned());
        if let Some(bases) = graph.get(node) {
            for base in bases {
                visit(base, graph, states, stack)?;
            }
        }
        stack.pop();
        states.insert(node.to_owned(), VisitState::Complete);
        Ok(())
    }

    let mut graph = rustc_hash::FxHashMap::default();
    collect(modules, &mut graph);
    let mut states = rustc_hash::FxHashMap::default();
    let mut stack = Vec::new();
    for class in graph.keys() {
        visit(class, &graph, &mut states, &mut stack)?;
    }
    Ok(())
}

fn validate_owner(kind: &str, path: &str, owner_kind: &str, expected_owner: &str) -> Result<()> {
    let actual_owner = path.rsplit_once('.').map(|(owner, _)| owner);
    if actual_owner != Some(expected_owner) {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR {kind} path '{path}' must be owned by {owner_kind} '{expected_owner}'"
        )));
    }
    Ok(())
}

fn register_definition(
    definitions: &mut rustc_hash::FxHashMap<String, &'static str>,
    path: &str,
    kind: &'static str,
) -> Result<()> {
    if let Some(previous_kind) = definitions.insert(path.to_owned(), kind) {
        return Err(PyBindgenError::CodegenError(format!(
            "duplicate definition path '{path}' in external IR ({previous_kind} and {kind})"
        )));
    }
    Ok(())
}

fn validate_dotted_path(kind: &str, path: &str) -> Result<()> {
    if path.is_empty() || path.split('.').any(str::is_empty) {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR {kind} path '{path}' must be a non-empty dotted path with no empty segments"
        )));
    }
    Ok(())
}
