//! Ordered, fallible preparation of class render inputs.

use super::super::{
    BuilderNames, Class, ClassMemberGenerationPolicy, GeneratedMembers, InheritedMemberCollision,
    InheritedMemberPlan, PY_TYPE_MARKER_NAME, ROOT_TRAIT_NAME, ValidatedAncestorForwarders,
    methods_trait_path, newtype_path,
};
use super::{DeduplicatedModel, PreparedClass, PreparedModel};
use crate::annotation::AnnotationFacts;
use crate::planning::PathQualification;
use crate::report::{self, DomainDiagnostic};
use crate::syntax::call_builder::{self, BuilderObservation, BuilderParts, CallShape};
use crate::syntax::common::function_definition::{
    BuilderDecision, EmittedSignature, MemberLocation, Signature,
};
use crate::syntax::naming::{self, NameAllocator, SymbolKind};
use crate::syntax::{Forwarder, Ident, ImportModeView, LocalTypes, Path, SelectedMembers, module};
use crate::utils::text;
use crate::{Config, PyBindgenError, Result};
use std::cell::RefCell;
use std::rc::Rc;

type ReservedBuilderTypes = rustc_hash::FxHashMap<(Path, Option<usize>), syn::Ident>;

/// Inputs and accumulated builder output shared by the ordered preparation stages.
struct Preparation<'a, 'mode> {
    class: &'a Class,
    cfg: &'a Config,
    local_types: &'a LocalTypes,
    enum_types: &'a rustc_hash::FxHashSet<Path>,
    diagnostics: &'a mut Vec<DomainDiagnostic>,
    import_mode: &'a ImportModeView<'mode>,
    all_classes: &'a rustc_hash::FxHashMap<Path, &'a Class>,
    inherited_members: &'a InheritedMemberPlan,
    signatures: &'a mut Vec<EmittedSignature>,
    builder_types: Option<&'a RefCell<NameAllocator>>,
    builder_names: Option<&'a BuilderNames>,
    selected: Option<&'a SelectedMembers>,
    builder_decisions: Option<&'a mut Vec<BuilderDecision>>,
    explicit_none: bool,
    annotations: Option<&'a AnnotationFacts>,
    async_adapters: bool,
    builder_definitions: proc_macro2::TokenStream,
    builders: Vec<syn::Ident>,
}

/// Names and reservations resolved once for this class's call builders.
struct BuilderContext<'a> {
    struct_ident: &'a syn::Ident,
    trait_ident: &'a syn::Ident,
    builder_types: &'a RefCell<NameAllocator>,
    builder_names: &'a BuilderNames,
    selected_builder_types: Option<ReservedBuilderTypes>,
}

impl Class {
    #[expect(clippy::too_many_arguments)]
    pub(super) fn prepare(
        &self,
        cfg: &Config,
        local_types: &LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
        all_classes: &rustc_hash::FxHashMap<Path, &Self>,
        inherited_members: &InheritedMemberPlan,
        signatures: &mut Vec<EmittedSignature>,
        builder_types: Option<&RefCell<NameAllocator>>,
        builder_names: Option<&BuilderNames>,
        selected: Option<&SelectedMembers>,
        builder_decisions: Option<&mut Vec<BuilderDecision>>,
        explicit_none: bool,
        annotations: Option<&AnnotationFacts>,
        async_adapters: bool,
    ) -> Result<Option<PreparedClass>> {
        let signature_start = signatures.len();
        let nested_types = self.nested_rust_segments.as_ref().map_or_else(
            || local_types.clone(),
            |segments| local_types.in_nested_module(segments.len().saturating_sub(1), &self.name),
        );
        let local_types = &nested_types;
        let builder_definitions = proc_macro2::TokenStream::new();
        let builders = Vec::new();

        // Adaptive live path: an isolated class -- one that neither has an in-scope
        // ancestor nor is one -- gains nothing from the deduplicated object model, so it
        // emits with the flat model instead and avoids that model's per-class overhead
        // (root/marker impls, inherent forwarders, supertrait indirection). Participants
        // and the external-IR path keep the deduplicated model. Both live model choices use
        // the same pre-resolved prefixes, so this only changes emitted object-model tokens.
        let flat_mode = import_mode.with_flat_live_model();
        let import_mode = if self.uses_dedup_model(import_mode) {
            import_mode
        } else {
            &flat_mode
        };

        Preparation {
            class: self,
            cfg,
            local_types,
            enum_types,
            diagnostics,
            import_mode,
            all_classes,
            inherited_members,
            signatures,
            builder_types,
            builder_names,
            selected,
            builder_decisions,
            explicit_none,
            annotations,
            async_adapters,
            builder_definitions,
            builders,
        }
        .finish(signature_start)
    }
}

impl<'a> Preparation<'a, '_> {
    fn finish(mut self, signature_start: usize) -> Result<Option<PreparedClass>> {
        let class = self.class;
        let cfg = self.cfg;
        let local_types = self.local_types;
        let import_mode = self.import_mode;
        let builder_types = self.builder_types;
        let selected = self.selected;
        let explicit_none = self.explicit_none;
        let annotations = self.annotations;
        let async_adapters = self.async_adapters;
        let docs = class_docs(class, cfg);

        let Some(struct_ident) = self.prepare_struct_ident() else {
            return Ok(None);
        };
        if self.prune_unselected(&struct_ident)? {
            return Ok(None);
        }
        let object_name = class.name.to_py();
        let object_import = import_mode.resolve(&class.name)?;
        let python_location = python_location(class, &object_name);

        let diagnostics = &mut *self.diagnostics;
        let mut members = class.generate_members(
            cfg,
            local_types,
            diagnostics,
            import_mode,
            ClassMemberGenerationPolicy {
                call_builders: builder_types.is_some(),
                selected,
                explicit_none,
                annotations,
                async_adapters,
            },
        )?;

        let trait_ident: syn::Ident =
            Ident::from_py(&format!("{struct_ident}Methods")).try_into()?;
        let validated = self.validate_forwarders()?;
        self.prepare_builders(&struct_ident, &trait_ident, &mut members, &validated)?;
        let GeneratedMembers {
            struct_impl,
            method_defs,
            method_impls,
            forwarders: member_forwarders,
            resolved_members: member_resolved_members,
            inherent_signatures,
            trait_signatures,
        } = members;
        self.record_signatures(
            &struct_ident,
            &trait_ident,
            inherent_signatures,
            trait_signatures,
        );
        let model = self.prepare_model(
            &struct_ident,
            &trait_ident,
            &member_forwarders,
            &member_resolved_members,
            &validated,
            &python_location,
        )?;
        self.qualify_nested_signatures(signature_start);
        Ok(Some(PreparedClass {
            docs,
            struct_ident,
            object_import,
            object_name,
            builder_definitions: self.builder_definitions,
            struct_impl,
            method_defs,
            method_impls,
            trait_ident,
            builders: self.builders,
            model,
        }))
    }

    fn prepare_struct_ident(&mut self) -> Option<syn::Ident> {
        let class = self.class;
        let diagnostics = &mut *self.diagnostics;
        // Generate the struct
        //
        // The struct identifier is derived through the SHARED `sanitized_struct_ident`
        // transform, the same one every cross-reference site uses, so the definition and its
        // references (`<Base>Methods` supertraits, ancestor upcasts) stay in lock-step for a
        // class whose Python name requires sanitization (`Self` -> `s_Self`).
        let name = class.name.name();
        let nested_class = class.nested_rust_segments.is_some();
        let struct_ident: syn::Ident = if let Some(ident) = module::class_rust_ident(class) {
            if !nested_class && TryInto::<syn::Ident>::try_into(name).is_err() {
                report::warn(
                    diagnostics,
                    "class_invalid_ident_renamed",
                    class.name.to_py(),
                    format!(
                        "Struct '{}' is an invalid Rust ident for a struct name. Renamed to '{ident}'.",
                        class.name,
                    ),
                );
            }
            ident
        } else {
            report::warn(
                diagnostics,
                "class_invalid_ident_skipped",
                class.name.to_py(),
                format!(
                    "Struct '{}' is an invalid Rust ident for a struct name. Renaming failed. Bindings will not be generated.",
                    class.name
                ),
            );
            return None;
        };

        Some(struct_ident)
    }

    fn prune_unselected(&mut self, struct_ident: &syn::Ident) -> Result<bool> {
        let class = self.class;
        let cfg = self.cfg;
        let local_types = self.local_types;
        let enum_types = self.enum_types;
        let diagnostics = &mut *self.diagnostics;
        let import_mode = self.import_mode;
        let all_classes = self.all_classes;
        let inherited_members = self.inherited_members;
        let builder_types = self.builder_types;
        let builder_names = self.builder_names;
        let selected = self.selected;
        let annotations = self.annotations;
        if let Some(selected) = selected {
            if !selected.retains(&class.name) {
                class.validate_member_names_only(cfg, import_mode, diagnostics, annotations)?;
                if builder_names.is_some() {
                    if let Some(builder_types) = builder_types {
                        let mut builder_types = builder_types.borrow_mut();
                        class.reserve_selected_builder_types(
                            super::super::members::BuilderReservationContext {
                                cfg,
                                import_mode,
                                struct_ident,
                                local_types,
                                enum_types,
                                all_classes,
                                inherited_members,
                                annotations,
                            },
                            &mut builder_types,
                        );
                    }
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn validate_forwarders(&self) -> Result<ValidatedAncestorForwarders> {
        let class = self.class;
        let cfg = self.cfg;
        let local_types = self.local_types;
        let enum_types = self.enum_types;
        let import_mode = self.import_mode;
        let all_classes = self.all_classes;
        let inherited_members = self.inherited_members;
        let builder_types = self.builder_types;
        let selected = self.selected;
        let explicit_none = self.explicit_none;
        let annotations = self.annotations;
        Ok(if import_mode.uses_dedup_model() {
            class.validate_forwarder_ident_collisions(
                local_types,
                enum_types,
                all_classes,
                cfg,
                import_mode,
                inherited_members,
                ClassMemberGenerationPolicy {
                    call_builders: builder_types.is_some(),
                    selected,
                    explicit_none,
                    annotations,
                    async_adapters: false,
                },
            )?
        } else {
            ValidatedAncestorForwarders::default()
        })
    }

    fn prepare_builders(
        &mut self,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
        members: &mut GeneratedMembers,
        validated: &ValidatedAncestorForwarders,
    ) -> Result<()> {
        let class = self.class;
        let cfg = self.cfg;
        let local_types = self.local_types;
        let enum_types = self.enum_types;
        let import_mode = self.import_mode;
        let all_classes = self.all_classes;
        let inherited_members = self.inherited_members;
        let builder_types = self.builder_types;
        let builder_names = self.builder_names;
        let selected = self.selected;
        let annotations = self.annotations;
        if let (Some(builder_types), Some(builder_names)) = (builder_types, builder_names) {
            let selected_builder_types = selected.is_some().then(|| {
                let mut names = builder_types.borrow_mut();
                class.reserve_selected_builder_types(
                    super::super::members::BuilderReservationContext {
                        cfg,
                        import_mode,
                        struct_ident,
                        local_types,
                        enum_types,
                        all_classes,
                        inherited_members,
                        annotations,
                    },
                    &mut names,
                )
            });
            let context = BuilderContext {
                struct_ident,
                trait_ident,
                builder_types,
                builder_names,
                selected_builder_types,
            };
            let ordered_signatures = members
                .inherent_signatures
                .iter()
                .map(|signature| (false, signature))
                .chain(
                    members
                        .trait_signatures
                        .iter()
                        .map(|signature| (true, signature)),
                );
            // Builder emission only changes the token fields, preserving signature order.
            let GeneratedMembers {
                struct_impl,
                method_defs,
                method_impls,
                ..
            } = members;
            for (is_trait, signature) in ordered_signatures {
                self.prepare_member_builder(
                    &context,
                    is_trait,
                    signature,
                    struct_impl,
                    method_defs,
                    method_impls,
                )?;
            }
            if import_mode.uses_dedup_model() && cfg.generate_inherent_forwarders {
                self.prepare_inherited_builders(&context, validated, members)?;
            }
        }
        Ok(())
    }

    /// Records the decision for one member's call builder when decisions are collected.
    fn record_member_builder(
        &mut self,
        context: &BuilderContext<'_>,
        is_trait: bool,
        signature: &Rc<Signature>,
        builder: &syn::Ident,
        entry: &syn::Ident,
        setters: Vec<syn::Ident>,
    ) {
        let (Some(_), Some(shape)) = (&self.builder_decisions, &signature.call_builder) else {
            return;
        };
        let class = self.class;
        let struct_ident = context.struct_ident;
        let builder_locations = self.builder_locations(is_trait, struct_ident, context.trait_ident);
        Class::record_builder(
            &mut self.builder_decisions,
            class
                .name
                .join(&Path::from(signature.member.name().clone())),
            signature,
            builder,
            entry,
            class
                .nested_rust_segments
                .as_ref()
                .map(|segments| segments[..segments.len().saturating_sub(1)].to_vec())
                .unwrap_or_default(),
            Some(struct_ident),
            builder_locations,
            setters,
            shape.builder_parameters(),
            shape.dispatcher.clone(),
        );
    }

    fn prepare_member_builder(
        &mut self,
        context: &BuilderContext<'_>,
        is_trait: bool,
        signature: &Rc<Signature>,
        struct_impl: &mut proc_macro2::TokenStream,
        method_defs: &mut proc_macro2::TokenStream,
        method_impls: &mut proc_macro2::TokenStream,
    ) -> Result<()> {
        let struct_ident = context.struct_ident;
        let trait_ident = context.trait_ident;
        let builder_names = context.builder_names;
        let cfg = self.cfg;
        let import_mode = self.import_mode;
        let Some(shape) = &signature.call_builder else {
            return Ok(());
        };
        let builder_location_count = self.builder_location_count(is_trait);
        self.charge_builder_observations(shape, builder_location_count)?;
        let stem = call_builder::name_stem(&signature.ident);
        let entry = builder_names.entry(signature)?;
        let builder = member_builder_type(context, signature, &stem)?;
        let BuilderParts {
            definition,
            declaration,
            body,
            params,
            args,
            result,
            setters,
        } = shape.emit(
            signature,
            &builder,
            entry,
            Some(struct_ident),
            self.builder_observation(),
        )?;
        self.record_member_builder(context, is_trait, signature, &builder, entry, setters);
        self.builders.push(builder.clone());
        self.builder_definitions.extend(definition);
        if !is_trait {
            struct_impl.extend(quote::quote! { pub #declaration { #body } });
        } else if import_mode.uses_dedup_model() {
            method_defs.extend(quote::quote! { #declaration { #body } });
            if cfg.generate_inherent_forwarders {
                struct_impl.extend(quote::quote! {
                        pub fn #entry<'py>(&self, py: ::pyo3::Python<'py>, #params) -> ::pyo3::PyResult<#result> {
                            <Self as #trait_ident>::#entry(self, py, #args)
                        }
                    });
            }
        } else {
            method_defs.extend(quote::quote! { #declaration; });
            method_impls.extend(quote::quote! { #declaration { #body } });
        }
        Ok(())
    }

    fn builder_location_count(&self, is_trait: bool) -> usize {
        let cfg = self.cfg;
        let import_mode = self.import_mode;
        if !is_trait {
            1
        } else if import_mode.uses_dedup_model() {
            1 + usize::from(cfg.generate_inherent_forwarders)
        } else {
            2
        }
    }

    fn builder_locations(
        &self,
        is_trait: bool,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
    ) -> Vec<MemberLocation> {
        let cfg = self.cfg;
        let import_mode = self.import_mode;
        if !is_trait {
            vec![MemberLocation::Inherent {
                class: struct_ident.clone(),
                delegate: None,
            }]
        } else if import_mode.uses_dedup_model() {
            let mut locations = vec![MemberLocation::Trait(trait_ident.clone())];
            if cfg.generate_inherent_forwarders {
                locations.push(MemberLocation::Inherent {
                    class: struct_ident.clone(),
                    delegate: Some(quote::quote!(#trait_ident)),
                });
            }
            locations
        } else {
            vec![
                MemberLocation::Trait(trait_ident.clone()),
                MemberLocation::TraitImplementation {
                    class: struct_ident.clone(),
                    trait_ident: trait_ident.clone(),
                },
            ]
        }
    }

    fn charge_builder_observations(&self, shape: &CallShape, location_count: usize) -> Result<()> {
        if self.builder_decisions.is_some() {
            if let Some(selected) = self.selected {
                selected.charge(shape.builder_observation_nodes(location_count))?;
            }
        }
        Ok(())
    }

    fn builder_observation(&self) -> BuilderObservation {
        if self.builder_decisions.is_some() {
            BuilderObservation::RecordManifestObservations
        } else {
            BuilderObservation::CodeOnly
        }
    }

    fn prepare_inherited_builders(
        &mut self,
        context: &BuilderContext<'_>,
        validated: &ValidatedAncestorForwarders,
        members: &mut GeneratedMembers,
    ) -> Result<()> {
        let class = self.class;
        let inherited_members = self.inherited_members;
        let selected = self.selected;
        let winner_members: rustc_hash::FxHashMap<_, _> = validated
            .members
            .iter()
            .flat_map(|(owner, members)| {
                members
                    .iter()
                    .map(move |(name, forwarders)| ((owner, name.as_str()), forwarders))
            })
            .collect();
        for collision in &inherited_members.collisions {
            if selected.is_some_and(|selected| {
                !selected.retains(
                    &class
                        .name
                        .join(&Path::from(Ident::from_py(&collision.name))),
                )
            }) {
                continue;
            }
            let Some(forwarders) =
                winner_members.get(&(&collision.winner, collision.name.as_str()))
            else {
                // Ordinary forwarder emission owns unresolved-winner diagnostics.
                continue;
            };
            for forwarder in *forwarders {
                self.prepare_inherited_builder(context, collision, forwarder, members)?;
            }
        }
        Ok(())
    }

    fn prepare_inherited_builder(
        &mut self,
        context: &BuilderContext<'_>,
        collision: &InheritedMemberCollision,
        forwarder: &Forwarder,
        members: &mut GeneratedMembers,
    ) -> Result<()> {
        let struct_ident = context.struct_ident;
        let builder_types = context.builder_types;
        let builder_names = context.builder_names;
        let selected_builder_types = context.selected_builder_types.as_ref();
        let class = self.class;
        let signature = &forwarder.signature;
        let Some(shape) = &signature.call_builder else {
            return Ok(());
        };
        self.charge_builder_observations(shape, 1)?;
        let entry = builder_names.entry(signature)?;
        let stem = call_builder::name_stem(&signature.ident);
        let builder = if let Some(reserved) = selected_builder_types {
            reserved
                .get(&(signature.member.clone(), signature.signature_ordinal))
                .cloned()
                .or_else(|| reserved.get(&(signature.member.clone(), None)).cloned())
                .ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "selected inherited class builder has no full name reservation for '{}'",
                        signature.member
                    ))
                })?
        } else {
            builder_types.borrow_mut().allocate(&format!(
                "{}_{stem}Call",
                call_builder::name_stem(struct_ident)
            ))
        };
        let mut shape = shape.clone();
        // This entry is concrete, unlike the ancestor's trait default.
        shape.dispatcher = quote::quote!(self.obj.bind(py));
        let BuilderParts {
            definition,
            declaration,
            body,
            setters,
            ..
        } = shape.emit(
            signature,
            &builder,
            entry,
            Some(struct_ident),
            self.builder_observation(),
        )?;
        if self.builder_decisions.is_some() {
            Class::record_builder(
                &mut self.builder_decisions,
                collision
                    .winner
                    .join(&Path::from(signature.member.name().clone())),
                signature,
                &builder,
                entry,
                class
                    .nested_rust_segments
                    .as_ref()
                    .map(|segments| segments[..segments.len().saturating_sub(1)].to_vec())
                    .unwrap_or_default(),
                Some(struct_ident),
                vec![MemberLocation::Inherent {
                    class: struct_ident.clone(),
                    delegate: None,
                }],
                setters,
                shape.builder_parameters(),
                shape.dispatcher,
            );
        }
        self.builders.push(builder.clone());
        self.builder_definitions.extend(definition);
        members
            .struct_impl
            .extend(quote::quote!(pub #declaration { #body }));
        Ok(())
    }

    fn record_signatures(
        &mut self,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
        inherent_signatures: Vec<Rc<Signature>>,
        trait_signatures: Vec<Rc<Signature>>,
    ) {
        let class = self.class;
        let import_mode = self.import_mode;
        let signatures = &mut *self.signatures;
        let signature_owners = class.signature_owners();
        signatures.extend(inherent_signatures.into_iter().map(|signature| {
            Class::emitted_signature(
                &signature_owners,
                signature,
                &class.name,
                vec![MemberLocation::Inherent {
                    class: struct_ident.clone(),
                    delegate: None,
                }],
            )
        }));
        signatures.extend(trait_signatures.into_iter().map(|signature| {
            let mut locations = vec![MemberLocation::Trait(trait_ident.clone())];
            if !import_mode.uses_dedup_model() {
                locations.push(MemberLocation::TraitImplementation {
                    class: struct_ident.clone(),
                    trait_ident: trait_ident.clone(),
                });
            }
            Class::emitted_signature(&signature_owners, signature, &class.name, locations)
        }));
    }

    fn prepare_model(
        &mut self,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
        member_forwarders: &[(String, Vec<Forwarder>)],
        member_resolved_members: &[(String, String)],
        validated: &ValidatedAncestorForwarders,
        python_location: &(String, String),
    ) -> Result<PreparedModel> {
        let class = self.class;
        let cfg = self.cfg;
        let local_types = self.local_types;
        let enum_types = self.enum_types;
        let import_mode = self.import_mode;
        let inherited_members = self.inherited_members;
        let selected = self.selected;
        if import_mode.uses_dedup_model() {
            // External-IR path: emit a supertrait hierarchy so a descendant newtype
            // inherits its ancestors' methods/properties. This type's OWN members are
            // carried as default-bodied methods (emitted by `Function::generate` /
            // `Property::generate` in this mode), reaching the Python handle
            // generically via the synthetic root trait's `__pyo3_obj()` accessor.
            // Every ancestor (the full transitive chain) plus the root receive an
            // impl satisfying its supertrait bound; those impls are UNCONDITIONALLY
            // empty (`method_impls` is empty in this mode).
            //
            // Ambiguity between same-named members declared on more than one in-scope
            // `*Methods` trait (E0034) is NOT resolved at the trait layer. Instead the
            // newtype carries an INHERENT forwarder per callable name (built below): an
            // inherent method takes resolution precedence over every same-named trait
            // method for a concrete receiver, so a call binds to exactly one item no
            // matter which ancestor traits the caller imports. Each forwarder delegates
            // through UFCS (`<Self as SomeMethods>::name(...)`) and never names
            // `__pyo3_obj`, so it stays sound in a concrete impl.

            let (root_trait_path, marker_trait_path) = self.model_trait_paths()?;
            let nested_marker = class
                .nested_rust_segments
                .is_some()
                .then(|| (python_location.0.clone(), python_location.1.clone()));

            let supertraits = self.prepare_supertraits();

            // Per-ancestor impls for the full transitive chain, satisfying each
            // ancestor `*Methods` supertrait bound. These are unconditionally empty:
            // every callable name is served by the inherent forwarders below, so no
            // trait method is overridden here.
            let ancestor_traits = class
                .base_classes
                .iter()
                .filter_map(|base| methods_trait_path(base, local_types, enum_types))
                .collect::<Vec<_>>();

            // Inherent forwarders. Emitting one `pub fn` per callable name on the
            // newtype makes that name resolve to a single inherent item regardless of
            // how many ancestor `*Methods` traits are in scope at the call site. Gated
            // by `generate_inherent_forwarders` (default on): when disabled, the whole
            // inherent `impl` block is omitted and members are reached only through the
            // `*Methods` traits -- a large size reduction for wide hierarchies. Leaving
            // the block (empty or not) unchanged when enabled keeps the default output
            // byte-identical.
            let diagnostics = &mut *self.diagnostics;
            let signatures = &mut *self.signatures;
            let inherent_forwarders = if cfg.generate_inherent_forwarders {
                Some(class.inherent_forwarders(
                    struct_ident,
                    trait_ident,
                    member_forwarders,
                    member_resolved_members,
                    local_types,
                    enum_types,
                    inherited_members,
                    validated,
                    selected,
                    diagnostics,
                    signatures,
                )?)
            } else {
                // Inherent forwarders suppressed (`--no-inherent-forwarders` mode):
                // the whole inherent `impl` block is omitted, so a name inherited from two
                // or more ancestors has no inherent method to disambiguate it and stays
                // ambiguous (E0034) for a consumer importing more than one ancestor
                // `*Methods` trait. Run a detection-only pass that warns per such name.
                // Byte-neutral by construction: it emits no tokens (the branch's value is
                // the empty stream below), only appends diagnostics.
                class.detect_ambiguous_without_forwarders(inherited_members, selected, diagnostics);
                None
            };

            // Upcast targets: every ancestor newtype in the full closure, resolved
            // via `local_types`, the same source of truth as the supertrait chain.
            let upcasts = class
                .base_classes
                .iter()
                .filter_map(|base| newtype_path(base, local_types, enum_types))
                .collect();
            Ok(PreparedModel::Deduplicated(Box::new(DeduplicatedModel {
                supertraits,
                root_trait_path,
                marker_trait_path,
                nested_marker,
                ancestor_traits,
                inherent_forwarders,
                upcasts,
            })))
        } else {
            Ok(PreparedModel::Flat)
        }
    }

    fn model_trait_paths(&self) -> Result<(syn::Path, syn::Path)> {
        let class = self.class;
        // Module-relative paths to the synthetic universal base and marker traits.
        // Nested wrappers are emitted below their real Python module in the
        // companion namespace, so use that actual Rust module path rather than
        // the canonical Python class owner path.
        let emitted_module_path = class
            .nested_rust_segments
            .as_ref()
            .and_then(|segments| {
                let module_name = class.nested_python_module.as_deref()?;
                let mut module_path =
                    naming::rust_path(&Path::from_py(module_name), SymbolKind::Module)?;
                let rust_modules = segments[..segments.len().saturating_sub(1)]
                    .iter()
                    .map(|segment| Ident::from_rs(segment))
                    .collect::<Vec<_>>();
                module_path = module_path.concat(&Path::from(rust_modules.as_slice()));
                Some(module_path)
            })
            .or_else(|| class.name.parent());
        let emitted_module_path = emitted_module_path.unwrap_or_default();
        let root_trait_path: syn::Path = {
            let relative = emitted_module_path
                .relative_to(&Path::from_rs(ROOT_TRAIT_NAME), PathQualification::Minimal);
            (&relative).try_into()?
        };
        // Module-relative path to the generic type-marker trait.
        let marker_trait_path: syn::Path = {
            let relative = emitted_module_path.relative_to(
                &Path::from_rs(PY_TYPE_MARKER_NAME),
                PathQualification::Minimal,
            );
            (&relative).try_into()?
        };
        Ok((root_trait_path, marker_trait_path))
    }

    fn static_effective_bases(&self) -> Vec<&'a Path> {
        let class = self.class;
        let all_classes = self.all_classes;
        let candidates = class
            .base_classes
            .iter()
            .filter(|base| all_classes.contains_key(*base))
            .collect::<Vec<_>>();
        candidates
            .iter()
            .copied()
            .filter(|base| {
                !candidates.iter().copied().any(|nearer| {
                    nearer != *base
                        && all_classes
                            .get(nearer)
                            .is_some_and(|class| class.base_classes.contains(*base))
                })
            })
            .collect::<Vec<_>>()
    }

    fn prepare_supertraits(&mut self) -> Vec<syn::Path> {
        let class = self.class;
        let local_types = self.local_types;
        let enum_types = self.enum_types;
        let import_mode = self.import_mode;
        let all_classes = self.all_classes;
        // Every effective direct base contributes its `Methods` interface. On the
        // static path, traversal may omit an authored direct base while retaining an
        // in-scope grandparent. Promote the minimal emitted ancestor frontier so
        // `T: DerivedMethods` still implies every reachable emitted base trait.
        let static_effective_bases = import_mode
            .is_static()
            .then(|| self.static_effective_bases());
        let direct_supertrait_bases = static_effective_bases.unwrap_or_else(|| {
            class
                .effective_direct_base_classes
                .as_deref()
                .unwrap_or(&class.direct_base_classes)
                .iter()
                .collect()
        });
        let diagnostics = &mut *self.diagnostics;
        if import_mode.is_static() {
            for authored_base in &class.direct_base_classes {
                if !all_classes.contains_key(authored_base) {
                    report::warn(
                        diagnostics,
                        "base_class_out_of_scope",
                        class.name.to_py(),
                        format!(
                            "Base class '{authored_base}' of '{}' is outside the emitted \
                             traversal scope; promoting its nearest emitted ancestors.",
                            class.name
                        ),
                    );
                }
            }
        }
        direct_supertrait_bases
            .iter()
            .filter_map(|direct_base| {
                let resolved = methods_trait_path(direct_base, local_types, enum_types);
                if resolved.is_none() {
                    report::warn(
                        diagnostics,
                        "base_class_out_of_scope",
                        class.name.to_py(),
                        format!(
                            "Base class '{direct_base}' of '{}' is not a resolvable class (out of scope or not a class); dropping it from the supertrait list.",
                            class.name
                        ),
                    );
                }
                resolved
            })
            .collect::<Vec<_>>()
    }

    fn qualify_nested_signatures(&mut self, signature_start: usize) {
        let class = self.class;
        let signatures = &mut *self.signatures;
        if let Some(segments) = &class.nested_rust_segments {
            let module_segments = &segments[..segments.len().saturating_sub(1)];
            let nested_module = module_segments.join("::");
            let root_module = class
                .nested_python_module
                .as_deref()
                .and_then(|name| naming::rust_path(&Path::from_py(name), SymbolKind::Module))
                .map(|path| path.to_rs());
            if let Some(root_module) = root_module {
                let rust_module = format!("{root_module}::{nested_module}");
                for signature in &mut signatures[signature_start..] {
                    signature.rust_module = Some(rust_module.clone());
                }
            }
        }
    }
}

/// Formatted class documentation, when the configuration emits documentation.
fn class_docs(class: &Class, cfg: &Config) -> Option<String> {
    if !cfg.generate_docs {
        return None;
    }
    class.docstring.clone().map(|mut docstring| {
        text::format_docstring(&mut docstring);
        docstring
    })
}

/// Python module and attribute through which the class object is imported.
fn python_location(class: &Class, object_name: &str) -> (String, String) {
    let python_module = class
        .nested_python_module
        .clone()
        .or_else(|| class.name.parent().map(|parent| parent.to_py()))
        .unwrap_or_default();
    let python_attr = object_name
        .strip_prefix(&python_module)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .unwrap_or_else(|| class.name.name().as_py())
        .to_owned();
    (python_module, python_attr)
}

/// Builder type for one member: its selection-time reservation, else a fresh allocation.
fn member_builder_type(
    context: &BuilderContext<'_>,
    signature: &Signature,
    stem: &str,
) -> Result<syn::Ident> {
    let Some(reserved) = context.selected_builder_types.as_ref() else {
        return Ok(context.builder_types.borrow_mut().allocate(&format!(
            "{}_{stem}Call",
            call_builder::name_stem(context.struct_ident)
        )));
    };
    reserved
        .get(&(signature.member.clone(), signature.signature_ordinal))
        .cloned()
        .or_else(|| reserved.get(&(signature.member.clone(), None)).cloned())
        .ok_or_else(|| {
            PyBindgenError::CodegenError(format!(
                "selected class builder has no full name reservation for '{}'",
                signature.member
            ))
        })
}
