use crate::{schema::SchemaIr, PyBindgenError, Result};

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

pub(crate) fn validate_schema(schema: SchemaIr) -> Result<ValidatedSchema> {
    let mut module_paths = rustc_hash::FxHashSet::default();
    let mut definition_paths = rustc_hash::FxHashMap::default();
    let mut class_paths = rustc_hash::FxHashSet::default();
    validate_modules(
        &schema.modules,
        None,
        &mut module_paths,
        &mut definition_paths,
        &mut class_paths,
    )?;

    let mut root_type_symbols = crate::syntax::naming::SymbolTable::new("type");
    if schema_requires_root_support(&schema.modules) {
        for generated_name in [
            crate::syntax::class::ROOT_TRAIT_NAME,
            crate::syntax::class::PY_TYPE_MARKER_NAME,
            crate::syntax::class::COLLECTION_WRAPPER_NAME,
        ] {
            register_rust_type_symbol(
                &mut root_type_symbols,
                generated_name,
                "<generated root support>",
            )?;
        }
    }
    for module in &schema.modules {
        let python_ident = crate::syntax::Ident::from_py(
            module
                .name
                .rsplit_once('.')
                .map_or(&module.name, |(_, name)| name),
        );
        let rust_ident = crate::syntax::naming::rust_ident(
            &python_ident,
            crate::syntax::naming::SymbolKind::Module,
        )
        .ok_or_else(|| {
            PyBindgenError::CodegenError(format!(
                "external IR module '{}' cannot be represented as a Rust type symbol",
                module.name
            ))
        })?;
        register_rust_type_symbol(
            &mut root_type_symbols,
            &rust_ident.to_string(),
            &module.name,
        )?;
    }
    validate_class_bases(&schema.modules, &class_paths)?;
    validate_acyclic_inheritance(&schema.modules)?;
    Ok(ValidatedSchema(schema))
}

fn schema_requires_root_support(modules: &[crate::schema::ModuleIr]) -> bool {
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

    modules.iter().any(|module| {
        !module.classes.is_empty()
            || module.functions.iter().any(function_mentions_collection)
            || module.properties.iter().any(property_mentions_collection)
            || module.classes.iter().any(|class| {
                class.methods.iter().any(function_mentions_collection)
                    || class.properties.iter().any(property_mentions_collection)
            })
            || schema_requires_root_support(&module.submodules)
    })
}

fn validate_modules(
    modules: &[crate::schema::ModuleIr],
    parent_module: Option<&str>,
    module_paths: &mut rustc_hash::FxHashSet<String>,
    definition_paths: &mut rustc_hash::FxHashMap<String, &'static str>,
    class_paths: &mut rustc_hash::FxHashSet<String>,
) -> Result<()> {
    for module in modules {
        let mut rust_type_symbols = crate::syntax::naming::SymbolTable::new("type");
        let mut rust_value_symbols = crate::syntax::naming::SymbolTable::new("value");
        validate_dotted_path("module", &module.name)?;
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
            for method in &class.methods {
                let method_path = owned_member_path("method", &method.name, &class.name)?;
                register_definition(definition_paths, &method_path, "method")?;
                let method_name = method_path
                    .rsplit_once('.')
                    .map_or(method_path.as_str(), |(_, name)| name);
                if !matches!(
                    method.kind,
                    crate::schema::FunctionKindIr::Method {
                        method_type: crate::schema::MethodKindIr::Constructor
                            | crate::schema::MethodKindIr::Callable
                    }
                ) {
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
                let property_name = property_path
                    .rsplit_once('.')
                    .map_or(property_path.as_str(), |(_, name)| name);
                register_rust_value_symbol(&mut rust_value_symbols, property_name, &property_path)?;
                if !property.readonly {
                    register_rust_value_symbol(
                        &mut rust_value_symbols,
                        &format!("set_{property_name}"),
                        &property_path,
                    )?;
                }
            }
        }
        for py_enum in &module.enums {
            validate_dotted_path("enum", &py_enum.name)?;
            validate_owner("enum", &py_enum.name, "module", &module.name)?;
            if py_enum.is_flag || py_enum.is_open {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR enum '{}' requests unsupported enum semantics (is_flag={}, is_open={}); use a raw class wrapper until these semantics are implemented",
                    py_enum.name, py_enum.is_flag, py_enum.is_open
                )));
            }
            register_definition(definition_paths, &py_enum.name, "enum")?;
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
        for function in &module.functions {
            validate_dotted_path("function", &function.name)?;
            validate_owner("function", &function.name, "module", &module.name)?;
            register_definition(definition_paths, &function.name, "function")?;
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
        for property in &module.properties {
            validate_dotted_path("property", &property.name)?;
            validate_owner("property", &property.name, "module", &module.name)?;
            register_definition(definition_paths, &property.name, "property")?;
        }
        for type_var in &module.type_vars {
            validate_dotted_path("type variable", type_var)?;
            validate_owner("type variable", type_var, "module", &module.name)?;
            register_definition(definition_paths, type_var, "type variable")?;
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
            register_rust_type_symbol(&mut rust_type_symbols, &rust_ident.to_string(), type_var)?;
        }
        for import in &module.imports {
            validate_dotted_path("import origin", &import.origin)?;
            validate_dotted_path("import target", &import.target)?;
            validate_owner("import target", &import.target, "module", &module.name)?;
            let parsed = crate::syntax::Import::new(
                crate::syntax::Path::from_py(&import.origin),
                crate::syntax::Path::from_py(&import.target),
            );
            if parsed.import_type == crate::syntax::import::ImportType::SubmoduleReexport
                && parsed.origin != parsed.target
            {
                let alias: syn::Ident = parsed.target.name().try_into().map_err(|_| {
                    PyBindgenError::CodegenError(format!(
                        "external IR import target '{}' cannot be represented as a Rust symbol",
                        import.target
                    ))
                })?;
                register_rust_type_symbol(
                    &mut rust_type_symbols,
                    &alias.to_string(),
                    &format!("import '{}' as '{}'", import.origin, import.target),
                )?;
            }
        }
        for submodule in &module.submodules {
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
        validate_modules(
            &module.submodules,
            Some(&module.name),
            module_paths,
            definition_paths,
            class_paths,
        )?;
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
