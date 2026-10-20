//! Inherited-member collisions: forwarder identity validation, inherent forwarders,
//! and the detection-only diagnostic used when forwarders are disabled.

use super::{
    Class, ClassMemberGenerationPolicy, InheritedMemberPlan, ValidatedAncestorForwarders,
    methods_trait_path,
};
use crate::{
    Config, Result,
    annotation::AnnotationFacts,
    report::DomainDiagnostic,
    syntax::{Ident, ImportMode, Path, SelectedMembers},
};

impl Class {
    /// Reject an inherited trait surface on which two distinct Python members become
    /// the same Rust method after rustc's Unicode NFC/raw-identifier canonicalization.
    ///
    /// Each ancestor owns a separate `*Methods` trait and therefore allocates member
    /// names independently. Two spellings such as NFD `e\u{301}` and NFC `é` can be
    /// distinct Python attributes but the same Rust method. Letting both through makes
    /// a descendant bound by both traits ambiguous (E0034); adding an inherent
    /// forwarder would merely hide one of the Python attributes. This is therefore an
    /// irreconcilable code-generation collision, not a recoverable diamond. Own
    /// inherent/forwarding members are deliberately excluded: inherent lookup can
    /// resolve those, and existing constructor-vs-inherited-method surfaces rely on
    /// explicit UFCS for the shadowed trait method.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn validate_forwarder_ident_collisions(
        &self,
        local_types: &crate::syntax::LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        all_classes: &rustc_hash::FxHashMap<Path, &Self>,
        cfg: &Config,
        import_mode: &ImportMode,
        inherited_members: &InheritedMemberPlan,
        call_builders: bool,
        selected: Option<&SelectedMembers>,
        explicit_none: bool,
        annotations: Option<&AnnotationFacts>,
    ) -> Result<ValidatedAncestorForwarders> {
        let mut validated = ValidatedAncestorForwarders::default();
        // canonical Rust ident -> (Python name, defining class)
        let mut emitted: rustc_hash::FxHashMap<String, (String, String)> =
            rustc_hash::FxHashMap::default();
        let class_name = self.name.to_py();
        let mut register = |python_name: &str, rust_ident: &str, owner: &str| -> Result<()> {
            let canonical_ident = crate::syntax::naming::canonical_rust_name(rust_ident);
            if let Some((previous_python_name, previous_owner)) = emitted.get(&canonical_ident) {
                if previous_python_name != python_name {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Class '{class_name}' exposes distinct Python members \
                         '{previous_python_name}' (from '{previous_owner}') and \
                         '{python_name}' (from '{owner}') as the same canonical Rust method \
                         identifier '{canonical_ident}'; generated callers cannot address \
                         both members unambiguously"
                    )));
                }
                return Ok(());
            }
            emitted.insert(canonical_ident, (python_name.to_owned(), owner.to_owned()));
            Ok(())
        };

        // Only resolvable class traits contribute methods to this descendant. Replay
        // each ancestor's own member allocation to compare the exact emitted idents,
        // including deterministic getter/setter and reserved-name renames.
        for base in &self.base_classes {
            if methods_trait_path(base, local_types, enum_types).is_none() {
                continue;
            }
            if selected.is_some_and(|selected| !selected.retains(base)) {
                // A selected descendant may still carry the complete source class
                // registry for type and hierarchy planning.  An omitted ancestor has
                // no emitted trait surface, so it cannot contribute collision facts or
                // a missing winner-signature invariant to this pass.
                continue;
            }
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            // Replay each trait in the same owner-module annotation namespace used by
            // its real emission. Besides identifiers, retain selected winner signatures;
            // member generation still lowers complete signatures; using the descendant's
            // short aliases could rebind a type or make validation fail before rule (b)
            // gets a chance to synthesize the forwarder.
            let ancestor_local_types =
                local_types.scoped_to(ancestor.name.parent().unwrap_or_default());
            let ancestor_members = ancestor.generate_members(
                cfg,
                &ancestor_local_types,
                &mut Vec::new(),
                import_mode,
                ClassMemberGenerationPolicy {
                    call_builders,
                    selected,
                    explicit_none,
                    annotations,
                    async_adapters: false,
                },
            )?;
            let owner = base.to_py();
            for (python_name, forwarders) in &ancestor_members.forwarders {
                for forwarder in forwarders {
                    register(python_name.as_str(), &forwarder.ident.to_string(), &owner)?;
                }
            }
            // Validation must still run in ancestor order, including when forwarders
            // are suppressed. Retain only signatures needed by enabled emission;
            // the generated trait bodies can be dropped immediately.
            if cfg.generate_inherent_forwarders {
                if let Some(names) = inherited_members.winners.get(base) {
                    let retained = ancestor_members
                        .forwarders
                        .into_iter()
                        .filter(|(name, _)| names.contains(name))
                        .collect::<Vec<_>>();
                    validated.members.insert(base.clone(), retained);
                }
            }
        }

        Ok(validated)
    }

    /// Build the inherent `pub fn` forwarders emitted on this newtype's own inherent
    /// `impl` (external-IR path only). See the mechanism note in [`Self::generate`].
    ///
    /// Two sources contribute:
    /// - Rule (a): this class's OWN members (`member_forwarders`), each delegating to
    ///   `<Self as CMethods>::name`.
    /// - Rule (b): a name declared by two or more of this class's ancestors that this
    ///   class does NOT itself declare (a diamond). Without an inherent method such a
    ///   name is ambiguous (E0034) or uncallable (E0599) on a concrete newtype for some
    ///   caller import combinations. The nearest ancestor (MRO order) wins; the
    ///   forwarder delegates to `<Self as WinnerMethods>::name`. Ancestors are resolved
    ///   through `all_classes`, the GLOBAL class registry, so a diamond whose colliding
    ///   ancestors live in DIFFERENT modules is handled identically to a same-module
    ///   one: the winner trait is nameable from the subclass's module (module-relative
    ///   via `local_types`), and the forwarder compiles across the one generated crate.
    ///
    /// Limitations (each keeps generation total and warns rather than failing):
    /// - When the MRO-nearest declarer's trait is not resolvable (an enum, a type-var, or
    ///   out of the generated scope), no forwarder can be synthesized; the name stays
    ///   ambiguous for a caller importing the other ancestors' traits. Reported as
    ///   `class_diamond_winner_unresolved`.
    /// - When the MRO-nearest declarer carries the name as a NON-forwarding member
    ///   (static/class method or constructor), there is no trait method to delegate to,
    ///   so no forwarder is emitted; a caller importing two other (instance-method)
    ///   ancestor traits can still hit E0034. Reported as
    ///   `class_forwarder_winner_not_callable`.
    /// - A generic receiver bounded only by `T: ChildMethods` has no access to Child's
    ///   inherent methods. Same-named ancestor supertrait methods therefore still require
    ///   explicit UFCS (`<T as WinnerMethods>::name(...)`) in generic code.
    #[expect(clippy::too_many_arguments)]
    pub(super) fn inherent_forwarders(
        &self,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
        member_forwarders: &[(String, Vec<crate::syntax::Forwarder>)],
        own_resolved_members: &[(String, String)],
        local_types: &crate::syntax::LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        inherited_members: &InheritedMemberPlan,
        validated: &ValidatedAncestorForwarders,
        selected: Option<&SelectedMembers>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        signatures: &mut Vec<crate::syntax::common::function_definition::EmittedSignature>,
    ) -> Result<proc_macro2::TokenStream> {
        // Every inherent identifier already present on the newtype, so a synthesized
        // rule-(b) forwarder can never collide (which would be E0201). Seed with the
        // boilerplate inherent methods every newtype carries, the always-in-scope
        // root/marker trait method names, and this class's OWN inherent methods --
        // constructors, static and class methods land on the inherent `impl` under a
        // Rust ident (`__init__` -> `new`) that `owns_name` (which compares Python
        // names) cannot see.
        let mut emitted: rustc_hash::FxHashSet<String> =
            crate::syntax::naming::INHERENT_CLASS_METHODS
                .iter()
                .chain(crate::syntax::naming::RESERVED_ROOT_TRAIT_METHODS.iter())
                .map(|name| crate::syntax::naming::canonical_rust_name(name))
                .chain(
                    own_resolved_members
                        .iter()
                        .map(|(_, name)| crate::syntax::naming::canonical_rust_name(name)),
                )
                .collect();

        let render = |forwarder: &crate::syntax::Forwarder,
                      trait_path: &proc_macro2::TokenStream| {
            let crate::syntax::Forwarder {
                ident,
                params,
                args,
                ret,
                ..
            } = forwarder;
            let crate::syntax::PyLifetime { generics, lifetime } =
                crate::syntax::PyLifetime::for_uses([params, ret]);
            quote::quote! {
                #[inline]
                pub fn #ident #generics(
                    &self,
                    py: ::pyo3::marker::Python<#lifetime>,
                    #params
                ) -> ::pyo3::PyResult<#ret> {
                    <Self as #trait_path>::#ident(self, py, #args)
                }
            }
        };

        let mut forwarders_tokens = proc_macro2::TokenStream::new();
        let signature_owners = self.signature_owners();

        // Rule (a): this class's own members. Their idents come from the same
        // allocator that reserved the boilerplate, so they are collision-free.
        let own_trait_path = quote::quote! { #trait_ident };
        for (_py_name, fwds) in member_forwarders {
            for forwarder in fwds {
                emitted.insert(crate::syntax::naming::canonical_rust_name(
                    &forwarder.ident.to_string(),
                ));
                forwarders_tokens.extend(render(forwarder, &own_trait_path));
                signatures.push(Self::emitted_signature(
                    &signature_owners,
                    forwarder.signature.clone(),
                    &self.name,
                    vec![
                        crate::syntax::common::function_definition::MemberLocation::Inherent {
                            class: struct_ident.clone(),
                            delegate: Some(own_trait_path.clone()),
                        },
                    ],
                ));
            }
        }

        // Rule (b): consume candidate-local, nearest-first collision facts.
        for collision in &inherited_members.collisions {
            let name = &collision.name;
            let winner_base = &collision.winner;
            if let Some(selected) = selected {
                let winner_member = winner_base.join(&Path::from(Ident::from_py(name)));
                let lookup = self.name.join(&Path::from(Ident::from_py(name)));
                if !selected.retains(winner_base)
                    || !selected.retains(&winner_member)
                    || !selected.retains(&lookup)
                {
                    continue;
                }
            }
            let Some(winner_trait_path) = methods_trait_path(winner_base, local_types, enum_types)
            else {
                // A genuine multi-ancestor collision whose MRO-nearest declarer
                // does not resolve to a `*Methods` trait (it is an enum, a type-var, or
                // otherwise out of the generated scope), so no inherent forwarder can be
                // synthesized. The name stays ambiguous (E0034) for a caller importing the
                // other resolvable ancestors' traits. Surface it instead of dropping it
                // silently. Byte-neutral: `warn` only appends to the diagnostics vec.
                crate::report::warn(
                    diagnostics,
                    "class_diamond_winner_unresolved",
                    self.name.to_py(),
                    format!(
                        "Inherited member '{name}' of '{}' is declared by {} ancestors, but its MRO-nearest declarer '{}' is not a resolvable class trait (out of scope, an enum, or a type-var); no inherent forwarder is emitted, so calling `.{name}(...)` may be ambiguous across the other ancestors' `*Methods` traits.",
                        self.name, collision.declarer_count, winner_base,
                    ),
                );
                continue;
            };
            let winner_trait_tokens = quote::quote! { #winner_trait_path };
            let winner_members = validated.members.get(winner_base).ok_or_else(|| {
                crate::PyBindgenError::CodegenError(format!(
                    "inherited-member planning invariant violated: no validated signatures for winner '{}' of class '{}'",
                    winner_base, self.name
                ))
            })?;
            // Ordered ancestor validation already lowered these exact signatures in
            // the winner's owner-module annotation scope with descendant-relative
            // Rust paths. Reusing them preserves renames and avoids regenerating all
            // of the winner's members once for every colliding Python name.
            let Some((_, fwds)) = winner_members
                .iter()
                .find(|(member_name, _)| member_name == name)
            else {
                // The C3-nearest declarer carries this name as a NON-forwarding member
                // (a static/class method or constructor -- these live on the inherent
                // `impl`, not a `*Methods` trait, so there is nothing to delegate to).
                // Python's MRO binds the name there, shadowing the other ancestors'
                // instance members; but those still emit `impl *Methods for Self {}`, so
                // a caller importing two of them and writing `x.name(...)` hits an
                // ambiguity (E0034). Surface it instead of leaving the diamond silently
                // unresolved -- the call must go through the resolving type or a specific
                // trait, e.g. `<Winner>::name(...)`.
                crate::report::warn(
                    diagnostics,
                    "class_forwarder_winner_not_callable",
                    self.name.to_py(),
                    format!(
                        "Inherited member '{name}' of '{}' resolves by MRO to '{}', which declares it as a static/class method or constructor; no inherent forwarder is emitted, so calling `.{name}(...)` may be ambiguous across the other ancestors' `*Methods` traits. Call it through '{}' or the specific trait.",
                        self.name,
                        winner_base.name(),
                        winner_base.name(),
                    ),
                );
                continue;
            };
            for forwarder in fwds {
                let ident = forwarder.ident.to_string();
                if !emitted.insert(crate::syntax::naming::canonical_rust_name(&ident)) {
                    // An inherited name whose Rust ident already exists on the newtype
                    // (another forwarder or boilerplate). Skip rather than emit a
                    // duplicate inherent method (E0201).
                    crate::report::warn(
                        diagnostics,
                        "class_forwarder_ident_conflict",
                        self.name.to_py(),
                        format!(
                            "Inherited member '{name}' of '{}' maps to Rust identifier '{}', which is already defined on the wrapper; its inherent forwarder is skipped and the name must be called through an explicit trait, e.g. `<{} as {}Methods>::{}`.",
                            self.name,
                            forwarder.ident,
                            struct_ident,
                            winner_base.name(),
                            forwarder.ident,
                        ),
                    );
                    continue;
                }
                forwarders_tokens.extend(render(forwarder, &winner_trait_tokens));
                signatures.push(Self::emitted_signature(
                    &signature_owners,
                    forwarder.signature.clone(),
                    winner_base,
                    vec![
                        crate::syntax::common::function_definition::MemberLocation::Inherent {
                            class: struct_ident.clone(),
                            delegate: Some(winner_trait_tokens.clone()),
                        },
                    ],
                ));
            }
        }

        Ok(forwarders_tokens)
    }

    /// Detection-only counterpart to [`Self::inherent_forwarders`] rule (b), used when
    /// inherent forwarders are suppressed (`generate_inherent_forwarders = false`, the
    /// trait-only mode). No inherent method is emitted in that mode, so every name declared by two or
    /// more ancestors (resolved through the global `all_classes` registry, so cross-module
    /// diamonds count too) is ambiguous (E0034) for a consumer importing more than one
    /// ancestor `*Methods` trait and calling it on the concrete receiver. This walks the
    /// same ancestor-collision set and warns once per such name. Emits NO tokens -- it is a
    /// pure diagnostic pass, keeping the suppressed-forwarder output byte-identical.
    pub(super) fn detect_ambiguous_without_forwarders(
        &self,
        inherited_members: &InheritedMemberPlan,
        selected: Option<&SelectedMembers>,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) {
        for collision in &inherited_members.collisions {
            let name = &collision.name;
            if let Some(selected) = selected {
                let winner_member = collision.winner.join(&Path::from(Ident::from_py(name)));
                let lookup = self.name.join(&Path::from(Ident::from_py(name)));
                if !selected.retains(&collision.winner)
                    || !selected.retains(&winner_member)
                    || !selected.retains(&lookup)
                {
                    continue;
                }
            }
            crate::report::warn(
                diagnostics,
                "class_ambiguous_without_forwarders",
                self.name.to_py(),
                format!(
                    "Inherited member '{name}' of '{}' is declared by multiple ancestors, but inherent forwarders are disabled, so calling `.{name}(...)` on a '{}' is ambiguous (E0034) for a consumer importing more than one ancestor `*Methods` trait. Call it through a specific trait, e.g. `<{} as ...Methods>::{name}(...)`.",
                    self.name,
                    self.name.name(),
                    self.name.name(),
                ),
            );
        }
    }
}
