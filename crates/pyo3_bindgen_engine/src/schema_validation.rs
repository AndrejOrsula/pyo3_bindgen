use crate::schema::SchemaIr;
use crate::{
    Config, GenerationBudget, GenerationOptions, PyBindgenError, ResourceKind,
    ResourceLimitExceeded, ResourcePhase, Result,
};

struct ValidationMeter<'a> {
    budget: &'a crate::resource::BudgetTracker,
    nodes: usize,
    steps: usize,
}

impl ValidationMeter<'_> {
    fn charge(&mut self) -> Result<()> {
        self.nodes = self.nodes.checked_add(1).ok_or_else(|| {
            PyBindgenError::ResourceLimitExceeded(ResourceLimitExceeded {
                kind: ResourceKind::ModelNodes,
                phase: ResourcePhase::Validation,
                observed: u128::MAX,
                limit: GenerationBudget::default().max_model_nodes as u128,
            })
        })?;
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Validation,
            self.nodes as u128,
        )?;
        if self.nodes % VALIDATION_CHECKPOINT_INTERVAL == 0 {
            self.checkpoint()?;
        }
        Ok(())
    }

    /// Count one unit of validation traversal that is not a model node.
    fn step(&mut self) -> Result<()> {
        self.advance(1)
    }

    /// Count `amount` units of validation traversal that are not model nodes, and check
    /// wall time and peak RSS whenever the cumulative count reaches a new multiple of 256.
    fn advance(&mut self, amount: usize) -> Result<()> {
        let before = self.steps / VALIDATION_CHECKPOINT_INTERVAL;
        self.steps = self.steps.saturating_add(amount);
        if self.steps / VALIDATION_CHECKPOINT_INTERVAL != before {
            self.checkpoint()?;
        }
        Ok(())
    }

    fn checkpoint(&self) -> Result<()> {
        self.budget.checkpoint_wall(ResourcePhase::Validation)?;
        self.budget
            .checkpoint_peak_rss_delta(ResourcePhase::Validation)
    }
}

const VALIDATION_CHECKPOINT_INTERVAL: usize = 256;

struct SchemaResolutionIndex<'a> {
    definitions: rustc_hash::FxHashMap<String, DefinitionKind>,
    imports_by_target: rustc_hash::FxHashMap<String, Vec<&'a crate::schema::ImportIr>>,
}

impl<'a> SchemaResolutionIndex<'a> {
    fn build(
        modules: &'a [crate::schema::ModuleIr],
        cfg: &Config,
        meter: &mut ValidationMeter<'_>,
    ) -> Result<Self> {
        fn collect<'a>(
            modules: &'a [crate::schema::ModuleIr],
            cfg: &Config,
            parent_emitted: bool,
            top_level: bool,
            definitions: &mut rustc_hash::FxHashMap<String, DefinitionKind>,
            imports: &mut rustc_hash::FxHashMap<String, Vec<&'a crate::schema::ImportIr>>,
            meter: &mut ValidationMeter<'_>,
        ) -> Result<()> {
            for module in modules {
                let emitted = parent_emitted
                    && (!top_level || !module.name.contains('.') || cfg.traverse_submodules);
                let root_only = parent_emitted
                    && top_level
                    && module.name.contains('.')
                    && !cfg.traverse_submodules;
                if !emitted && !root_only {
                    continue;
                }
                let name = module.name.as_str();
                let mut prefixes = name
                    .match_indices('.')
                    .map(|(index, _)| &name[..index])
                    .collect::<Vec<_>>();
                prefixes.push(name);
                for prefix in prefixes {
                    if prefix == name.split('.').next().unwrap_or(name) || emitted {
                        meter.charge()?;
                        definitions
                            .entry(prefix.to_owned())
                            .or_insert(DefinitionKind::Module);
                    }
                }
                if !emitted {
                    continue;
                }
                for (enabled, paths, kind) in [
                    (
                        cfg.generate_classes,
                        module
                            .classes
                            .iter()
                            .map(|item| item.name.as_str())
                            .collect::<Vec<_>>(),
                        DefinitionKind::Class,
                    ),
                    (
                        cfg.generate_enums,
                        module
                            .enums
                            .iter()
                            .map(|item| item.name.as_str())
                            .collect::<Vec<_>>(),
                        DefinitionKind::Enum,
                    ),
                    (
                        cfg.generate_functions,
                        module
                            .functions
                            .iter()
                            .map(|item| item.name.as_str())
                            .collect::<Vec<_>>(),
                        DefinitionKind::Function,
                    ),
                    (
                        cfg.generate_properties,
                        module
                            .properties
                            .iter()
                            .map(|item| item.name.as_str())
                            .collect::<Vec<_>>(),
                        DefinitionKind::Property,
                    ),
                    (
                        cfg.generate_type_vars,
                        module
                            .type_vars
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                        DefinitionKind::TypeVar,
                    ),
                ] {
                    if enabled {
                        for path in paths {
                            meter.charge()?;
                            definitions.entry(path.to_owned()).or_insert(kind);
                        }
                    }
                }
                for import in &module.imports {
                    if import.origin != import.target {
                        meter.charge()?;
                        imports
                            .entry(import.target.clone())
                            .or_default()
                            .push(import);
                    }
                }
                if cfg.traverse_submodules {
                    collect(
                        &module.submodules,
                        cfg,
                        emitted,
                        false,
                        definitions,
                        imports,
                        meter,
                    )?;
                }
            }
            Ok(())
        }

        let mut index = Self {
            definitions: rustc_hash::FxHashMap::default(),
            imports_by_target: rustc_hash::FxHashMap::default(),
        };
        collect(
            modules,
            cfg,
            true,
            true,
            &mut index.definitions,
            &mut index.imports_by_target,
            meter,
        )?;
        Ok(index)
    }

    fn matching_imports<'b>(
        &'b self,
        path: &str,
        meter: &mut ValidationMeter<'_>,
    ) -> Result<Option<&'b [&'a crate::schema::ImportIr]>> {
        let mut end = path.len();
        loop {
            meter.charge()?;
            if let Some(imports) = self.imports_by_target.get(&path[..end]) {
                return Ok(Some(imports));
            }
            let Some(index) = path[..end].rfind('.') else {
                return Ok(None);
            };
            end = index;
        }
    }
}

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

fn dotted_path_suffix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if path == prefix {
        Some("")
    } else {
        path.strip_prefix(prefix)?.strip_prefix('.')
    }
}

/// Resolve an emitted schema path through zero or more explicit import aliases.
///
/// Returning the final definition kind (rather than merely inspecting the immediate
/// origin) keeps schema validation aligned with generation for chained re-exports.
/// Ambiguous aliases and cycles are rejected before lowering can silently drop them.
fn resolve_emitted_definition_kind_in_schema(
    index: &SchemaResolutionIndex<'_>,
    path: &str,
    cfg: &Config,
    resolving: &mut Vec<String>,
    applied_targets: &mut Vec<String>,
    meter: &mut ValidationMeter<'_>,
) -> Result<Option<DefinitionKind>> {
    const MAX_IMPORT_CHAIN: usize = 256;
    meter.charge()?;
    if let Some(kind) = index.definitions.get(path) {
        return Ok(Some(*kind));
    }
    if !cfg.generate_imports {
        return Ok(None);
    }
    if resolving.len() >= MAX_IMPORT_CHAIN {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR import chain while resolving '{path}' exceeds the supported depth \
             ({MAX_IMPORT_CHAIN})"
        )));
    }
    if let Some(cycle_start) = resolving.iter().position(|candidate| candidate == path) {
        let mut cycle = resolving[cycle_start..].to_vec();
        cycle.push(path.to_owned());
        return Err(PyBindgenError::CodegenError(format!(
            "external IR import cycle while resolving '{path}': {}",
            cycle.join(" -> ")
        )));
    }

    let Some(imports) = index.matching_imports(path, meter)? else {
        return Ok(None);
    };
    match imports {
        [] => Ok(None),
        [import] => {
            let suffix = dotted_path_suffix(path, &import.target)
                .expect("collected only matching import prefixes");
            let rewritten = if suffix.is_empty() {
                import.origin.clone()
            } else {
                format!("{}.{suffix}", import.origin)
            };
            if let Some(cycle_start) = applied_targets
                .iter()
                .position(|target| target == &import.target)
                .filter(|_| rewritten.split('.').count() >= path.split('.').count())
            {
                let mut cycle = resolving[cycle_start..].to_vec();
                cycle.push(path.to_owned());
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR import cycle while resolving '{path}': {}",
                    cycle.join(" -> ")
                )));
            }
            resolving.push(path.to_owned());
            applied_targets.push(import.target.clone());
            let resolved = resolve_emitted_definition_kind_in_schema(
                index,
                &rewritten,
                cfg,
                resolving,
                applied_targets,
                meter,
            );
            applied_targets.pop();
            resolving.pop();
            resolved
        }
        _ => Err(PyBindgenError::CodegenError(format!(
            "external IR import target '{path}' is ambiguous: it aliases multiple origins ({})",
            imports
                .iter()
                .map(|import| import.origin.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Reusable schema-wide import resolver for validation and capture repair.
pub(crate) struct SchemaPathResolver<'schema, 'budget> {
    index: SchemaResolutionIndex<'schema>,
    cfg: &'budget Config,
    meter: ValidationMeter<'budget>,
}

impl<'schema, 'budget> SchemaPathResolver<'schema, 'budget> {
    pub(crate) fn new(
        modules: &'schema [crate::schema::ModuleIr],
        cfg: &'budget Config,
        budget: &'budget crate::resource::BudgetTracker,
    ) -> Result<Self> {
        let mut meter = ValidationMeter {
            budget,
            nodes: 0,
            steps: 0,
        };
        let index = SchemaResolutionIndex::build(modules, cfg, &mut meter)?;
        Ok(Self { index, cfg, meter })
    }

    pub(crate) fn resolves(&mut self, path: &str) -> Result<bool> {
        resolve_emitted_definition_kind_in_schema(
            &self.index,
            path,
            self.cfg,
            &mut Vec::new(),
            &mut Vec::new(),
            &mut self.meter,
        )
        .map(|kind| kind.is_some())
    }
}

/// Check fields that capture repair may remove before whole-schema validation.
pub(crate) fn validate_capture_edges(module: &crate::schema::ModuleIr) -> Result<()> {
    validate_prelude(&module.name, &module.prelude)?;
    for import in &module.imports {
        validate_dotted_path("import origin", &import.origin)?;
        validate_dotted_path("import target", &import.target)?;
        validate_owner("import target", &import.target, "module", &module.name)?;
    }
    Ok(())
}

/// External schema proven safe to lower into syntax modules.
///
/// Validation is centralized here so every IR entry point observes the same
/// invariants before `Path::from_py` can normalize malformed input.
type RetainedC3Linearizations = std::sync::Arc<std::collections::BTreeMap<String, Vec<String>>>;

#[derive(Clone)]
pub(crate) struct ValidatedSchema<'a> {
    schema: &'a SchemaIr,
    nested_owners: crate::nested_metadata::NestedOwners,
    c3_linearizations: Option<RetainedC3Linearizations>,
}

impl<'a> ValidatedSchema<'a> {
    pub(crate) fn schema(&self) -> &'a SchemaIr {
        self.schema
    }

    pub(crate) fn into_schema_and_nested_owners(
        self,
    ) -> (&'a SchemaIr, crate::nested_metadata::NestedOwners) {
        (self.schema, self.nested_owners)
    }

    pub(crate) fn nested_owners(&self) -> &crate::nested_metadata::NestedOwners {
        &self.nested_owners
    }

    pub(crate) fn c3_linearizations(&self) -> Option<&RetainedC3Linearizations> {
        self.c3_linearizations.as_ref()
    }
}

pub(crate) const MAX_SUBMODULE_DEPTH: usize = 256;

#[cfg(test)]
pub(crate) fn validate_schema<'a>(
    schema: &'a SchemaIr,
    cfg: &Config,
) -> Result<ValidatedSchema<'a>> {
    validate_schema_with_enum_values(
        schema,
        cfg,
        &GenerationOptions::new(),
        &std::collections::BTreeMap::new(),
    )
}

pub(crate) fn validate_schema_with_enum_values<'a>(
    schema: &'a SchemaIr,
    cfg: &Config,
    options: &GenerationOptions,
    enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
) -> Result<ValidatedSchema<'a>> {
    let budget = crate::resource::BudgetTracker::new(GenerationBudget::default());
    validate_schema_with_enum_values_and_budget(schema, cfg, options, enum_values, &budget)
}

/// Validate an external schema while charging validation work to the generation budget.
pub(crate) fn validate_schema_with_enum_values_and_budget<'a>(
    schema: &'a SchemaIr,
    cfg: &Config,
    options: &GenerationOptions,
    enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    budget: &crate::resource::BudgetTracker,
) -> Result<ValidatedSchema<'a>> {
    validate_schema_with_enum_values_and_budget_and_nested_selection(
        schema,
        cfg,
        options,
        enum_values,
        budget,
        false,
    )
}

/// Validate an external schema and retain bounded C3 facts for nested selection when requested.
pub(crate) fn validate_schema_with_enum_values_and_budget_and_nested_selection<'a>(
    schema: &'a SchemaIr,
    cfg: &Config,
    options: &GenerationOptions,
    enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    budget: &crate::resource::BudgetTracker,
    retain_nested_selection: bool,
) -> Result<ValidatedSchema<'a>> {
    let mut meter = ValidationMeter {
        budget,
        nodes: 0,
        steps: 0,
    };
    let nested = if options.nested_classes() {
        // Owner derivation is bounded by the fixed nested-metadata ceilings, so one
        // checkpoint after it is enough.
        let nested = crate::nested_metadata::derive_owner_map(schema).map_err(|error| {
            PyBindgenError::CodegenError(format!(
                "external IR nested class ownership is invalid: {error}"
            ))
        })?;
        meter.checkpoint()?;
        nested
    } else {
        crate::nested_metadata::NestedOwnerValidation {
            owners: crate::nested_metadata::NestedOwners::new(),
            model_nodes: 0,
        }
    };
    // Index construction below is recursive. Check its hard ceiling iteratively
    // even when callers raise the configurable generation budget above it.
    let mut pending = schema
        .modules
        .iter()
        .map(|module| (module, 0))
        .collect::<Vec<_>>();
    while let Some((module, depth)) = pending.pop() {
        meter.step()?;
        if depth > MAX_SUBMODULE_DEPTH {
            return Err(PyBindgenError::CodegenError(format!(
                "external IR submodule nesting exceeds the supported depth ({MAX_SUBMODULE_DEPTH})"
            )));
        }
        pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
    }
    let resolution_index = SchemaResolutionIndex::build(&schema.modules, cfg, &mut meter)?;
    let mut module_paths = rustc_hash::FxHashSet::default();
    let mut definition_paths = rustc_hash::FxHashMap::default();
    let mut class_paths = rustc_hash::FxHashSet::default();
    // Schema-wide annotation mappings are prepared once here and reused by every module
    // scan below; rebuilding them per module made validation quadratic in module count.
    let schema_annotations = crate::syntax::IrSchemaAnnotations::new(&schema.modules);
    validate_modules(
        &schema.modules,
        &resolution_index,
        &mut meter,
        &schema_annotations,
        None,
        cfg,
        options,
        enum_values,
        true,
        &mut module_paths,
        &mut definition_paths,
        &mut class_paths,
        &nested.owners,
        0,
    )?;
    let canonical_module_paths = module_paths
        .iter()
        .flat_map(|path| {
            path.match_indices('.')
                .map(|(index, _)| path[..index].to_owned())
                .chain(std::iter::once(path.to_owned()))
        })
        .collect::<rustc_hash::FxHashSet<_>>();
    let emitted_canonical_module_paths = canonical_module_paths
        .iter()
        .filter(|path| !path.contains('.') || cfg.traverse_submodules)
        .cloned()
        .collect::<rustc_hash::FxHashSet<_>>();
    let definition_is_emitted = |path: &str, kind: &str| match kind {
        "class" => cfg.generate_classes,
        "enum" => cfg.generate_enums,
        "function" => cfg.generate_functions,
        "method" => cfg.generate_classes && cfg.generate_functions,
        "property" => {
            let owner = path.rsplit_once('.').map(|(owner, _)| owner);
            cfg.generate_properties
                && owner.is_none_or(|owner| !class_paths.contains(owner) || cfg.generate_classes)
        }
        "type variable" => cfg.generate_type_vars,
        _ => true,
    };
    for canonical_module_path in &emitted_canonical_module_paths {
        meter.step()?;
        if let Some(kind) = definition_paths
            .get(canonical_module_path)
            .filter(|kind| **kind != "module")
            .filter(|kind| definition_is_emitted(canonical_module_path, kind))
        {
            return Err(PyBindgenError::CodegenError(format!(
                "canonical external IR module path '{canonical_module_path}' collides with an authored {kind} at the same Python path"
            )));
        }
    }
    validate_canonical_module_import_collisions(
        &schema.modules,
        &resolution_index,
        &mut meter,
        cfg,
        &emitted_canonical_module_paths,
        true,
        true,
    )?;
    if cfg.generate_preludes {
        validate_prelude_targets(
            &schema.modules,
            &resolution_index,
            &mut meter,
            cfg,
            &canonical_module_paths,
            true,
            true,
        )?;
    }

    let mut root_type_symbols = crate::syntax::naming::SymbolTable::new("type");
    if schema_requires_root_support(&schema.modules, &schema_annotations, cfg, &mut meter)? {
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
        if schema_mentions_collection(&schema.modules, &schema_annotations, cfg, &mut meter)? {
            register_rust_type_symbol(
                &mut root_type_symbols,
                crate::syntax::class::COLLECTION_WRAPPER_NAME,
                "<generated root support>",
            )?;
        }
    }
    let mut root_modules = rustc_hash::FxHashSet::default();
    for module in &schema.modules {
        meter.step()?;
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
                "external IR module '{root}' cannot be represented as a Rust type symbol"
            ))
        })?;
        register_rust_type_symbol(&mut root_type_symbols, &rust_ident.to_string(), root)?;
    }
    validate_class_bases(&schema.modules, &class_paths, &mut meter)?;
    let c3_linearizations = validate_inheritance(
        &schema.modules,
        &mut meter,
        retain_nested_selection && !nested.owners.is_empty(),
    )?;
    Ok(ValidatedSchema {
        schema,
        nested_owners: nested.owners,
        c3_linearizations,
    })
}

fn validate_canonical_module_import_collisions(
    modules: &[crate::schema::ModuleIr],
    index: &SchemaResolutionIndex<'_>,
    meter: &mut ValidationMeter<'_>,
    cfg: &Config,
    canonical_module_paths: &rustc_hash::FxHashSet<String>,
    parent_emitted: bool,
    top_level: bool,
) -> Result<()> {
    for module in modules {
        meter.step()?;
        let emitted =
            parent_emitted && (!top_level || !module.name.contains('.') || cfg.traverse_submodules);
        if !emitted {
            continue;
        }
        if cfg.generate_imports {
            meter.advance(module.imports.len())?;
            let relevant_imports = module.imports.iter().filter(|import| {
                import.origin != import.target && canonical_module_paths.contains(&import.target)
            });
            for import in relevant_imports {
                if resolve_emitted_definition_kind_in_schema(
                    index,
                    &import.origin,
                    cfg,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    meter,
                )?
                .is_some()
                {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR import target '{}' collides with a canonical emitted module path",
                        import.target
                    )));
                }
            }
        }
        validate_canonical_module_import_collisions(
            &module.submodules,
            index,
            meter,
            cfg,
            canonical_module_paths,
            emitted && cfg.traverse_submodules,
            false,
        )?;
    }
    Ok(())
}

fn function_mentions_collection(
    function: &crate::schema::FunctionIr,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> bool {
    annotation_mentions_collection(&function.return_type, local_annotation_types)
        || function.params.iter().any(|parameter| {
            annotation_mentions_collection(&parameter.annotation, local_annotation_types)
        })
}

fn property_mentions_collection(
    property: &crate::schema::PropertyIr,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> bool {
    annotation_mentions_collection(&property.py_type, local_annotation_types)
        || property.setter_type.as_deref().is_some_and(|annotation| {
            annotation_mentions_collection(annotation, local_annotation_types)
        })
}

fn annotation_mentions_collection(
    annotation: &str,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> bool {
    crate::syntax::Function::parse_ir_annotation(annotation, local_annotation_types)
        .is_ok_and(|annotation| annotation.mentions_collection())
}

/// Walk the emitted module tree looking for what needs generated root-type support.
/// `count_classes` selects the reservation scope: with it set, the mere presence of an
/// emitted class counts (the root trait + type marker back every class); with it clear,
/// only an actually-used collection counts (the `PyCollection` wrapper). Collection use
/// inside a class's own methods/properties always counts regardless.
fn scan_root_support(
    modules: &[crate::schema::ModuleIr],
    schema_annotations: &crate::syntax::IrSchemaAnnotations<'_>,
    cfg: &Config,
    parent_emitted: bool,
    top_level: bool,
    count_classes: bool,
    meter: &mut ValidationMeter<'_>,
) -> Result<bool> {
    for module in modules {
        meter.step()?;
        let emits_namespace = !top_level || !module.name.contains('.') || cfg.traverse_submodules;
        let emitted = parent_emitted && emits_namespace;
        if emitted {
            if count_classes && cfg.generate_classes && !module.classes.is_empty() {
                return Ok(true);
            }
            let local_annotation_types = crate::syntax::IrAnnotationTypes::new(
                crate::syntax::Module::ir_annotation_types(module, schema_annotations),
            );
            if cfg.generate_functions {
                for function in &module.functions {
                    meter.advance(1usize.saturating_add(function.params.len()))?;
                    if function_mentions_collection(function, &local_annotation_types) {
                        return Ok(true);
                    }
                }
            }
            if cfg.generate_properties {
                for property in &module.properties {
                    meter.step()?;
                    if property_mentions_collection(property, &local_annotation_types) {
                        return Ok(true);
                    }
                }
            }
            if cfg.generate_classes {
                for class in &module.classes {
                    meter.step()?;
                    if cfg.generate_functions {
                        for function in &class.methods {
                            meter.advance(1usize.saturating_add(function.params.len()))?;
                            if function_mentions_collection(function, &local_annotation_types) {
                                return Ok(true);
                            }
                        }
                    }
                    if cfg.generate_properties {
                        for property in &class.properties {
                            meter.step()?;
                            if property_mentions_collection(property, &local_annotation_types) {
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
        if scan_root_support(
            &module.submodules,
            schema_annotations,
            cfg,
            emitted && cfg.traverse_submodules,
            false,
            count_classes,
            meter,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the crate needs the root trait + type marker: any emitted class or any used
/// collection. Matches `Codegen`'s `has_any_class() || has_any_collection()` gate.
fn schema_requires_root_support(
    modules: &[crate::schema::ModuleIr],
    schema_annotations: &crate::syntax::IrSchemaAnnotations<'_>,
    cfg: &Config,
    meter: &mut ValidationMeter<'_>,
) -> Result<bool> {
    scan_root_support(modules, schema_annotations, cfg, true, true, true, meter)
}

/// Whether the crate actually uses a collection type (so the `PyCollection` wrapper is
/// emitted). Matches `Codegen::has_any_collection`.
fn schema_mentions_collection(
    modules: &[crate::schema::ModuleIr],
    schema_annotations: &crate::syntax::IrSchemaAnnotations<'_>,
    cfg: &Config,
    meter: &mut ValidationMeter<'_>,
) -> Result<bool> {
    scan_root_support(modules, schema_annotations, cfg, true, true, false, meter)
}

#[expect(clippy::too_many_arguments)]
fn validate_modules(
    modules: &[crate::schema::ModuleIr],
    index: &SchemaResolutionIndex<'_>,
    meter: &mut ValidationMeter<'_>,
    schema_annotations: &crate::syntax::IrSchemaAnnotations<'_>,
    parent_module: Option<&str>,
    cfg: &Config,
    options: &GenerationOptions,
    enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    namespace_emitted: bool,
    module_paths: &mut rustc_hash::FxHashSet<String>,
    definition_paths: &mut rustc_hash::FxHashMap<String, &'static str>,
    class_paths: &mut rustc_hash::FxHashSet<String>,
    nested_owners: &crate::nested_metadata::NestedOwners,
    depth: usize,
) -> Result<()> {
    // Bound submodule-nesting recursion so a pathologically deep in-memory `SchemaIr` (the
    // JSON path is already capped by serde's recursion limit) fails with a clear error
    // instead of overflowing the stack.
    if depth > MAX_SUBMODULE_DEPTH {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR submodule nesting exceeds the supported depth ({MAX_SUBMODULE_DEPTH})"
        )));
    }
    for module in modules {
        meter.step()?;
        // Flat dotted top-level IR is canonicalized under a synthetic root before
        // generation. With traversal disabled, that authored child is structural
        // input only and contributes no Rust namespace.
        let namespace_emitted = namespace_emitted
            && (parent_module.is_some() || !module.name.contains('.') || cfg.traverse_submodules);
        let mut rust_type_symbols = crate::syntax::naming::SymbolTable::new("type");
        let mut rust_value_symbols = crate::syntax::naming::SymbolTable::new("value");
        validate_dotted_path("module", &module.name)?;
        meter.advance(module.prelude.len())?;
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
        let local_annotation_types = crate::syntax::IrAnnotationTypes::new(
            crate::syntax::Module::ir_annotation_types(module, schema_annotations),
        );
        for class in &module.classes {
            meter.step()?;
            let mut rust_value_symbols = crate::syntax::naming::SymbolTable::new("value");
            validate_dotted_path("class", &class.name)?;
            if nested_owners.contains_key(&class.name) {
                if nested_owners.get(&class.name).map(String::as_str)
                    != class.name.rsplit_once('.').map(|(owner, _)| owner)
                {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR nested class '{}' has contradictory owner metadata",
                        class.name
                    )));
                }
            } else {
                validate_owner("class", &class.name, "module", &module.name)?;
            }
            register_definition(definition_paths, &class.name, "class")?;
            class_paths.insert(class.name.clone());
            if namespace_emitted && cfg.generate_classes && !nested_owners.contains_key(&class.name)
            {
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
                meter.step()?;
                if !matches!(method.kind, crate::schema::FunctionKindIr::Method { .. }) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR class member '{}' must use FunctionKindIr::Method",
                        method.name
                    )));
                }
                let method_path = owned_member_path("method", &method.name, &class.name)?;
                meter.advance(method.params.len())?;
                validate_function_annotations(
                    &method_path,
                    &method.params,
                    &method.return_type,
                    &local_annotation_types,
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
                meter.step()?;
                let property_path = owned_member_path("property", &property.name, &class.name)?;
                validate_property_annotations(
                    &property_path,
                    &property.py_type,
                    property.setter_type.as_deref(),
                    &local_annotation_types,
                )?;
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
            meter.step()?;
            validate_dotted_path("enum", &py_enum.name)?;
            validate_owner("enum", &py_enum.name, "module", &module.name)?;
            if cfg.generate_enums
                && !cfg.lenient_external_ir
                && !py_enum.plain_mirror
                && (py_enum.is_flag || py_enum.is_open)
                && !enum_values.get(&py_enum.name).is_some_and(|entry| {
                    entry.support == crate::enum_metadata::MetadataSupport::Supported
                        && match &entry.family {
                            crate::enum_metadata::EnumFamily::FlagBits { .. } => {
                                options.flag_enum_values() && py_enum.is_flag && !py_enum.is_open
                            }
                            crate::enum_metadata::EnumFamily::OpenInteger => {
                                options.open_enum_values()
                                    && py_enum.is_open
                                    && !py_enum.is_flag
                                    && !py_enum.string_backed
                            }
                            crate::enum_metadata::EnumFamily::OpenString => {
                                options.open_enum_values()
                                    && py_enum.is_open
                                    && !py_enum.is_flag
                                    && py_enum.string_backed
                            }
                        }
                })
            {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR enum '{}' requests unsupported enum semantics (is_flag={}, is_open={}); use a raw class wrapper until these semantics are implemented, or set \"plain_mirror\": true on the enum to explicitly accept a plain mirror enum with the flag/open semantics dropped, or enable lenient external IR",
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
            meter.step()?;
            if matches!(function.kind, crate::schema::FunctionKindIr::Method { .. }) {
                return Err(PyBindgenError::CodegenError(format!(
                    "external IR module function '{}' cannot use FunctionKindIr::Method",
                    function.name
                )));
            }
            validate_dotted_path("function", &function.name)?;
            validate_owner("function", &function.name, "module", &module.name)?;
            meter.advance(function.params.len())?;
            validate_function_annotations(
                &function.name,
                &function.params,
                &function.return_type,
                &local_annotation_types,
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
            meter.step()?;
            validate_dotted_path("property", &property.name)?;
            validate_owner("property", &property.name, "module", &module.name)?;
            validate_property_annotations(
                &property.name,
                &property.py_type,
                property.setter_type.as_deref(),
                &local_annotation_types,
            )?;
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
            meter.step()?;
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
            meter.step()?;
            validate_dotted_path("import origin", &import.origin)?;
            validate_dotted_path("import target", &import.target)?;
            validate_owner("import target", &import.target, "module", &module.name)?;
            let parsed = crate::syntax::Import::new(
                crate::syntax::Path::from_py(&import.origin),
                crate::syntax::Path::from_py(&import.target),
            );
            if namespace_emitted && cfg.generate_imports && parsed.is_nonidentity() {
                if let Some(kind) = resolve_emitted_definition_kind_in_schema(
                    index,
                    &import.origin,
                    cfg,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    meter,
                )? {
                    let alias = crate::syntax::naming::rust_ident(
                        parsed.target.name(),
                        kind.symbol_kind(),
                    )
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
            index,
            meter,
            schema_annotations,
            Some(&module.name),
            cfg,
            options,
            enum_values,
            namespace_emitted && cfg.traverse_submodules,
            module_paths,
            definition_paths,
            class_paths,
            nested_owners,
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
    index: &SchemaResolutionIndex<'_>,
    meter: &mut ValidationMeter<'_>,
    cfg: &Config,
    canonical_module_paths: &rustc_hash::FxHashSet<String>,
    parent_emitted: bool,
    top_level: bool,
) -> Result<()> {
    use crate::schema::FunctionKindIr;

    for module in modules {
        meter.step()?;
        let emitted =
            parent_emitted && (!top_level || !module.name.contains('.') || cfg.traverse_submodules);
        if !emitted {
            continue;
        }
        for name in &module.prelude {
            // Each name scans every declaration and import of its module.
            meter.advance(
                1usize
                    .saturating_add(module.classes.len())
                    .saturating_add(module.enums.len())
                    .saturating_add(module.functions.len())
                    .saturating_add(module.properties.len())
                    .saturating_add(module.type_vars.len())
                    .saturating_add(module.imports.len()),
            )?;
            let direct_child = format!("{}.{name}", module.name);
            let has_module = canonical_module_paths.contains(&direct_child);
            let has_class = module.classes.iter().any(|item| {
                item.name
                    .strip_prefix(&format!("{}.", module.name))
                    .is_some_and(|suffix| !suffix.contains('.') && suffix == name)
            });
            let has_enum = module.enums.iter().any(|item| {
                item.name
                    .rsplit_once('.')
                    .map_or(item.name.as_str(), |(_, name)| name)
                    == name
            });
            let has_function = module.functions.iter().any(|item| {
                !matches!(item.kind, FunctionKindIr::Method { .. })
                    && item
                        .name
                        .rsplit_once('.')
                        .map_or(item.name.as_str(), |(_, name)| name)
                        == name
            });
            let has_property = module.properties.iter().any(|item| {
                item.name
                    .rsplit_once('.')
                    .map_or(item.name.as_str(), |(_, name)| name)
                    == name
            });
            let has_type_var = module.type_vars.iter().any(|item| {
                item.rsplit_once('.')
                    .map_or(item.as_str(), |(_, name)| name)
                    == name
            });
            let matching_imports = module
                .imports
                .iter()
                .filter(|import| import.target == direct_child)
                .collect::<Vec<_>>();

            // Prefer enabled declarations. A disabled declaration does not occupy the
            // emitted namespace, so an enabled import alias with the same Python target
            // may legitimately supply the prelude item instead.
            let target = if has_module && cfg.traverse_submodules {
                Some(("module", true))
            } else if has_class && cfg.generate_classes {
                Some(("class", true))
            } else if has_enum && cfg.generate_enums {
                Some(("enum", true))
            } else if has_function && cfg.generate_functions {
                Some(("function", true))
            } else if has_property && cfg.generate_properties {
                Some(("property", true))
            } else if has_type_var && cfg.generate_type_vars {
                Some(("type variable", true))
            } else if !matching_imports.is_empty() {
                if !cfg.generate_imports {
                    Some(("import", false))
                } else if matching_imports
                    .iter()
                    .all(|import| import.origin == import.target)
                {
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR prelude target '{}.{name}' is an identity import and emits no Rust item",
                        module.name
                    )));
                } else if resolve_emitted_definition_kind_in_schema(
                    index,
                    &direct_child,
                    cfg,
                    &mut Vec::new(),
                    &mut Vec::new(),
                    meter,
                )?
                .is_none()
                {
                    let origin = matching_imports
                        .iter()
                        .find(|import| import.origin != import.target)
                        .map_or("<identity import>", |import| import.origin.as_str());
                    return Err(PyBindgenError::CodegenError(format!(
                        "external IR prelude target '{}.{name}' imports unresolved or disabled origin '{}'",
                        module.name, origin
                    )));
                } else {
                    Some(("import", true))
                }
            } else if has_module {
                Some(("module", false))
            } else if has_class {
                Some(("class", false))
            } else if has_enum {
                Some(("enum", false))
            } else if has_function {
                Some(("function", false))
            } else if has_property {
                Some(("property", false))
            } else if has_type_var {
                Some(("type variable", false))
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
            index,
            meter,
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
) -> Result<()> {
    use crate::schema::ParameterKindIr;

    let mut names = rustc_hash::FxHashSet::default();
    let mut rust_names = rustc_hash::FxHashSet::default();
    let mut previous_rank = None;
    let mut saw_var_positional = false;
    let mut saw_var_keyword = false;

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
            // A required positional after a defaulted one is Python-invalid, but a
            // default never reaches the emitted Rust signature (`has_default` is
            // metadata only), so the lowering is order-independent -- both strict and
            // lenient IR accept it and emit the same code the pinned generator did.
            ParameterKindIr::PositionalOnly
            | ParameterKindIr::PositionalOrKeyword
            | ParameterKindIr::KeywordOnly => {}
        }
    }

    Ok(())
}

fn validate_function_annotations(
    function: &str,
    parameters: &[crate::schema::ParameterIr],
    return_type: &str,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> Result<()> {
    validate_function_parameters(function, parameters)?;
    for parameter in parameters {
        validate_external_callable_annotations(
            &format!(
                "external IR function '{function}' parameter '{}' annotation",
                parameter.name
            ),
            &parameter.annotation,
            local_annotation_types,
        )?;
    }
    validate_external_callable_annotations(
        &format!("external IR function '{function}' return annotation"),
        return_type,
        local_annotation_types,
    )
}

fn validate_property_annotations(
    property: &str,
    getter_type: &str,
    setter_type: Option<&str>,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> Result<()> {
    validate_external_callable_annotations(
        &format!("external IR property '{property}' getter annotation"),
        getter_type,
        local_annotation_types,
    )?;
    if let Some(setter_type) = setter_type {
        validate_external_callable_annotations(
            &format!("external IR property '{property}' setter annotation"),
            setter_type,
            local_annotation_types,
        )?;
    }
    Ok(())
}

const CALLABLE_FORM: &str = "expected `Callable[[...], result]` or `Callable[..., result]`";

fn validate_external_callable_annotations(
    location: &str,
    annotation: &str,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> Result<()> {
    const CALLABLE: &[u8] = b"Callable";
    let bytes = annotation.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = crate::lexical::quoted_span_end(annotation, index) {
            index = end;
            continue;
        }

        if bytes[index..].starts_with(CALLABLE) {
            let end = index + CALLABLE.len();
            // A non-ASCII byte may be part of a valid Python identifier. Treat it as
            // an identifier continuation here: falsely accepting an exotic spelling
            // preserves the established dynamic fallback, while treating the ASCII
            // suffix of `ÉCallable` as the standard `Callable` would reject valid
            // authored IR.
            let boundary = |character: u8| {
                character.is_ascii() && !(character.is_ascii_alphanumeric() || character == b'_')
            };
            if (index == 0 || boundary(bytes[index - 1]))
                && (end == bytes.len() || boundary(bytes[end]))
            {
                let mut path_start = index;
                while path_start > 0 {
                    let character = bytes[path_start - 1];
                    if character.is_ascii_alphanumeric() || matches!(character, b'_' | b'.') {
                        path_start -= 1;
                    } else {
                        break;
                    }
                }
                let path = &annotation[path_start..end];
                let mut open = end;
                while open < bytes.len() && bytes[open].is_ascii_whitespace() {
                    open += 1;
                }
                if open < bytes.len()
                    && bytes[open] == b'['
                    && is_standard_callable_path(path, local_annotation_types)
                {
                    if let Some(arguments) = callable_arguments(annotation, open) {
                        if !valid_callable_arguments(arguments) {
                            return Err(PyBindgenError::CodegenError(format!(
                                "{location} {annotation:?} has malformed Callable; {CALLABLE_FORM}"
                            )));
                        }
                    }
                }
            }
            index = end;
            continue;
        }

        index += 1;
    }
    Ok(())
}

fn is_standard_callable_path(
    path: &str,
    local_annotation_types: &crate::syntax::IrAnnotationTypes,
) -> bool {
    let path = local_annotation_types
        .get(path)
        .map_or(path, String::as_str);
    matches!(
        path,
        "Callable"
            | "builtins.Callable"
            | "collections.Callable"
            | "collections.abc.Callable"
            | "typing.Callable"
            | "typing_extensions.Callable"
    )
}

fn callable_arguments(annotation: &str, open: usize) -> Option<&str> {
    let mut depth = 0_usize;
    for (offset, character) in crate::lexical::unquoted_chars(annotation.get(open..)?) {
        let index = open + offset;
        match character {
            '[' => depth += 1,
            ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&annotation[open + 1..index]);
                }
            }
            _ => {}
        }
    }
    None
}

fn valid_callable_arguments(arguments: &str) -> bool {
    let mut arguments = split_annotation_arguments(arguments);
    if arguments
        .last()
        .is_some_and(|argument| argument.trim().is_empty())
    {
        arguments.pop();
    }
    if arguments.len() != 2 {
        return false;
    }
    let parameters = arguments[0].trim();
    let result = arguments[1].trim();
    if parameters.is_empty() || result.is_empty() || result == "..." {
        return false;
    }
    if parameters == "..." || !parameters.starts_with('[') {
        // CPython also accepts the shorthand `Callable[param, result]`.
        return true;
    }
    if !parameters.ends_with(']') {
        return false;
    }

    let parameters = parameters[1..parameters.len() - 1].trim();
    if parameters.is_empty() {
        return true;
    }
    let mut parameters = split_annotation_arguments(parameters);
    if parameters
        .last()
        .is_some_and(|parameter| parameter.trim().is_empty())
    {
        parameters.pop();
    }
    !parameters.is_empty()
        && parameters
            .iter()
            .all(|parameter| !parameter.trim().is_empty())
}

fn split_annotation_arguments(arguments: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0_usize;
    for (index, character) in crate::lexical::unquoted_chars(arguments) {
        match character {
            '[' | '(' | '{' => depth += 1,
            ']' | ')' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&arguments[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(&arguments[start..]);
    parts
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
    meter: &mut ValidationMeter<'_>,
) -> Result<()> {
    for module in modules {
        for class in &module.classes {
            meter.advance(1usize.saturating_add(class.base_classes.len()))?;
            let mut direct_bases = rustc_hash::FxHashSet::default();
            for base in &class.base_classes {
                validate_dotted_path("class base", base)?;
                if !class_paths.contains(base) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "base '{base}' of class '{}' does not resolve to a class in external IR",
                        class.name
                    )));
                }
                if !direct_bases.insert(base) {
                    return Err(PyBindgenError::CodegenError(format!(
                        "class '{}' lists duplicate direct base '{base}'; Python rejects duplicate base classes",
                        class.name
                    )));
                }
            }
        }
        validate_class_bases(&module.submodules, class_paths, meter)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Complete,
}

fn validate_inheritance(
    modules: &[crate::schema::ModuleIr],
    meter: &mut ValidationMeter<'_>,
    retain_linearizations: bool,
) -> Result<Option<RetainedC3Linearizations>> {
    fn collect(
        modules: &[crate::schema::ModuleIr],
        graph: &mut rustc_hash::FxHashMap<String, Vec<String>>,
        meter: &mut ValidationMeter<'_>,
    ) -> Result<()> {
        for module in modules {
            for class in &module.classes {
                meter.step()?;
                graph.insert(class.name.clone(), class.base_classes.clone());
            }
            collect(&module.submodules, graph, meter)?;
        }
        Ok(())
    }

    let budget = meter.budget;
    let mut graph = rustc_hash::FxHashMap::default();
    collect(modules, &mut graph, meter)?;
    let mut states = rustc_hash::FxHashMap::default();

    // Explicit DFS avoids overflowing the process stack on valid, deeply chained
    // schemas. Each frame stores the next base edge to inspect.
    //
    // Roots are visited in sorted order, not hash order: a schema containing more than one cycle
    // reports whichever cycle is reached first, and `FxHashMap` iteration follows hash values that
    // differ between 32- and 64-bit targets. Sorting makes the reported cycle, and its starting
    // node, identical on every platform.
    let mut roots = graph.keys().cloned().collect::<Vec<_>>();
    roots.sort();
    meter.checkpoint()?;
    for class in &roots {
        if states.get(class) == Some(&VisitState::Complete) {
            continue;
        }
        states.insert(class.clone(), VisitState::Visiting);
        let mut stack = vec![(class.clone(), 0_usize)];
        while let Some((node, next_base)) = stack.last_mut() {
            meter.step()?;
            let bases = graph
                .get(node)
                .map(Vec::as_slice)
                .expect("every DFS node was collected in the validated class graph");
            if let Some(base) = bases.get(*next_base) {
                *next_base += 1;
                match states.get(base) {
                    Some(VisitState::Complete) => {}
                    Some(VisitState::Visiting) => {
                        let cycle_start = stack
                            .iter()
                            .position(|(item, _)| item == base)
                            .expect("a visiting base remains on the active DFS stack");
                        let mut cycle = stack[cycle_start..]
                            .iter()
                            .map(|(item, _)| item.clone())
                            .collect::<Vec<_>>();
                        cycle.push(base.clone());
                        return Err(PyBindgenError::CodegenError(format!(
                            "external IR inheritance cycle: {}",
                            cycle.join(" -> ")
                        )));
                    }
                    None => {
                        states.insert(base.clone(), VisitState::Visiting);
                        stack.push((base.clone(), 0));
                    }
                }
            } else {
                let (node, _) = stack.pop().expect("stack is non-empty");
                states.insert(node.clone(), VisitState::Complete);
            }
        }
    }

    // Pure single inheritance is always C3-consistent. Avoid materializing every
    // ancestor closure here: a deep chain would otherwise turn linear-time validation
    // into quadratic memory before generation has even been requested.
    if graph.values().all(|bases| bases.len() <= 1) {
        return Ok(None);
    }

    // Validate Python's C3 merge after cycle detection. Acyclic multiple inheritance can
    // still be invalid (for example A(X,Y), B(Y,X), C(A,B)); CPython rejects such a class
    // definition. The C3 helper computes its own dependency-first linearization order.
    let direct_bases = graph
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let node_limit = budget
        .limit_for(ResourceKind::ModelNodes)
        .unwrap_or(usize::MAX as u128);
    let limit = usize::try_from(node_limit).unwrap_or(usize::MAX);
    let mut interruption = None;
    let mut checkpoint = || {
        let checked = budget
            .checkpoint_wall(ResourcePhase::Validation)
            .and_then(|()| budget.checkpoint_peak_rss_delta(ResourcePhase::Validation));
        match checked {
            Ok(()) => true,
            Err(error) => {
                interruption = Some(error);
                false
            }
        }
    };
    let linearizations = crate::hierarchy::c3_linearizations_with_checkpoint(
        &direct_bases,
        Some(crate::hierarchy::C3Limits {
            max_work: limit,
            max_retained_bytes: limit.saturating_mul(256),
        }),
        &mut checkpoint,
    )
    .map_err(|error| match error {
        crate::hierarchy::C3Error::Interrupted => interruption.take().unwrap_or_else(|| {
            PyBindgenError::CodegenError(
                "external IR C3 validation stopped without a checkpoint error".to_owned(),
            )
        }),
        crate::hierarchy::C3Error::WorkLimitExceeded { .. }
        | crate::hierarchy::C3Error::RetainedBytesLimitExceeded { .. } => {
            PyBindgenError::ResourceLimitExceeded(ResourceLimitExceeded {
                kind: ResourceKind::ModelNodes,
                phase: ResourcePhase::Validation,
                observed: node_limit.saturating_add(1),
                limit: node_limit,
            })
        }
        crate::hierarchy::C3Error::Inconsistent { class } => PyBindgenError::CodegenError(
            format!(
                "external IR class hierarchy for '{class}' has no consistent Python C3 method resolution order"
            ),
        ),
        crate::hierarchy::C3Error::Cycle { class, base } => PyBindgenError::CodegenError(
            format!("external IR inheritance cycle: {class} -> {base}"),
        ),
        crate::hierarchy::C3Error::DuplicateBase { class, base } => PyBindgenError::CodegenError(
            format!("external IR class '{class}' repeats base class '{base}'"),
        ),
        crate::hierarchy::C3Error::MissingBase { class, base } => PyBindgenError::CodegenError(
            format!("external IR class '{class}' refers to missing base class '{base}'"),
        ),
    })?;
    let model_nodes = linearizations
        .values()
        .try_fold(0_usize, |total, mro| total.checked_add(mro.len()))
        .ok_or_else(|| {
            PyBindgenError::CodegenError("external IR C3 model node count overflow".to_owned())
        })?;
    budget.check_whole_resource(
        ResourceKind::ModelNodes,
        ResourcePhase::Validation,
        model_nodes as u128,
    )?;
    Ok(retain_linearizations.then(|| std::sync::Arc::new(linearizations)))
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
    if path.is_empty()
        || path.contains('\0')
        || path.contains("::")
        || path.split('.').any(str::is_empty)
    {
        return Err(PyBindgenError::CodegenError(format!(
            "external IR {kind} path {path:?} must be a non-empty dotted Python path with no empty segments, NUL bytes, or Rust `::` separators"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zero_wall_tracker() -> crate::resource::BudgetTracker {
        crate::resource::BudgetTracker::new(GenerationBudget {
            max_wall_time: std::time::Duration::ZERO,
            ..GenerationBudget::default()
        })
    }

    fn module(classes: Vec<crate::schema::ClassIr>) -> crate::schema::ModuleIr {
        crate::schema::ModuleIr {
            name: "budgeted".to_owned(),
            docstring: None,
            is_package: false,
            classes,
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }
    }

    fn assert_validation_wall_time(error: PyBindgenError) {
        let PyBindgenError::ResourceLimitExceeded(error) = error else {
            panic!("expected a typed wall-time limit, got {error}");
        };
        assert_eq!(error.kind, ResourceKind::WallTime);
        assert_eq!(error.phase, ResourcePhase::Validation);
    }

    #[test]
    fn traversal_steps_check_wall_time_every_256_steps() {
        let tracker = zero_wall_tracker();
        let mut meter = ValidationMeter {
            budget: &tracker,
            nodes: 0,
            steps: 0,
        };
        for _ in 0..255 {
            meter.step().unwrap();
        }
        assert_validation_wall_time(meter.step().expect_err("step 256 must check wall time"));
    }

    #[test]
    fn batched_traversal_counts_check_on_each_crossed_multiple() {
        let tracker = zero_wall_tracker();
        let mut meter = ValidationMeter {
            budget: &tracker,
            nodes: 0,
            steps: 0,
        };
        meter.advance(255).unwrap();
        meter.advance(0).unwrap();
        assert_eq!(meter.steps, 255);
        assert_validation_wall_time(
            meter
                .advance(300)
                .expect_err("a batch crossing 256 must check wall time"),
        );
        assert_eq!(meter.steps, 555);
    }

    #[test]
    fn prelude_target_scans_are_counted_per_declaration() {
        // 16 prelude names each scan 16 classes: 272 counted units from this pass alone,
        // while every other validation pass stays below 256.
        let classes = (0..16)
            .map(|index| crate::schema::ClassIr {
                name: format!("budgeted.Class{index}"),
                base_classes: vec![],
                docstring: None,
                methods: vec![],
                properties: vec![],
            })
            .collect();
        let mut input = module(classes);
        input.prelude = (0..16).map(|index| format!("Class{index}")).collect();
        let schema = SchemaIr {
            modules: vec![input],
        };
        let tracker = zero_wall_tracker();
        let error = validate_schema_with_enum_values_and_budget(
            &schema,
            &Config::default(),
            &GenerationOptions::new(),
            &std::collections::BTreeMap::new(),
            &tracker,
        )
        .err()
        .expect("prelude scans must reach a checkpoint");
        assert_validation_wall_time(error);
    }

    #[test]
    fn root_support_scan_counts_visited_declarations() {
        let mut input = module(vec![]);
        input.functions = (0..300)
            .map(|index| crate::schema::FunctionIr {
                name: format!("budgeted.function{index}"),
                kind: crate::schema::FunctionKindIr::Function,
                params: vec![],
                return_type: "None".to_owned(),
                docstring: None,
            })
            .collect();
        let modules = vec![input];
        let annotations = crate::syntax::IrSchemaAnnotations::new(&modules);
        let tracker = zero_wall_tracker();
        let mut meter = ValidationMeter {
            budget: &tracker,
            nodes: 0,
            steps: 0,
        };
        assert_validation_wall_time(
            schema_mentions_collection(&modules, &annotations, &Config::default(), &mut meter)
                .expect_err("scanning 300 functions must reach a checkpoint"),
        );
    }

    #[test]
    fn single_inheritance_validation_checks_wall_time_without_c3() {
        let classes = (0..300)
            .map(|index| crate::schema::ClassIr {
                name: format!("budgeted.Class{index}"),
                base_classes: (index > 0)
                    .then(|| format!("budgeted.Class{}", index - 1))
                    .into_iter()
                    .collect(),
                docstring: None,
                methods: vec![],
                properties: vec![],
            })
            .collect::<Vec<_>>();
        let modules = vec![module(classes)];
        let tracker = zero_wall_tracker();
        let mut meter = ValidationMeter {
            budget: &tracker,
            nodes: 0,
            steps: 0,
        };
        assert_validation_wall_time(
            validate_inheritance(&modules, &mut meter, false)
                .expect_err("a long single-inheritance walk must reach a checkpoint"),
        );
    }

    #[test]
    fn member_validation_checks_wall_time_without_charging_model_nodes() {
        // Methods are not indexed as definitions, so only the member traversal steps can
        // reach a checkpoint here.
        let owner = crate::schema::ClassIr {
            name: "budgeted.Owner".to_owned(),
            base_classes: vec![],
            docstring: None,
            methods: (0..300)
                .map(|index| crate::schema::FunctionIr {
                    name: format!("budgeted.Owner.method{index}"),
                    kind: crate::schema::FunctionKindIr::Method {
                        method_type: crate::schema::MethodKindIr::Static,
                    },
                    params: vec![],
                    return_type: "None".to_owned(),
                    docstring: None,
                })
                .collect(),
            properties: vec![],
        };
        let schema = SchemaIr {
            modules: vec![module(vec![owner])],
        };
        let tracker = zero_wall_tracker();
        let error = validate_schema_with_enum_values_and_budget(
            &schema,
            &Config::default(),
            &GenerationOptions::new(),
            &std::collections::BTreeMap::new(),
            &tracker,
        )
        .err()
        .expect("visiting 300 methods must reach a checkpoint");
        assert_validation_wall_time(error);
    }
}
