//! Own-member emission: methods and properties, member name allocation, and
//! call-builder reservation and records.

#[cfg(test)]
use super::MEMBER_GENERATION_CALLS;
use super::{Class, ClassMemberGenerationPolicy, GeneratedMembers, InheritedMemberPlan};
use crate::annotation::AnnotationFacts;
use crate::report::DomainDiagnostic;
use crate::syntax::{
    Function, FunctionImplementation, FunctionType, Ident, ImportModeView, MethodType, Path,
    Property,
};
use crate::{Config, Result};

pub(super) struct BuilderReservationContext<'a, 'mode> {
    pub(super) cfg: &'a Config,
    pub(super) import_mode: &'a ImportModeView<'mode>,
    pub(super) struct_ident: &'a syn::Ident,
    pub(super) local_types: &'a crate::syntax::LocalTypes,
    pub(super) enum_types: &'a rustc_hash::FxHashSet<Path>,
    pub(super) all_classes: &'a rustc_hash::FxHashMap<Path, &'a Class>,
    pub(super) inherited_members: &'a InheritedMemberPlan,
    pub(super) annotations: Option<&'a AnnotationFacts>,
}

impl Class {
    /// Resolve an async fact for an emitted member from its exact path or retained
    /// live ownership evidence. External IR requires an exact bound-site fact.
    pub(crate) fn async_callable_for_member<'a>(
        member_path: &str,
        role: crate::annotation::AsyncRole,
        facts: &'a AnnotationFacts,
    ) -> Option<&'a crate::annotation::AsyncCallableFact> {
        if let Some(fact) = facts.get_async_callable(member_path, role) {
            return Some(fact);
        }
        facts
            .member_owner(member_path)
            .and_then(|owner| facts.get_async_callable(owner, role))
    }

    /// Whether any method or property of this class references a collection-protocol
    /// type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_enabled_collection(&self, cfg: &Config) -> bool {
        (cfg.generate_functions && self.methods.iter().any(Function::mentions_collection))
            || (cfg.generate_properties
                && self.properties.iter().any(Property::mentions_collection))
    }

    pub(crate) fn member_name_allocator(
        &self,
        cfg: &Config,
        import_mode: &ImportModeView<'_>,
    ) -> crate::syntax::naming::NameAllocator {
        // Get the names of all methods to avoid name clashes
        let mut scoped_function_names = if cfg.generate_functions {
            crate::syntax::naming::NameAllocator::from_python_names(
                self.methods.iter().map(|method| method.name.name()),
                crate::syntax::naming::SymbolKind::Function,
            )
        } else {
            crate::syntax::naming::NameAllocator::default()
        };
        scoped_function_names.reserve_inherent_class_methods();
        if import_mode.uses_dedup_model() {
            // The root/marker trait methods (`downcast`, `__pyo3_obj`, ...) exist only
            // on the external-IR path; reserve their names so a same-named Python
            // member is renamed instead of shadowing the generic handle/downcast API.
            scoped_function_names.reserve_root_trait_methods();
        }

        scoped_function_names
    }

    /// This class's own generated members: inherent `impl` items, trait method
    /// declarations/bodies, per-type impl bodies, and (external-IR path only) the
    /// data needed to emit one inherent forwarder per callable name, keyed by the
    /// member's Python name.
    pub(super) fn generate_members(
        &self,
        cfg: &Config,
        local_types: &crate::syntax::LocalTypes,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
        policy: ClassMemberGenerationPolicy<'_>,
    ) -> Result<GeneratedMembers> {
        let ClassMemberGenerationPolicy {
            call_builders,
            selected,
            explicit_none,
            annotations,
            async_adapters,
        } = policy;
        #[cfg(test)]
        MEMBER_GENERATION_CALLS.with(|calls| calls.set(calls.get() + 1));
        let mut scoped_function_names = self.member_name_allocator(cfg, import_mode);

        let mut struct_impl = proc_macro2::TokenStream::new();
        let mut method_defs = proc_macro2::TokenStream::new();
        let mut method_impls = proc_macro2::TokenStream::new();
        let mut inherent_signatures = Vec::new();
        let mut trait_signatures = Vec::new();
        // (name, forwarders) per own member, in declaration order. Empty on the live
        // path; on the external-IR path each entry drives an inherent forwarder that
        // takes resolution precedence over every same-named ancestor trait method.
        let mut forwarders: Vec<(String, Vec<crate::syntax::Forwarder>)> = Vec::new();
        // Methods
        if cfg.generate_functions {
            for method in &self.methods {
                let async_return_handle = async_adapters
                    && !matches!(
                        &method.typ,
                        FunctionType::Method {
                            typ: MethodType::Constructor,
                            ..
                        }
                    )
                    && annotations.is_some_and(|facts| {
                        Self::async_callable_for_member(
                            &method.name.to_py(),
                            crate::annotation::AsyncRole::Callable,
                            facts,
                        )
                        .is_some()
                    });
                let def = if let Some(selected) = selected {
                    selected.function(crate::syntax::selected::SelectedFunctionContext {
                        function: method,
                        bound_owner: Some(&self.name),
                        cfg,
                        name_allocator: &mut scoped_function_names,
                        local_types,
                        diagnostics,
                        import_mode,
                        policy: crate::syntax::selected::SelectedFunctionPolicy {
                            call_builders,
                            explicit_none,
                            annotations,
                            async_return_handle,
                        },
                    })?
                } else {
                    let observations = annotations.and_then(|facts| {
                        facts.get_selected_callable(&method.name.to_py(), method.annotation_kind())
                    });
                    let source_owner = annotations.and_then(|facts| {
                        facts
                            .callable_annotation_owner(&method.name.to_py())
                            .and_then(|owner| facts.verified_nested_annotation_owner(owner))
                    });
                    let scoped_types = annotations
                        .and_then(|facts| facts.callable_annotation_scope(&method.name.to_py()))
                        .and_then(|scope| {
                            let own_declaration = source_owner.as_ref() == Some(&self.name)
                                && scope.module().is_some_and(|scope| {
                                    local_types.has_original_lookup_for(scope)
                                });
                            if own_declaration {
                                source_owner
                                    .as_ref()
                                    .map(|owner| local_types.with_declaring_class(owner.clone()))
                            } else {
                                let scope = scope.module_or_builtins();
                                Some(match &source_owner {
                                    Some(owner) => {
                                        local_types.scoped_to_declaration(scope, owner.clone())
                                    }
                                    None => local_types.scoped_to(scope),
                                })
                            }
                        });
                    method.generate(
                        cfg,
                        &mut scoped_function_names,
                        scoped_types.as_ref().unwrap_or(local_types),
                        diagnostics,
                        import_mode,
                        crate::syntax::function::FunctionGenerationPolicy {
                            call_builders,
                            explicit_none,
                            observations,
                            signature_ordinal: None,
                            rust_name_override: None,
                            async_return_handle,
                        },
                    )?
                };
                match def {
                    FunctionImplementation::Function(impl_fn, signatures) => {
                        struct_impl.extend(impl_fn);
                        inherent_signatures.extend(signatures);
                    }
                    FunctionImplementation::Method(trait_method) => {
                        if !trait_method.forwarders.is_empty() {
                            forwarders.push((
                                method.name.name().as_py().to_owned(),
                                trait_method.forwarders,
                            ));
                        }
                        method_defs.extend(trait_method.trait_fn);
                        method_impls.extend(trait_method.impl_fn);
                        trait_signatures.extend(trait_method.signatures);
                    }
                }
            }
        }
        // Properties
        if cfg.generate_properties {
            for property in &self.properties {
                let def = if let Some(selected) = selected {
                    selected.property(
                        property,
                        &self.name,
                        cfg,
                        &mut scoped_function_names,
                        local_types,
                        crate::syntax::selected::SelectedPropertyPolicy {
                            import_mode,
                            explicit_none,
                            annotations,
                            async_adapters: async_adapters
                                && annotations.is_some_and(|facts| {
                                    facts
                                        .get_async_callable(
                                            &self
                                                .name
                                                .concat(&Path::from(property.name.name().clone()))
                                                .to_py(),
                                            crate::annotation::AsyncRole::Getter,
                                        )
                                        .is_some()
                                }),
                        },
                    )?
                } else {
                    let property_annotations =
                        crate::syntax::property::PropertyAnnotationPolicy::from_facts(
                            annotations,
                            &format!("{}.{}", self.name.to_py(), property.name.name().as_py()),
                            explicit_none,
                        )
                        .with_accessor_scopes(
                            annotations,
                            &self
                                .name
                                .concat(&Path::from(property.name.name().clone()))
                                .to_py(),
                        )
                        .with_async_getter_handle(
                            async_adapters
                                && annotations.is_some_and(|facts| {
                                    facts
                                        .get_async_callable(
                                            &self
                                                .name
                                                .concat(&Path::from(property.name.name().clone()))
                                                .to_py(),
                                            crate::annotation::AsyncRole::Getter,
                                        )
                                        .is_some()
                                }),
                        );
                    property.generate(
                        cfg,
                        &mut scoped_function_names,
                        local_types,
                        import_mode,
                        property_annotations,
                    )?
                };
                match def {
                    FunctionImplementation::Function(impl_fn, signatures) => {
                        struct_impl.extend(impl_fn);
                        inherent_signatures.extend(signatures);
                    }
                    FunctionImplementation::Method(trait_method) => {
                        if !trait_method.forwarders.is_empty() {
                            forwarders.push((
                                property.name.name().as_py().to_owned(),
                                trait_method.forwarders,
                            ));
                        }
                        method_defs.extend(trait_method.trait_fn);
                        method_impls.extend(trait_method.impl_fn);
                        trait_signatures.extend(trait_method.signatures);
                    }
                }
            }
        }
        if cfg.generate_functions {
            if let Some(facts) = annotations {
                let class_path = self.name.to_py();
                let overload_groups = facts.overload_emission_groups();
                let class_overload_groups = overload_groups.iter().filter(|group| {
                    matches!(
                        &group.owner,
                        crate::overload::CallableOwner::Class(owner) if owner == &class_path
                    )
                });
                for group in class_overload_groups {
                    if selected
                        .is_some_and(|selected| !selected.retains(&Path::from_py(&group.path)))
                    {
                        continue;
                    }
                    for overload in &group.signatures {
                        let rust_name = crate::overload::allocate_overload_name(
                            &overload.function,
                            overload.ordinal,
                            &mut scoped_function_names,
                        );
                        let generated = overload.function.generate(
                            cfg,
                            &mut scoped_function_names,
                            local_types,
                            diagnostics,
                            import_mode,
                            crate::syntax::function::FunctionGenerationPolicy {
                                call_builders,
                                explicit_none,
                                observations: Some(&overload.observations),
                                signature_ordinal: Some(overload.ordinal),
                                rust_name_override: Some(rust_name),
                                async_return_handle: false,
                            },
                        )?;
                        match generated {
                            FunctionImplementation::Function(impl_fn, signatures) => {
                                struct_impl.extend(impl_fn);
                                inherent_signatures.extend(signatures);
                            }
                            FunctionImplementation::Method(method) => {
                                let name = overload.function.name.name().as_py().to_owned();
                                if !method.forwarders.is_empty() {
                                    if let Some((_, forwarders)) =
                                        forwarders.iter_mut().find(|(member, _)| member == &name)
                                    {
                                        forwarders.extend(method.forwarders);
                                    } else {
                                        forwarders.push((name, method.forwarders));
                                    }
                                }
                                method_defs.extend(method.trait_fn);
                                method_impls.extend(method.impl_fn);
                                trait_signatures.extend(method.signatures);
                            }
                        }
                    }
                }
            }
        }
        scoped_function_names.validate_resolutions()?;

        Ok(GeneratedMembers {
            struct_impl,
            method_defs,
            method_impls,
            forwarders,
            resolved_members: scoped_function_names.resolved_members(),
            inherent_signatures,
            trait_signatures,
        })
    }

    /// Reserve the complete member name surface without lowering any annotation.
    /// Selected classes still participate in namespace validation even when their
    /// class body is omitted from the output.
    pub(super) fn validate_member_names_only(
        &self,
        cfg: &Config,
        import_mode: &ImportModeView<'_>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        annotations: Option<&AnnotationFacts>,
    ) -> Result<()> {
        let mut names = self.member_name_allocator(cfg, import_mode);
        if cfg.generate_functions {
            for method in &self.methods {
                let mut member_diagnostics = Vec::new();
                method.allocate_names(&mut names, &mut member_diagnostics, import_mode);
                diagnostics.extend(member_diagnostics);
            }
        }
        if cfg.generate_properties {
            for property in &self.properties {
                property.plan_module_names(&mut names);
            }
        }
        if cfg.generate_functions {
            if let Some(annotations) = annotations {
                let overload_groups =
                    annotations
                        .overload_emission_groups()
                        .iter()
                        .filter(|group| {
                            matches!(
                                &group.owner,
                                crate::overload::CallableOwner::Class(owner)
                                    if owner == &self.name.to_py()
                            )
                        });
                for group in overload_groups {
                    for overload in &group.signatures {
                        crate::overload::allocate_overload_name(
                            &overload.function,
                            overload.ordinal,
                            &mut names,
                        );
                    }
                }
            }
        }
        names.validate_resolutions()
    }

    /// Reserve helper types from the complete member namespace in the ordinary
    /// inherent-then-trait order, including omitted members and classes.
    pub(super) fn reserve_selected_builder_types(
        &self,
        context: BuilderReservationContext<'_, '_>,
        builder_types: &mut crate::syntax::naming::NameAllocator,
    ) -> rustc_hash::FxHashMap<(Path, Option<usize>), syn::Ident> {
        let BuilderReservationContext {
            cfg,
            import_mode,
            struct_ident,
            local_types,
            enum_types,
            all_classes,
            inherited_members,
            annotations,
        } = context;
        let mut reserved = rustc_hash::FxHashMap::default();
        if !cfg.generate_functions {
            return reserved;
        }
        let mut names = self.member_name_allocator(cfg, import_mode);
        let mut inherent = Vec::new();
        let mut trait_methods = Vec::new();
        for method in &self.methods {
            let mut ignored = Vec::new();
            let Some((_, method_ident)) =
                method.allocate_names(&mut names, &mut ignored, import_mode)
            else {
                continue;
            };
            if matches!(
                &method.typ,
                FunctionType::Method {
                    typ: MethodType::Unknown,
                    ..
                }
            ) {
                continue;
            }
            let target = match &method.typ {
                FunctionType::Method {
                    typ: MethodType::InstanceMethod | MethodType::Callable,
                    ..
                } => &mut trait_methods,
                FunctionType::Function | FunctionType::Closure | FunctionType::Method { .. } => {
                    &mut inherent
                }
            };
            target.push((&method.name, method_ident));
        }
        let class_stem = crate::syntax::call_builder::name_stem(struct_ident);
        let builder_methods = inherent.into_iter().chain(trait_methods);
        for (member, method_ident) in builder_methods {
            let stem = crate::syntax::call_builder::name_stem(&method_ident);
            reserved.insert(
                (
                    crate::syntax::selected::qualified_member(&self.name, member),
                    None,
                ),
                builder_types.allocate(&format!("{class_stem}_{stem}Call")),
            );
        }
        if cfg.generate_properties {
            for property in &self.properties {
                property.plan_module_names(&mut names);
            }
        }
        if let Some(annotations) = annotations {
            let overload_groups = annotations
                .overload_emission_groups()
                .iter()
                .filter(|group| {
                    matches!(
                        &group.owner,
                        crate::overload::CallableOwner::Class(owner)
                            if owner == &self.name.to_py()
                    )
                });
            for group in overload_groups {
                for overload in &group.signatures {
                    let method_ident = crate::overload::allocate_overload_name(
                        &overload.function,
                        overload.ordinal,
                        &mut names,
                    );
                    let stem = crate::syntax::call_builder::name_stem(&method_ident);
                    reserved.insert(
                        (
                            crate::syntax::selected::qualified_member(
                                &self.name,
                                &overload.function.name,
                            ),
                            Some(overload.ordinal),
                        ),
                        builder_types.allocate(&format!("{class_stem}_{stem}Call")),
                    );
                }
            }
        }

        // Inherited diamond forwarders consume helper types after the class's own
        // methods.  The selected surface may omit either the whole class or the
        // canonical winner member, but the ordinary allocator still reserves that
        // synthetic slot so later classes and module functions keep their planned
        // names.  Build each winner's member-name plan once; scanning an ancestor
        // again for every collision would make wide diamonds quadratic.
        if !cfg.generate_inherent_forwarders || !import_mode.uses_dedup_model() {
            return reserved;
        }
        let mut winner_idents: rustc_hash::FxHashMap<
            Path,
            rustc_hash::FxHashMap<String, syn::Ident>,
        > = rustc_hash::FxHashMap::default();
        for winner in inherited_members.winners.keys() {
            let Some(ancestor) = all_classes.get(winner) else {
                continue;
            };
            if super::methods_trait_path(winner, local_types, enum_types).is_none() {
                continue;
            }
            let mut names = ancestor.member_name_allocator(cfg, import_mode);
            let mut members = rustc_hash::FxHashMap::default();
            for method in &ancestor.methods {
                let mut ignored = Vec::new();
                let Some((_, method_ident)) =
                    method.allocate_names(&mut names, &mut ignored, import_mode)
                else {
                    continue;
                };
                if matches!(
                    &method.typ,
                    FunctionType::Method {
                        typ: MethodType::InstanceMethod | MethodType::Callable,
                        ..
                    }
                ) {
                    members.insert(method.name.name().as_py().to_owned(), method_ident);
                }
            }
            winner_idents.insert(winner.clone(), members);
        }
        for collision in &inherited_members.collisions {
            let Some(method_ident) = winner_idents
                .get(&collision.winner)
                .and_then(|members| members.get(&collision.name))
            else {
                continue;
            };
            let member = crate::syntax::selected::qualified_member(
                &collision.winner,
                &Path::from(Ident::from_py(&collision.name)),
            );
            let stem = crate::syntax::call_builder::name_stem(method_ident);
            reserved.insert(
                (member, None),
                builder_types.allocate(&format!(
                    "{}_{stem}Call",
                    crate::syntax::call_builder::name_stem(struct_ident)
                )),
            );
        }
        reserved
    }

    pub(super) fn signature_owners(&self) -> rustc_hash::FxHashMap<&str, &Path> {
        // Index once per emission pass; a linear scan for every signature would add
        // quadratic work to wide live classes. Preserve the existing first owner.
        let mut owners = rustc_hash::FxHashMap::default();
        for (name, owner) in &self.member_owners {
            owners.entry(name.as_str()).or_insert(owner);
        }
        owners
    }

    pub(super) fn emitted_signature(
        owners: &rustc_hash::FxHashMap<&str, &Path>,
        signature: std::rc::Rc<crate::syntax::common::function_definition::Signature>,
        bound_owner: &Path,
        locations: Vec<crate::syntax::common::function_definition::MemberLocation>,
    ) -> crate::syntax::common::function_definition::EmittedSignature {
        let name = signature.member.name();
        let bound_member = bound_owner.join(&name.clone().into());
        let declaring_class = owners.get(name.as_py()).copied().cloned();
        crate::syntax::common::function_definition::EmittedSignature {
            bound_member,
            rust_module: None,
            declaring_class,
            signature,
            locations,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the finalized builder observation fields"
    )]
    pub(super) fn record_builder(
        decisions: &mut Option<
            &mut Vec<crate::syntax::common::function_definition::BuilderDecision>,
        >,
        bound_member: Path,
        signature: &std::rc::Rc<crate::syntax::common::function_definition::Signature>,
        type_ident: &syn::Ident,
        entry_ident: &syn::Ident,
        rust_module_segments: Vec<String>,
        class: Option<&syn::Ident>,
        locations: Vec<crate::syntax::common::function_definition::MemberLocation>,
        setters: Vec<syn::Ident>,
        parameters: Vec<crate::syntax::call_builder::BuilderParameter>,
        dispatcher: proc_macro2::TokenStream,
    ) {
        if let Some(decisions) = decisions.as_mut() {
            decisions.push(
                crate::syntax::common::function_definition::BuilderDecision {
                    bound_member,
                    signature: signature.clone(),
                    type_ident: type_ident.clone(),
                    entry_ident: entry_ident.clone(),
                    rust_module_segments,
                    class: class.cloned(),
                    locations,
                    setters,
                    parameters,
                    dispatcher,
                },
            );
        }
    }
}
