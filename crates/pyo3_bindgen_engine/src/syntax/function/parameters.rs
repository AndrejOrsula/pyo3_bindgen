//! Parameter finalization shared by the live and IR paths, plus callable name
//! allocation.

use super::{Function, FunctionType, MethodType, Parameter, ParameterKind, param_binding_suffix};
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::syntax::{Ident, ImportModeView, Path};

impl Function {
    /// Shared post-extraction parameter finalize/validate logic used by both
    /// [`Self::parse`] (live introspection) and [`Self::from_ir`] (external IR).
    ///
    /// This is pure string/struct logic with zero `pyo3` usage; the live-only
    /// method-type *inference* (which probes Python) stays in [`Self::parse`].
    #[must_use]
    pub(super) fn finalize_parameters(
        parameters: &mut Vec<Parameter>,
        typ: &mut FunctionType,
        name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Vec<Option<usize>> {
        let mut origins = (0..parameters.len()).map(Some).collect::<Vec<_>>();
        // A parameter literally named `_` must be RETAINED, not dropped: dropping
        // it before the receiver strip and positional emission shifts every subsequent
        // parameter's index, breaking positional call arity. Give each a distinct
        // synthetic name (`_arg{N}`) so it occupies its real position while remaining a
        // valid, non-clashing Rust identifier. Renaming (rather than stripping) here also
        // keeps the leading-receiver logic below correct, since the receiver is never a
        // `_` parameter.
        // Names already used by real (non-`_`) parameters, so a synthetic name can
        // never collide with one — e.g. a signature mixing `_` with a real parameter
        // literally named `_arg1` (both would otherwise become `_arg1` → E0415).
        let mut taken: rustc_hash::FxHashSet<String> = parameters
            .iter()
            .filter(|p| p.name.as_rs() != "r#_")
            .map(|p| p.name.as_rs().to_owned())
            .collect();
        for (index, param) in parameters.iter_mut().enumerate() {
            if param.name.as_rs() == "r#_" {
                let mut candidate = format!("_arg{index}");
                while !taken.insert(candidate.clone()) {
                    candidate.push('_');
                }
                // Keep the real Python name (`_`) reachable via `as_py()` -- it is the
                // actual keyword Python expects at the call site for a keyword-only
                // parameter -- while only the Rust-side binding identifier becomes the
                // synthetic, collision-free name. `Ident::from_rs` would clobber both
                // spellings with the synthetic name, so a keyword-only `_` parameter
                // would be sent to Python under the wrong keyword (raising
                // `TypeError: unexpected keyword argument`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }

        // Infer only genuinely unresolved methods. Explicit static/class methods may
        // legally name their first ordinary parameter `self`; descriptor inspection or
        // external IR already proved their method kind, so the spelling must not
        // override that stronger evidence.
        match &*typ {
            FunctionType::Method {
                typ:
                    MethodType::InstanceMethod
                    | MethodType::Constructor
                    | MethodType::Callable
                    | MethodType::StaticMethod
                    | MethodType::ClassMethod,
                ..
            } => {}
            FunctionType::Method {
                class_path,
                typ: MethodType::Unknown,
            } => {
                let class_path = class_path.clone();
                let first_parameter_is_positional = parameters.first().is_some_and(|parameter| {
                    matches!(
                        parameter.kind,
                        ParameterKind::PositionalOnly | ParameterKind::PositionalOrKeyword
                    )
                });
                match parameters.first().map(|p| p.name.as_rs()) {
                    // A leading `self` receiver -> instance method; the shared
                    // receiver-strip below removes it.
                    Some("r#self") if first_parameter_is_positional => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::InstanceMethod,
                        };
                    }
                    // A leading class/metaclass receiver -> class method by convention.
                    // `cls` is the ordinary spelling; `mcs`/`mcls`/`metacls` are the
                    // conventional metaclass-method receivers (e.g. stdlib
                    // `enum.EnumMeta`). Unlike a genuine `ClassMethod` (whose bound
                    // signature already omits the implicit class receiver), this one
                    // carries an explicit receiver parameter that must be stripped here.
                    // Classifying it as a static method instead -- the previous behavior
                    // -- would forward the receiver to Python as an ordinary positional
                    // argument, so every call would raise `TypeError` from the duplicated
                    // class receiver.
                    Some("cls" | "mcs" | "mcls" | "metacls") if first_parameter_is_positional => {
                        parameters.remove(0);
                        origins.remove(0);
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::ClassMethod,
                        };
                    }
                    _ => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::StaticMethod,
                        };
                    }
                }
            }
            FunctionType::Function | FunctionType::Closure => {
                if parameters.first().map(|p| p.name.as_rs()) == Some("r#self")
                    && [
                        ParameterKind::PositionalOnly,
                        ParameterKind::PositionalOrKeyword,
                    ]
                    .contains(&parameters[0].kind)
                {
                    crate::report::warn(
                        diagnostics,
                        "function_self_parameter_renamed",
                        name.to_py(),
                        format!(
                            "Function '{name}' has the first parameter named 'self', but is not marked as a method. The parameter is renamed to '__unknown_self__'."
                        ),
                    );
                    // Route the rename through the same collision-avoiding
                    // allocation as the `_` -> `_arg{N}` branch above. A parameter
                    // literally named `__unknown_self__` alongside this renamed
                    // receiver would otherwise share the binding `p___unknown_self__`
                    // (E0415: identifier bound more than once). `taken` already holds
                    // every other parameter's Rust name; the un-collided common case
                    // keeps the name `__unknown_self__` verbatim.
                    let mut candidate = String::from("__unknown_self__");
                    while !taken.insert(candidate.clone()) {
                        candidate.push('_');
                    }
                    parameters[0].name = Ident::from_rs(&candidate);
                    parameters[0].annotation = Type::Unknown;
                }
            }
        }

        // Hack: Reassign InstanceMethod with no parameter to StaticMethod
        // This should not be necessary as every InstanceMethod should have at least one parameter (self), but it does for certain complex Python modules
        if let FunctionType::Method {
            class_path,
            typ: MethodType::InstanceMethod,
        } = &*typ
        {
            if parameters.is_empty() {
                let class_path = class_path.clone();
                crate::report::warn(
                    diagnostics,
                    "method_static_fallback",
                    name.to_py(),
                    format!(
                        "Method '{name}' is marked as an instance method, but has no parameters. Changed to static method.",
                    ),
                );
                *typ = FunctionType::Method {
                    class_path,
                    typ: MethodType::StaticMethod,
                };
            }
        }

        // Skip the first parameter if it's an instance method (or `__init__`/`__call__`)
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
            ..
        } = &*typ
        {
            // Guard against malformed IR: a constructor/callable declared with no
            // parameters (the live path always includes the receiver) must not panic on
            // `Vec::remove(0)`.
            if !parameters.is_empty() {
                parameters.remove(0);
                origins.remove(0);
            }
        }

        // A remaining `self` is ambiguous only after stripping a receiver. Static and
        // class methods may legally use that spelling for an ordinary argument; their
        // generated Rust argument is prefixed with `p_` and remains valid.
        if matches!(
            &*typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
                ..
            }
        ) && parameters
            .iter()
            .any(|param| param.name.as_rs() == "r#self")
        {
            crate::report::warn(
                diagnostics,
                "method_self_parameters_replaced",
                name.to_py(),
                format!(
                    "Method '{name}' has a non-first parameter named 'self'. All parameters are replaced with '*args' and '**kwargs'.",
                ),
            );
            *parameters = vec![
                Parameter {
                    name: Ident::from_rs("args"),
                    kind: ParameterKind::VarPositional,
                    annotation: Type::PyTuple(vec![Type::Unknown]),
                    has_default: false,
                },
                Parameter {
                    name: Ident::from_rs("kwargs"),
                    kind: ParameterKind::VarKeyword,
                    annotation: Type::Optional(Box::new(Type::PyDict {
                        key_type: Box::new(Type::Unknown),
                        value_type: Box::new(Type::Unknown),
                    })),
                    has_default: false,
                },
            ];
            origins = vec![None; parameters.len()];
        }

        // Final pass, deliberately last: it must observe the parameter list exactly as
        // emitted, i.e. after the `_` -> `_arg{N}` renames, the `__unknown_self__`
        // rename, the leading-receiver strip and both wholesale `*args`/`**kwargs`
        // replacements above.
        //
        // rustc canonicalizes identifiers to NFC, so two parameters whose Rust spellings
        // differ only by Unicode normalization (`é` U+00E9 vs `e` + U+0301) bind the one
        // identifier `p_é` twice -> E0415 "identifier bound more than once". Real Python
        // source cannot produce such a pair (CPython NFKC-normalizes identifiers at
        // compile time, PEP 3131) and the external-IR path already rejects it in
        // `schema_validation::validate_function_parameters`, but a hand-assigned
        // `__signature__` can: `inspect.Parameter` validates its name with
        // `str.isidentifier()` alone, which does not normalize. Rename the later member
        // of each canonical collision so every binding stays unique.
        //
        // `canonical_rust_name` is the identity on ASCII, so an ASCII-only signature --
        // every real target -- allocates the same names it always did and the emitted
        // bytes are unchanged. The set is kept SEPARATE from `taken` above on purpose:
        // `canonical_rust_name` also strips `r#`, which would merge `r#self` into `self`
        // and perturb the existing `_arg{N}`/`__unknown_self__` allocation.
        let mut canonical_bindings: rustc_hash::FxHashSet<String> =
            rustc_hash::FxHashSet::default();
        for param in parameters.iter_mut() {
            let mut candidate = param_binding_suffix(&param.name).to_owned();
            let mut renamed = false;
            // Append to the `r#`-STRIPPED suffix, never to `as_rs()`: `r#self` + `_`
            // would yield `r#self_`, a raw spelling of a non-keyword, which is a
            // different identifier again and merely relocates the collision.
            while !canonical_bindings.insert(crate::syntax::naming::canonical_rust_name(&format!(
                "p_{candidate}"
            ))) {
                candidate.push('_');
                renamed = true;
            }
            if renamed {
                crate::report::warn(
                    diagnostics,
                    "function_parameter_binding_collision",
                    name.to_py(),
                    format!(
                        "Function '{name}' has parameters whose Rust bindings collide after Unicode normalization; parameter '{}' is bound as 'p_{candidate}'.",
                        param.name.as_py(),
                    ),
                );
                // Only the Rust-side spelling changes: `as_py()` must keep the exact
                // Python name, which is the keyword actually sent at the call site for a
                // keyword-only parameter (the same reason the `_` -> `_arg{N}` rename
                // above uses `with_rs_override` rather than `Ident::from_rs`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }
        origins
    }

    /// Allocate the ordinary callable name without lowering its annotations.
    /// Builder planning and real emission share this exact routine.
    pub(crate) fn allocate_names(
        &self,
        name_allocator: &mut crate::syntax::naming::NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
    ) -> Option<(syn::Ident, syn::Ident)> {
        self.allocate_names_with_override(name_allocator, diagnostics, import_mode, None)
    }

    #[must_use]
    pub(crate) fn allocate_names_with_override(
        &self,
        name_allocator: &mut crate::syntax::naming::NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
        rust_name_override: Option<&syn::Ident>,
    ) -> Option<(syn::Ident, syn::Ident)> {
        if let Some(ident) = rust_name_override {
            name_allocator.reserve_ident(ident);
            return Some((ident.clone(), ident.clone()));
        }
        let function_ident: syn::Ident = {
            let name = self.name.name();
            if let Some(ident) =
                crate::syntax::naming::rust_ident(name, crate::syntax::naming::SymbolKind::Function)
            {
                if matches!(self.typ, FunctionType::Function | FunctionType::Closure)
                    && name_allocator.is_generated(name)
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "function_generated_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Function '{}' conflicts with generated module support. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else if matches!(self.typ, FunctionType::Method { .. })
                    && (crate::syntax::naming::conflicts_with_inherent_class_method(name)
                        || (import_mode.uses_dedup_model()
                            && crate::syntax::naming::conflicts_with_root_trait_method(name)))
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "method_inherent_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Method '{}' conflicts with the generated inherent class API. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else {
                    if TryInto::<syn::Ident>::try_into(name).is_err() {
                        crate::report::warn(
                            diagnostics,
                            "function_invalid_ident_renamed",
                            self.name.to_py(),
                            format!(
                                "Function '{}' is an invalid Rust ident for a function name. Renamed to '{}'.",
                                self.name,
                                self.name
                                    .parent()
                                    .unwrap_or_default()
                                    .join(&Ident::from_rs(&ident.to_string()).into())
                            ),
                        );
                    }
                    ident
                }
            } else {
                crate::report::warn(
                    diagnostics,
                    "function_invalid_ident_skipped",
                    self.name.to_py(),
                    format!(
                        "Function '{}' is an invalid Rust ident for a function name. Renaming failed. Bindings will not be generated.",
                        self.name
                    ),
                );
                return None;
            }
        };
        let method_ident = match self.typ {
            FunctionType::Method {
                typ: MethodType::Callable,
                ..
            } => name_allocator.allocate("call"),
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            } => name_allocator.allocate("new"),
            _ => function_ident.clone(),
        };
        if !matches!(
            self.typ,
            FunctionType::Method {
                typ: MethodType::Unknown,
                ..
            }
        ) {
            name_allocator.record_resolution(self.name.name(), &method_ident);
        }
        Some((function_ident, method_ident))
    }
}
