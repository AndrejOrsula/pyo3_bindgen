//! External-IR validation and lowering seam.
//!
//! Serialized [`SchemaIr`] values stop at this module. The rest of generation consumes
//! the private [`Module`] domain model, so wire compatibility can evolve without leaking
//! serde concerns into orchestration and emission.

#[cfg(test)]
use crate::GenerationBudget;
use crate::schema::SchemaIr;
use crate::syntax::Module;
use crate::{Config, GenerationOptions, Result};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

/// Private acquisition state for incremental external-IR registration.
///
/// Registration deliberately keeps only the raw accumulated schema. A later document can add a
/// type beneath a standard-looking root and thereby change import resolution for an earlier
/// module, so validation and lowering belong to the terminal generation boundary.
#[derive(Debug, Clone)]
pub(crate) struct ExternalIrState {
    schema: SchemaIr,
    registration_count: usize,
}

impl Drop for ExternalIrState {
    fn drop(&mut self) {
        // Raw input may be much deeper than either budget or validation allows.
        // Rejection (and dropping an unused Codegen) must not recursively drop it.
        let mut pending = std::mem::take(&mut self.schema.modules);
        while let Some(mut module) = pending.pop() {
            pending.append(&mut module.submodules);
        }
    }
}

/// The one terminal validation/lowering result for an accumulated external schema.
#[derive(Debug)]
pub(crate) struct ExternalIrFinish {
    pub(crate) modules: Vec<Module>,
    pub(crate) annotations: crate::annotation::AnnotationFacts,
    pub(crate) nested_owners: crate::nested_metadata::NestedOwners,
    pub(crate) registration_count: usize,
    pub(crate) validation_lowering_passes: usize,
}

impl ExternalIrState {
    /// Merge one raw schema into the pending external graph without validation or lowering.
    pub(crate) fn register(existing: Option<Self>, incoming: SchemaIr) -> Self {
        let mut state = existing.unwrap_or_else(|| Self {
            schema: SchemaIr {
                modules: Vec::new(),
            },
            registration_count: 0,
        });
        state.schema.modules.extend(incoming.modules);
        state.registration_count += 1;
        state
    }

    pub(crate) fn pending_module_count(&self) -> usize {
        self.schema.modules.len()
    }

    pub(crate) fn registration_count(&self) -> usize {
        self.registration_count
    }

    pub(crate) fn schema(&self) -> &SchemaIr {
        &self.schema
    }

    pub(crate) fn resources(&self) -> crate::resource::StructuralResources {
        Self::schema_resources(&self.schema)
    }

    pub(crate) fn resources_with_nested(
        &self,
        nested_owners: Option<&crate::nested_metadata::NestedOwnerValidation>,
    ) -> crate::resource::StructuralResources {
        Self::schema_resources_with_nested(&self.schema, nested_owners)
    }

    pub(crate) fn schema_resources(schema: &SchemaIr) -> crate::resource::StructuralResources {
        Self::schema_resources_with_nested(schema, None)
    }

    pub(crate) fn schema_resources_with_nested(
        schema: &SchemaIr,
        nested_owners: Option<&crate::nested_metadata::NestedOwnerValidation>,
    ) -> crate::resource::StructuralResources {
        fn annotation_shape(annotation: &str) -> (usize, usize) {
            let mut nodes = 1;
            let mut depth = 1usize;
            let mut max_depth = 1;
            for character in annotation.chars() {
                match character {
                    '[' | '(' => {
                        nodes += 1;
                        depth += 1;
                        max_depth = max_depth.max(depth);
                    }
                    ']' | ')' => depth = depth.saturating_sub(1).max(1),
                    // Count width before parsing/lowering allocates type relations.
                    // This intentionally overestimates punctuation in opaque metadata.
                    ',' | ';' => nodes += 1,
                    // An unbracketed PEP-604 union adds a container plus a branch.
                    '|' => nodes += 2,
                    _ => {}
                }
            }
            (nodes, max_depth)
        }

        fn function_shape(function: &crate::schema::FunctionIr) -> (usize, usize) {
            let (return_nodes, mut max_depth) = annotation_shape(&function.return_type);
            let mut nodes = 1 + return_nodes;
            for parameter in &function.params {
                let (annotation_nodes, depth) = annotation_shape(&parameter.annotation);
                nodes += 1 + annotation_nodes;
                max_depth = max_depth.max(depth);
            }
            (nodes, max_depth)
        }

        fn property_shape(property: &crate::schema::PropertyIr) -> (usize, usize) {
            let (getter_nodes, getter_depth) = annotation_shape(&property.py_type);
            let (setter_nodes, setter_depth) = property
                .setter_type
                .as_deref()
                .map_or((0, 1), annotation_shape);
            (
                1 + getter_nodes + setter_nodes,
                getter_depth.max(setter_depth),
            )
        }

        fn add_member_resources(
            resources: &mut crate::resource::StructuralResources,
            module_depth: usize,
            shape: (usize, usize),
        ) {
            let (nodes, depth) = shape;
            resources.definitions += 1;
            resources.model_nodes += nodes;
            resources.recursion_depth = resources.recursion_depth.max(module_depth + depth);
        }

        fn inheritance_depth(classes: &HashMap<&str, &[String]>) -> usize {
            let mut depths = HashMap::<&str, usize>::default();
            for root in classes.keys().copied() {
                if depths.contains_key(root) {
                    continue;
                }
                let mut visiting = HashSet::default();
                let mut pending = vec![(root, false)];
                while let Some((name, expanded)) = pending.pop() {
                    if depths.contains_key(name) {
                        continue;
                    }
                    if expanded {
                        let depth = 1 + classes[name]
                            .iter()
                            .filter_map(|base| depths.get(base.as_str()).copied())
                            .max()
                            .unwrap_or(0);
                        depths.insert(name, depth);
                        visiting.remove(name);
                        continue;
                    }
                    if !visiting.insert(name) {
                        continue;
                    }
                    pending.push((name, true));
                    for base in classes[name].iter().rev() {
                        let base = base.as_str();
                        if classes.contains_key(base)
                            && !depths.contains_key(base)
                            && !visiting.contains(base)
                        {
                            pending.push((base, false));
                        }
                    }
                }
            }
            depths.values().copied().max().unwrap_or(1)
        }

        let mut resources = crate::resource::StructuralResources {
            recursion_depth: 1,
            model_nodes: 1,
            ..crate::resource::StructuralResources::default()
        };
        let mut classes = HashMap::default();
        let mut pending = schema
            .modules
            .iter()
            .map(|module| (module, 1usize))
            .collect::<Vec<_>>();
        while let Some((module, module_depth)) = pending.pop() {
            resources.definitions += 1 + module.type_vars.len();
            resources.model_nodes +=
                1 + module.prelude.len() + module.imports.len() + module.type_vars.len();
            // Validation precedes canonicalization, which expands every dotted module name into
            // one path segment per synthetic parent. Count that future depth without building the
            // recursive canonical tree so an over-depth raw name fails in the validation phase.
            let dotted_module_depth = module
                .name
                .chars()
                .filter(|&character| character == '.')
                .count()
                + 1;
            let canonical_module_depth = module_depth.max(dotted_module_depth);
            resources.recursion_depth = resources.recursion_depth.max(canonical_module_depth + 1);

            if let Some(nested_owners) = nested_owners {
                for class in &module.classes {
                    if !nested_owners.owners.contains_key(&class.name) {
                        continue;
                    }
                    let owner_and_class_depth = class
                        .name
                        .strip_prefix(module.name.as_str())
                        .and_then(|suffix| suffix.strip_prefix('.'))
                        .map(|suffix| suffix.split('.').count())
                        .unwrap_or_default();
                    resources.recursion_depth = resources.recursion_depth.max(
                        canonical_module_depth
                            .saturating_add(1) // companion namespace
                            .saturating_add(owner_and_class_depth),
                    );
                }
            }

            for item in &module.enums {
                let nodes = 1 + item.variants.len() + item.aliases.len();
                resources.definitions += nodes;
                resources.model_nodes += nodes;
            }
            for item in &module.classes {
                resources.definitions += 1;
                resources.model_nodes += 1 + item.base_classes.len();
                classes.insert(item.name.as_str(), item.base_classes.as_slice());
                for method in &item.methods {
                    add_member_resources(
                        &mut resources,
                        canonical_module_depth,
                        function_shape(method),
                    );
                }
                for property in &item.properties {
                    add_member_resources(
                        &mut resources,
                        canonical_module_depth,
                        property_shape(property),
                    );
                }
            }
            for function in &module.functions {
                add_member_resources(
                    &mut resources,
                    canonical_module_depth,
                    function_shape(function),
                );
            }
            for property in &module.properties {
                add_member_resources(
                    &mut resources,
                    canonical_module_depth,
                    property_shape(property),
                );
            }
            pending.extend(
                module
                    .submodules
                    .iter()
                    .map(|submodule| (submodule, module_depth + 1)),
            );
        }
        resources.recursion_depth = resources.recursion_depth.max(inheritance_depth(&classes));
        resources
    }

    /// Validate and lower the complete accumulated graph exactly once at terminal generation.
    #[cfg(test)]
    pub(crate) fn finish(self, cfg: &Config) -> Result<ExternalIrFinish> {
        self.finish_observed_fallible_with_options(
            cfg,
            false,
            &GenerationOptions::new(),
            |_| Ok(()),
        )
        .map(|(finished, ())| finished)
    }

    /// Capture validated source facts before configuration-dependent lowering can omit them.
    #[cfg(test)]
    pub(crate) fn finish_observed<T>(
        self,
        cfg: &Config,
        observe: impl FnOnce(&crate::schema_validation::ValidatedSchema<'_>) -> T,
    ) -> Result<(ExternalIrFinish, T)> {
        self.finish_observed_fallible(cfg, true, |validated| Ok(observe(validated)))
    }

    /// Reject exhausted private observation work before any configuration-dependent lowering.
    #[cfg(test)]
    pub(crate) fn finish_observed_fallible<T>(
        self,
        cfg: &Config,
        retain_ir_selection: bool,
        observe: impl FnOnce(&crate::schema_validation::ValidatedSchema<'_>) -> Result<T>,
    ) -> Result<(ExternalIrFinish, T)> {
        self.finish_observed_fallible_with_options(
            cfg,
            retain_ir_selection,
            &GenerationOptions::new(),
            observe,
        )
    }

    #[cfg(test)]
    pub(crate) fn finish_observed_fallible_with_options<T>(
        self,
        cfg: &Config,
        retain_ir_selection: bool,
        options: &GenerationOptions,
        observe: impl FnOnce(&crate::schema_validation::ValidatedSchema<'_>) -> Result<T>,
    ) -> Result<(ExternalIrFinish, T)> {
        self.finish_observed_fallible_with_metadata(
            cfg,
            retain_ir_selection,
            options,
            None,
            &std::collections::BTreeMap::new(),
            observe,
        )
    }

    #[cfg(test)]
    pub(crate) fn finish_observed_fallible_with_metadata<T>(
        self,
        cfg: &Config,
        retain_ir_selection: bool,
        options: &GenerationOptions,
        async_metadata: Option<&crate::async_metadata::AsyncMetadata>,
        enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
        observe: impl FnOnce(&crate::schema_validation::ValidatedSchema<'_>) -> Result<T>,
    ) -> Result<(ExternalIrFinish, T)> {
        self.finish_observed_fallible_with_metadata_and_budget(
            cfg,
            retain_ir_selection,
            options,
            async_metadata,
            enum_values,
            &crate::resource::BudgetTracker::new(GenerationBudget::default()),
            observe,
        )
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn finish_observed_fallible_with_metadata_and_budget<T>(
        self,
        cfg: &Config,
        retain_ir_selection: bool,
        options: &GenerationOptions,
        async_metadata: Option<&crate::async_metadata::AsyncMetadata>,
        enum_values: &std::collections::BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
        budget: &crate::resource::BudgetTracker,
        observe: impl FnOnce(&crate::schema_validation::ValidatedSchema<'_>) -> Result<T>,
    ) -> Result<(ExternalIrFinish, T)> {
        fn collect_scopes(
            modules: &[crate::schema::ModuleIr],
            scopes: &mut HashMap<(String, crate::async_metadata::AsyncRole), String>,
        ) {
            for module in modules {
                for function in &module.functions {
                    scopes.insert(
                        (
                            if function.name.contains('.') {
                                function.name.clone()
                            } else {
                                format!("{}.{}", module.name, function.name)
                            },
                            crate::async_metadata::AsyncRole::Callable,
                        ),
                        module.name.clone(),
                    );
                }
                for property in &module.properties {
                    scopes.insert(
                        (
                            if property.name.contains('.') {
                                property.name.clone()
                            } else {
                                format!("{}.{}", module.name, property.name)
                            },
                            crate::async_metadata::AsyncRole::Getter,
                        ),
                        module.name.clone(),
                    );
                }
                for class in &module.classes {
                    for method in &class.methods {
                        scopes.insert(
                            (
                                if method.name.contains('.') {
                                    method.name.clone()
                                } else {
                                    format!("{}.{}", class.name, method.name)
                                },
                                crate::async_metadata::AsyncRole::Callable,
                            ),
                            module.name.clone(),
                        );
                    }
                    for property in &class.properties {
                        scopes.insert(
                            (
                                if property.name.contains('.') {
                                    property.name.clone()
                                } else {
                                    format!("{}.{}", class.name, property.name)
                                },
                                crate::async_metadata::AsyncRole::Getter,
                            ),
                            module.name.clone(),
                        );
                    }
                }
                collect_scopes(&module.submodules, scopes);
            }
        }

        let validated =
            crate::schema_validation::validate_schema_with_enum_values_and_budget_and_nested_selection(
                &self.schema,
                cfg,
                options,
                enum_values,
                budget,
                retain_ir_selection,
            )?;
        let observed = observe(&validated)?;
        let (schema, nested_owners) = validated.into_schema_and_nested_owners();

        // Prepared once for the whole schema: the mappings it holds are schema-wide, and
        // rebuilding them per module made lowering quadratic in module count.
        let schema_annotations = crate::syntax::IrSchemaAnnotations::new(&schema.modules);
        let mut annotations = crate::annotation::AnnotationFacts::default();
        annotations.retain_ir_selection = retain_ir_selection;
        annotations.set_typed_numpy_normalization(cfg!(feature = "numpy") && options.typed_numpy());
        annotations.set_literal_union_normalization(options.literal_unions());
        annotations.set_async_normalization(options.async_adapters());
        annotations.set_enum_alias_identity(options.enum_alias_identity());
        if options.async_adapters() {
            if let Some(async_metadata) = async_metadata {
                let mut module_scopes = HashMap::default();
                collect_scopes(&self.schema.modules, &mut module_scopes);
                for record in &async_metadata.callables {
                    let role = match record.role {
                        crate::async_metadata::AsyncRole::Callable => {
                            crate::annotation::AsyncRole::Callable
                        }
                        crate::async_metadata::AsyncRole::Getter => {
                            crate::annotation::AsyncRole::Getter
                        }
                    };
                    annotations.record_async_callable(crate::annotation::AsyncCallableFact {
                        source_path: record.path.clone(),
                        source_module: module_scopes
                            .get(&(record.path.clone(), record.role))
                            .cloned()
                            .unwrap_or_else(|| {
                                record.path.rsplit_once('.').map_or_else(
                                    || record.path.clone(),
                                    |(module, _)| module.to_owned(),
                                )
                            }),
                        role,
                        awaited_type: crate::planning::Type::Unknown,
                        observation: record.awaited_return.as_ref().map_or(
                            crate::annotation::AnnotationObservation::Absent,
                            |spelling| crate::annotation::AnnotationObservation::Declared {
                                form: crate::annotation::AnnotationForm::Text,
                                spelling: Some(spelling.clone()),
                                typed_numpy_spelling: None,
                                literal_union_spelling: None,
                                literal_union_fallback: None,
                                outcome: crate::annotation::AnnotationOutcome::Parsed,
                                parse_facts: crate::annotation::ParseFacts::default(),
                            },
                        ),
                        source_spelling: record.awaited_return.clone(),
                    });
                }
            }
        }
        let modules = schema
            .modules
            .iter()
            .map(|module_ir| {
                Module::from_ir_in_schema(cfg, module_ir, &schema_annotations, &mut annotations)
            })
            .collect::<Result<Vec<_>>>()?;

        Ok((
            ExternalIrFinish {
                modules,
                annotations,
                nested_owners,
                registration_count: self.registration_count,
                validation_lowering_passes: 1,
            },
            observed,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str) -> crate::schema::ModuleIr {
        crate::schema::ModuleIr {
            name: name.to_owned(),
            docstring: None,
            is_package: false,
            classes: vec![],
            enums: vec![],
            functions: vec![],
            properties: vec![],
            submodules: vec![],
            prelude: vec![],
            imports: vec![],
            type_vars: vec![],
        }
    }

    #[test]
    fn raw_registrations_finish_with_one_validation_and_lowering_pass() {
        let state = ExternalIrState::register(
            None,
            SchemaIr {
                modules: vec![module("first")],
            },
        );
        let state = ExternalIrState::register(
            Some(state),
            SchemaIr {
                modules: vec![module("second")],
            },
        );

        assert_eq!(state.registration_count(), 2);
        assert_eq!(state.pending_module_count(), 2);

        let finish = state
            .finish(&Config::default())
            .expect("the accumulated schema must finish");
        assert_eq!(finish.registration_count, 2);
        assert_eq!(finish.validation_lowering_passes, 1);
        assert_eq!(finish.modules.len(), 2);
    }
}
