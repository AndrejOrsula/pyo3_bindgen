//! Class emission: the newtype, its `*Methods` trait, and the trait, upcast, and
//! conversion impls.

use super::{
    BuilderNames, Class, ClassMemberGenerationPolicy, GeneratedMembers, InheritedMemberPlan,
    PY_TYPE_MARKER_NAME, ROOT_TRAIT_NAME, ValidatedAncestorForwarders,
};
use crate::annotation::AnnotationFacts;
use crate::planning::PathQualification;
use crate::report::{self, DomainDiagnostic};
use crate::syntax::call_builder::{self, BuilderObservation, BuilderParts};
use crate::syntax::common::function_definition::{
    BuilderDecision, EmittedSignature, MemberLocation,
};
use crate::syntax::naming::{self, NameAllocator, SymbolKind};
use crate::syntax::{Ident, ImportModeView, LocalTypes, Path, SelectedMembers, module};
use crate::utils::text;
use crate::{Config, PyBindgenError, Result};
use std::cell::RefCell;

/// One class's fully prepared render description.
///
/// Preparation performs every fallible conversion, validation, diagnostic, name
/// reservation, cache decision, and charge. Rendering only assembles these resolved
/// pieces into tokens: it never reads selection state, allocates a name, charges a
/// meter, or fails.
struct PreparedClass {
    docs: Option<String>,
    struct_ident: syn::Ident,
    object_import: proc_macro2::TokenStream,
    object_name: String,
    builder_definitions: proc_macro2::TokenStream,
    struct_impl: proc_macro2::TokenStream,
    method_defs: proc_macro2::TokenStream,
    method_impls: proc_macro2::TokenStream,
    trait_ident: syn::Ident,
    /// Call-builder helper types used by this render, in use order.
    builders: Vec<syn::Ident>,
    model: PreparedModel,
}

enum PreparedModel {
    Deduplicated(Box<DeduplicatedModel>),
    Flat,
}

struct DeduplicatedModel {
    supertraits: Vec<syn::Path>,
    root_trait_path: syn::Path,
    marker_trait_path: syn::Path,
    /// Python module and attribute of a nested class's marker.
    nested_marker: Option<(String, String)>,
    ancestor_traits: Vec<syn::Path>,
    /// `None` when inherent forwarders are suppressed.
    inherent_forwarders: Option<proc_macro2::TokenStream>,
    upcasts: Vec<syn::Path>,
}

impl Class {
    /// Generate the bindings for this class.
    ///
    /// `all_classes` is the GLOBAL class registry (full Python path -> [`Class`],
    /// spanning every module), consulted only on the deduplicated object model to
    /// synthesize inherent forwarders for names inherited from two or more ancestors
    /// (see the inherent-forwarder handling below). Because it is global, a diamond
    /// whose colliding ancestors span different modules is resolved exactly like a
    /// same-module one. When inherent forwarders are suppressed, it still drives a
    /// detection-only ambiguity diagnostic (no tokens emitted).
    ///
    /// On a selected emission the class is prepared in full every fixpoint round, and
    /// only its pure render is reused while every render input is unchanged.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn generate(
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
    ) -> Result<proc_macro2::TokenStream> {
        let registry = selected.and_then(|_| local_types.literal_union_registry());
        if let Some(selected) = selected {
            selected.record_retention();
            if let Some(registry) = registry {
                registry.observe();
            }
        }
        let prepared = self.prepare(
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
        );
        let observed = selected.map(|selected| {
            (
                selected.finish_retention(),
                registry.map_or_else(Vec::new, |registry| registry.finish_observing()),
            )
        });
        let Some(prepared) = prepared? else {
            return Ok(proc_macro2::TokenStream::new());
        };
        match (selected, observed) {
            (Some(selected), Some((retention, helpers))) => {
                let (namespace, lookup_scope, declaring_class) = local_types.namespace_key();
                let inputs = crate::syntax::selected::ClassRenderInputs {
                    namespace: (namespace, lookup_scope, declaring_class),
                    annotation_scope: local_types.annotation_scope().as_deref().cloned(),
                    deduplicated: matches!(prepared.model, PreparedModel::Deduplicated(_)),
                    retention,
                    helpers,
                    builders: prepared.builders.clone(),
                };
                Ok(selected.render_class(&self.name, inputs, || prepared.render()))
            }
            _ => Ok(prepared.render()),
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn prepare(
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
        mut builder_decisions: Option<&mut Vec<BuilderDecision>>,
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
        let mut builder_definitions = proc_macro2::TokenStream::new();
        let mut builders = Vec::new();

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

        // Documentation
        let docs = if cfg.generate_docs {
            self.docstring.clone().map(|mut docstring| {
                text::format_docstring(&mut docstring);
                docstring
            })
        } else {
            None
        };

        // Generate the struct
        //
        // The struct identifier is derived through the SHARED `sanitized_struct_ident`
        // transform, the same one every cross-reference site uses, so the definition and its
        // references (`<Base>Methods` supertraits, ancestor upcasts) stay in lock-step for a
        // class whose Python name requires sanitization (`Self` -> `s_Self`).
        let name = self.name.name();
        let nested_class = self.nested_rust_segments.is_some();
        let struct_ident: syn::Ident = if let Some(ident) = module::class_rust_ident(self) {
            if !nested_class && TryInto::<syn::Ident>::try_into(name).is_err() {
                report::warn(
                    diagnostics,
                    "class_invalid_ident_renamed",
                    self.name.to_py(),
                    format!(
                        "Struct '{}' is an invalid Rust ident for a struct name. Renamed to '{ident}'.",
                        self.name,
                    ),
                );
            }
            ident
        } else {
            report::warn(
                diagnostics,
                "class_invalid_ident_skipped",
                self.name.to_py(),
                format!(
                    "Struct '{}' is an invalid Rust ident for a struct name. Renaming failed. Bindings will not be generated.",
                    self.name
                ),
            );
            return Ok(None);
        };

        if let Some(selected) = selected {
            if !selected.retains(&self.name) {
                self.validate_member_names_only(cfg, import_mode, diagnostics, annotations)?;
                if builder_names.is_some() {
                    if let Some(builder_types) = builder_types {
                        let mut builder_types = builder_types.borrow_mut();
                        self.reserve_selected_builder_types(
                            super::members::BuilderReservationContext {
                                cfg,
                                import_mode,
                                struct_ident: &struct_ident,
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
                return Ok(None);
            }
        }
        let object_name = self.name.to_py();
        let object_import = import_mode.resolve(&self.name)?;
        let python_module = self
            .nested_python_module
            .clone()
            .or_else(|| self.name.parent().map(|parent| parent.to_py()))
            .unwrap_or_default();
        let python_attr = object_name
            .strip_prefix(&python_module)
            .and_then(|suffix| suffix.strip_prefix('.'))
            .unwrap_or_else(|| self.name.name().as_py())
            .to_owned();

        // Generate this class's own members (methods + properties). Ordered ancestor
        // validation below uses the same lowering and retains its forwarder signatures.
        let GeneratedMembers {
            mut struct_impl,
            mut method_defs,
            mut method_impls,
            forwarders: member_forwarders,
            resolved_members: member_resolved_members,
            inherent_signatures,
            trait_signatures,
        } = self.generate_members(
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
        let validated = if import_mode.uses_dedup_model() {
            self.validate_forwarder_ident_collisions(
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
        };
        if let (Some(builder_types), Some(builder_names)) = (builder_types, builder_names) {
            let selected_builder_types = selected.is_some().then(|| {
                let mut names = builder_types.borrow_mut();
                self.reserve_selected_builder_types(
                    super::members::BuilderReservationContext {
                        cfg,
                        import_mode,
                        struct_ident: &struct_ident,
                        local_types,
                        enum_types,
                        all_classes,
                        inherited_members,
                        annotations,
                    },
                    &mut names,
                )
            });
            let ordered_signatures = inherent_signatures
                .iter()
                .map(|signature| (false, signature))
                .chain(trait_signatures.iter().map(|signature| (true, signature)));
            for (is_trait, signature) in ordered_signatures {
                let Some(shape) = &signature.call_builder else {
                    continue;
                };
                let builder_location_count = if !is_trait {
                    1
                } else if import_mode.uses_dedup_model() {
                    1 + usize::from(cfg.generate_inherent_forwarders)
                } else {
                    2
                };
                if builder_decisions.is_some() {
                    if let Some(selected) = selected {
                        selected.charge(shape.builder_observation_nodes(builder_location_count))?;
                    }
                }
                let stem = call_builder::name_stem(&signature.ident);
                let entry = builder_names.entry(signature)?;
                let builder = if let Some(reserved) = &selected_builder_types {
                    reserved
                        .get(&(signature.member.clone(), signature.signature_ordinal))
                        .cloned()
                        .or_else(|| reserved.get(&(signature.member.clone(), None)).cloned())
                        .ok_or_else(|| {
                            PyBindgenError::CodegenError(format!(
                                "selected class builder has no full name reservation for '{}'",
                                signature.member
                            ))
                        })?
                } else {
                    builder_types.borrow_mut().allocate(&format!(
                        "{}_{stem}Call",
                        call_builder::name_stem(&struct_ident)
                    ))
                };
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
                    Some(&struct_ident),
                    if builder_decisions.is_some() {
                        BuilderObservation::RecordManifestObservations
                    } else {
                        BuilderObservation::CodeOnly
                    },
                )?;
                if builder_decisions.is_some() {
                    let builder_locations = if !is_trait {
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
                    };
                    Self::record_builder(
                        &mut builder_decisions,
                        self.name.join(&Path::from(signature.member.name().clone())),
                        signature,
                        &builder,
                        entry,
                        self.nested_rust_segments
                            .as_ref()
                            .map(|segments| segments[..segments.len().saturating_sub(1)].to_vec())
                            .unwrap_or_default(),
                        Some(&struct_ident),
                        builder_locations,
                        setters,
                        shape.builder_parameters(),
                        shape.dispatcher.clone(),
                    );
                }
                builders.push(builder.clone());
                builder_definitions.extend(definition);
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
            }
            if import_mode.uses_dedup_model() && cfg.generate_inherent_forwarders {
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
                        !selected
                            .retains(&self.name.join(&Path::from(Ident::from_py(&collision.name))))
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
                        let signature = &forwarder.signature;
                        let Some(shape) = &signature.call_builder else {
                            continue;
                        };
                        if builder_decisions.is_some() {
                            if let Some(selected) = selected {
                                selected.charge(shape.builder_observation_nodes(1))?;
                            }
                        }
                        let entry = builder_names.entry(signature)?;
                        let stem = call_builder::name_stem(&signature.ident);
                        let builder = if let Some(reserved) = &selected_builder_types {
                            reserved
                                .get(&(signature.member.clone(), signature.signature_ordinal))
                                .cloned()
                                .or_else(|| {
                                    reserved.get(&(signature.member.clone(), None)).cloned()
                                })
                                .ok_or_else(|| {
                                PyBindgenError::CodegenError(format!(
                                    "selected inherited class builder has no full name reservation for '{}'",
                                    signature.member
                                ))
                            })?
                        } else {
                            builder_types.borrow_mut().allocate(&format!(
                                "{}_{stem}Call",
                                call_builder::name_stem(&struct_ident)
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
                            Some(&struct_ident),
                            if builder_decisions.is_some() {
                                BuilderObservation::RecordManifestObservations
                            } else {
                                BuilderObservation::CodeOnly
                            },
                        )?;
                        if builder_decisions.is_some() {
                            Self::record_builder(
                                &mut builder_decisions,
                                collision
                                    .winner
                                    .join(&Path::from(signature.member.name().clone())),
                                signature,
                                &builder,
                                entry,
                                self.nested_rust_segments
                                    .as_ref()
                                    .map(|segments| {
                                        segments[..segments.len().saturating_sub(1)].to_vec()
                                    })
                                    .unwrap_or_default(),
                                Some(&struct_ident),
                                vec![MemberLocation::Inherent {
                                    class: struct_ident.clone(),
                                    delegate: None,
                                }],
                                setters,
                                shape.builder_parameters(),
                                shape.dispatcher.clone(),
                            );
                        }
                        builders.push(builder.clone());
                        builder_definitions.extend(definition);
                        struct_impl.extend(quote::quote!(pub #declaration { #body }));
                    }
                }
            }
        }

        let signature_owners = self.signature_owners();
        signatures.extend(inherent_signatures.into_iter().map(|signature| {
            Self::emitted_signature(
                &signature_owners,
                signature,
                &self.name,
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
            Self::emitted_signature(&signature_owners, signature, &self.name, locations)
        }));

        let model = if import_mode.uses_dedup_model() {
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

            // Module-relative paths to the synthetic universal base and marker traits.
            // Nested wrappers are emitted below their real Python module in the
            // companion namespace, so use that actual Rust module path rather than
            // the canonical Python class owner path.
            let emitted_module_path = self
                .nested_rust_segments
                .as_ref()
                .and_then(|segments| {
                    let module_name = self.nested_python_module.as_deref()?;
                    let mut module_path =
                        naming::rust_path(&Path::from_py(module_name), SymbolKind::Module)?;
                    let rust_modules = segments[..segments.len().saturating_sub(1)]
                        .iter()
                        .map(|segment| Ident::from_rs(segment))
                        .collect::<Vec<_>>();
                    module_path = module_path.concat(&Path::from(rust_modules.as_slice()));
                    Some(module_path)
                })
                .or_else(|| self.name.parent());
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
            let nested_marker = nested_class.then(|| (python_module.clone(), python_attr.clone()));

            // Every effective direct base contributes its `Methods` interface. On the
            // static path, traversal may omit an authored direct base while retaining an
            // in-scope grandparent. Promote the minimal emitted ancestor frontier so
            // `T: DerivedMethods` still implies every reachable emitted base trait.
            let static_effective_bases = import_mode.is_static().then(|| {
                let candidates = self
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
            });
            let direct_supertrait_bases = static_effective_bases.unwrap_or_else(|| {
                self.effective_direct_base_classes
                    .as_deref()
                    .unwrap_or(&self.direct_base_classes)
                    .iter()
                    .collect()
            });
            if import_mode.is_static() {
                for authored_base in &self.direct_base_classes {
                    if !all_classes.contains_key(authored_base) {
                        report::warn(
                            diagnostics,
                            "base_class_out_of_scope",
                            self.name.to_py(),
                            format!(
                                "Base class '{authored_base}' of '{}' is outside the emitted \
                                 traversal scope; promoting its nearest emitted ancestors.",
                                self.name
                            ),
                        );
                    }
                }
            }
            let supertraits = direct_supertrait_bases
                .iter()
                .filter_map(|direct_base| {
                    let resolved = super::methods_trait_path(direct_base, local_types, enum_types);
                    if resolved.is_none() {
                        report::warn(
                            diagnostics,
                            "base_class_out_of_scope",
                            self.name.to_py(),
                            format!(
                                "Base class '{direct_base}' of '{}' is not a resolvable class (out of scope or not a class); dropping it from the supertrait list.",
                                self.name
                            ),
                        );
                    }
                    resolved
                })
                .collect::<Vec<_>>();

            // Per-ancestor impls for the full transitive chain, satisfying each
            // ancestor `*Methods` supertrait bound. These are unconditionally empty:
            // every callable name is served by the inherent forwarders below, so no
            // trait method is overridden here.
            let ancestor_traits = self
                .base_classes
                .iter()
                .filter_map(|base| super::methods_trait_path(base, local_types, enum_types))
                .collect::<Vec<_>>();

            // Inherent forwarders. Emitting one `pub fn` per callable name on the
            // newtype makes that name resolve to a single inherent item regardless of
            // how many ancestor `*Methods` traits are in scope at the call site. Gated
            // by `generate_inherent_forwarders` (default on): when disabled, the whole
            // inherent `impl` block is omitted and members are reached only through the
            // `*Methods` traits -- a large size reduction for wide hierarchies. Leaving
            // the block (empty or not) unchanged when enabled keeps the default output
            // byte-identical.
            let inherent_forwarders = if cfg.generate_inherent_forwarders {
                Some(self.inherent_forwarders(
                    &struct_ident,
                    &trait_ident,
                    &member_forwarders,
                    &member_resolved_members,
                    local_types,
                    enum_types,
                    inherited_members,
                    &validated,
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
                self.detect_ambiguous_without_forwarders(inherited_members, selected, diagnostics);
                None
            };

            // Upcast targets: every ancestor newtype in the full closure, resolved
            // via `local_types`, the same source of truth as the supertrait chain.
            let upcasts = self
                .base_classes
                .iter()
                .filter_map(|base| super::newtype_path(base, local_types, enum_types))
                .collect();
            PreparedModel::Deduplicated(Box::new(DeduplicatedModel {
                supertraits,
                root_trait_path,
                marker_trait_path,
                nested_marker,
                ancestor_traits,
                inherent_forwarders,
                upcasts,
            }))
        } else {
            PreparedModel::Flat
        };

        if let Some(segments) = &self.nested_rust_segments {
            let module_segments = &segments[..segments.len().saturating_sub(1)];
            let nested_module = module_segments.join("::");
            let root_module = self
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
        Ok(Some(PreparedClass {
            docs,
            struct_ident,
            object_import,
            object_name,
            builder_definitions,
            struct_impl,
            method_defs,
            method_impls,
            trait_ident,
            builders,
            model,
        }))
    }
}

impl PreparedClass {
    /// Assemble the prepared pieces in their original emission order.
    fn render(&self) -> proc_macro2::TokenStream {
        #[cfg(test)]
        super::CLASS_RENDERS.with(|renders| renders.set(renders.get() + 1));
        let Self {
            docs,
            struct_ident,
            object_import,
            object_name,
            builder_definitions,
            struct_impl,
            method_defs,
            method_impls,
            trait_ident,
            model,
            ..
        } = self;
        let mut output = proc_macro2::TokenStream::new();
        if let Some(docstring) = docs {
            output.extend(quote::quote! {
                #[doc = #docstring]
            });
        }

        // Deduplicated model only (external-IR and live participants): the newtype is a
        // `#[repr(transparent)]` wrapper over its single `Py<PyAny>` field, which is what
        // makes the zero-cost upcast pointer-retag sound. A flat class (a live
        // isolated class) omits the attr, staying byte-identical to the non-deduplicated
        // live output.
        let uses_dedup_model = matches!(model, PreparedModel::Deduplicated(_));
        let struct_repr_attr = if uses_dedup_model {
            quote::quote! { #[repr(transparent)] }
        } else {
            proc_macro2::TokenStream::new()
        };
        // `bind`/`as_any`/`clone_ref` have bodies identical modulo `Self`, so on the
        // deduplicated model -- where every newtype already implements the root and marker
        // traits -- they are carried ONCE as `#[inline]` default methods on those traits
        // instead of being re-emitted on each newtype's inherent `impl`. A flat class
        // implements neither trait (that is precisely what keeps the flat model
        // byte-identical to the non-deduplicated build), so it keeps the inherent copies.
        //
        // `into_py_any` and `from_py_any` stay per-class INHERENT under both models:
        // `from_py_any` names the concrete class and its runtime import expression, and
        // `into_py_any` must stay inherent because pyo3's `IntoPyObjectExt` blanket impl
        // supplies a same-named method -- hoisting it to the marker trait made
        // `wrapper.into_py_any()` ambiguous (E0034) as soon as a consumer imported
        // `pyo3::conversion::IntoPyObjectExt`. An inherent method wins resolution against
        // every same-named trait method, which is exactly this crate's ambiguity doctrine.
        let shared_wrapper_boilerplate = if uses_dedup_model {
            proc_macro2::TokenStream::new()
        } else {
            quote::quote! {
                #[inline]
                pub fn bind<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.obj.bind(py)
                }

                #[inline]
                pub fn as_any<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.bind(py)
                }

                #[inline]
                pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                    Self {
                        obj: self.obj.clone_ref(py),
                    }
                }
            }
        };
        output.extend(quote::quote! {
            #[derive(Debug)]
            #struct_repr_attr
            pub struct #struct_ident {
                obj: ::pyo3::Py<::pyo3::types::PyAny>,
            }

            impl #struct_ident {
                pub fn from_py_any(
                    obj: ::pyo3::Bound<'_, ::pyo3::types::PyAny>,
                ) -> ::pyo3::PyResult<Self> {
                    let py = obj.py();
                    let expected_type = #object_import;
                    if !::pyo3::types::PyAnyMethods::is_instance(
                        obj.as_any(),
                        expected_type.as_any(),
                    )? {
                        return ::std::result::Result::Err(
                            ::pyo3::exceptions::PyTypeError::new_err(
                                ::std::format!("expected Python instance of '{}'", #object_name),
                            ),
                        );
                    }
                    ::std::result::Result::Ok(Self { obj: obj.unbind() })
                }

                #shared_wrapper_boilerplate

                #[inline]
                pub fn into_py_any(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
                    self.obj
                }
            }

            #[automatically_derived]
            impl<'py> ::pyo3::FromPyObject<'_, 'py> for #struct_ident {
                type Error = ::pyo3::PyErr;

                fn extract(
                    obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
                ) -> ::std::result::Result<Self, Self::Error> {
                    Self::from_py_any(obj.to_owned())
                }
            }

            #[automatically_derived]
            impl<'py> ::pyo3::IntoPyObject<'py> for #struct_ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Bound<'py, Self::Target>;
                type Error = ::std::convert::Infallible;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    ::std::result::Result::Ok(self.obj.into_bound(py))
                }
            }

            #[automatically_derived]
            impl<'a, 'py> ::pyo3::IntoPyObject<'py> for &'a #struct_ident {
                type Target = ::pyo3::types::PyAny;
                type Output = ::pyo3::Borrowed<'a, 'py, Self::Target>;
                type Error = ::std::convert::Infallible;

                fn into_pyobject(
                    self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> ::std::result::Result<Self::Output, Self::Error> {
                    ::std::result::Result::Ok(self.obj.bind_borrowed(py))
                }
            }
        });

        output.extend(builder_definitions.clone());

        // Add the implementation block for the struct
        output.extend(quote::quote! {
            impl #struct_ident {
                #struct_impl
            }
        });

        // Add the trait and implementation block for bounded struct
        let struct_ident_str = struct_ident.to_string();
        match model {
            PreparedModel::Deduplicated(deduplicated) => {
                let DeduplicatedModel {
                    supertraits,
                    root_trait_path,
                    marker_trait_path,
                    nested_marker,
                    ancestor_traits,
                    inherent_forwarders,
                    upcasts,
                } = deduplicated.as_ref();
                let supertrait = if supertraits.is_empty() {
                    quote::quote! { #root_trait_path }
                } else {
                    quote::quote! { #(#supertraits)+* }
                };
                let ancestor_impls = ancestor_traits.iter().map(|trait_path| {
                    quote::quote! {
                        #[automatically_derived]
                        impl #trait_path for #struct_ident {}
                    }
                });
                let inherent_forwarder_impl = inherent_forwarders.as_ref().map(|forwarders| {
                    quote::quote! {
                        impl #struct_ident {
                            #forwarders
                        }
                    }
                });
                let nested_marker_consts =
                    nested_marker.as_ref().map(|(python_module, python_attr)| {
                        quote::quote! {
                            const PY_MODULE: &'static ::core::primitive::str = #python_module;
                            const PY_ATTR: &'static ::core::primitive::str = #python_attr;
                        }
                    });
                output.extend(quote::quote! {
                    /// These methods are defined on the owning Python object wrapper.
                    #[doc(alias = #struct_ident_str)]
                    pub trait #trait_ident: #supertrait {
                        #method_defs
                    }
                    #[automatically_derived]
                    impl #root_trait_path for #struct_ident {
                        #[inline]
                        fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny> {
                            &self.obj
                        }
                    }
                    #[automatically_derived]
                    impl #trait_ident for #struct_ident {}
                    #(#ancestor_impls)*
                    #inherent_forwarder_impl
                });

                // Generic type marker for this newtype. Records the registered
                // Python class name and the unchecked wrap/unwrap of the underlying
                // handle (sound because the newtype is `#[repr(transparent)]`).
                output.extend(quote::quote! {
                    #[automatically_derived]
                    impl #marker_trait_path for #struct_ident {
                        const PY_CLASS: &'static ::core::primitive::str = #object_name;
                        #nested_marker_consts
                        #[inline]
                        fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self {
                            Self { obj }
                        }
                        #[inline]
                        fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
                            self.obj
                        }
                    }
                });

                // Transitive zero-cost upcasts to EVERY ancestor in the full
                // closure (resolved via `local_types`, the same source of truth as the
                // supertrait chain). `AsRef` borrows across the cast; `From`
                // consumes and re-wraps via the marker trait.
                // SAFETY: this borrowed `AsRef` cannot be formed from the shared
                // `Py<PyAny>` field without an ancestor-wrapper reference; cloning and
                // rewrapping would change it into an owning conversion. This branch only
                // emits for the deduplicated model, whose generated class wrappers are
                // `#[repr(transparent)]` over that same field. `newtype_path` excludes
                // enums, and `base_classes` contains actual in-scope ancestors, so both
                // wrapper types have the same layout and represent this same Python object.
                let upcast_impls: proc_macro2::TokenStream = upcasts
                    .iter()
                    .map(|ancestor_path| {
                        quote::quote! {
                            #[automatically_derived]
                            impl ::core::convert::AsRef<#ancestor_path> for #struct_ident {
                                #[inline]
                                fn as_ref(&self) -> &#ancestor_path {
                                    __pyo3_bindgen_internal_safety_comment_marker!();
                                    unsafe { &*(self as *const Self as *const #ancestor_path) }
                                }
                            }
                            #[automatically_derived]
                            impl ::core::convert::From<#struct_ident> for #ancestor_path {
                                #[inline]
                                fn from(value: #struct_ident) -> Self {
                                    <#ancestor_path as #marker_trait_path>::__from_obj(
                                        <#struct_ident as #marker_trait_path>::__into_obj(value),
                                    )
                                }
                            }
                        }
                    })
                    .collect();
                output.extend(upcast_impls);
            }
            PreparedModel::Flat => {
                output.extend(quote::quote! {
                    /// These methods are defined on the owning Python object wrapper.
                    #[doc(alias = #struct_ident_str)]
                    pub trait #trait_ident {
                        #method_defs
                    }
                    #[automatically_derived]
                    impl #trait_ident for #struct_ident {
                        #method_impls
                    }
                });
            }
        }
        output
    }
}
