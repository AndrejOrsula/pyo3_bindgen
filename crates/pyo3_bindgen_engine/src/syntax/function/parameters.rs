//! Parameter finalization shared by the live and IR paths, plus callable name
//! allocation.

use super::{Function, FunctionType, MethodType, Parameter, ParameterKind, param_binding_suffix};
use crate::report;
use crate::report::DomainDiagnostic;
use crate::syntax::naming::{NameAllocator, SymbolKind};
use crate::syntax::{Ident, ImportModeView, Path, naming};
use crate::typing::Type;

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
        // Retain `_` in its positional slot, renaming it to avoid shifting call
        // arity. Reserve real names too, so an existing `_argN` cannot collide.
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
                // Preserve Python's keyword `_`; only the Rust binding gets renamed.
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
                    // The shared receiver strip removes leading `self`.
                    Some("r#self") if first_parameter_is_positional => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::InstanceMethod,
                        };
                    }
                    // `cls` and conventional metaclass spellings carry an explicit
                    // receiver here; unlike inspected classmethods, strip it to avoid
                    // forwarding a duplicate class argument to Python.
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
                    report::warn(
                        diagnostics,
                        "function_self_parameter_renamed",
                        name.to_py(),
                        format!(
                            "Function '{name}' has the first parameter named 'self', but is not marked as a method. The parameter is renamed to '__unknown_self__'."
                        ),
                    );
                    // Share collision avoidance with `_` renames; a real
                    // `__unknown_self__` would otherwise bind the same Rust identifier.
                    let mut candidate = String::from("__unknown_self__");
                    while !taken.insert(candidate.clone()) {
                        candidate.push('_');
                    }
                    parameters[0].name = Ident::from_rs(&candidate);
                    parameters[0].annotation = Type::Unknown;
                }
            }
        }

        // Malformed or unusual signatures can mark a zero-parameter method as an instance method.
        if let FunctionType::Method {
            class_path,
            typ: MethodType::InstanceMethod,
        } = &*typ
        {
            if parameters.is_empty() {
                let class_path = class_path.clone();
                report::warn(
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

        // Static and class methods may use `self` as an ordinary argument.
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
            report::warn(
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

        // Keep this pass last so it sees emitted parameters after renames, receiver
        // removal and variadic replacement. rustc NFC-normalizes identifiers; a custom
        // `__signature__` can contain names that collide after normalization even though
        // CPython source and external IR reject them. ASCII names remain unchanged.
        // Use a separate set: canonicalization strips `r#`, which would alter earlier
        // `_arg{N}` and `__unknown_self__` allocation if shared with `taken`.
        let mut canonical_bindings: rustc_hash::FxHashSet<String> =
            rustc_hash::FxHashSet::default();
        for param in parameters.iter_mut() {
            let mut candidate = param_binding_suffix(&param.name).to_owned();
            let mut renamed = false;
            // Append to the raw-prefix-stripped suffix; `r#self_` is a different identifier.
            while !canonical_bindings.insert(naming::canonical_rust_name(&format!("p_{candidate}")))
            {
                candidate.push('_');
                renamed = true;
            }
            if renamed {
                report::warn(
                    diagnostics,
                    "function_parameter_binding_collision",
                    name.to_py(),
                    format!(
                        "Function '{name}' has parameters whose Rust bindings collide after Unicode normalization; parameter '{}' is bound as 'p_{candidate}'.",
                        param.name.as_py(),
                    ),
                );
                // Keep the Python name for keyword calls; change only the Rust binding.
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
        name_allocator: &mut NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
    ) -> Option<(syn::Ident, syn::Ident)> {
        self.allocate_names_with_override(name_allocator, diagnostics, import_mode, None)
    }

    #[must_use]
    pub(crate) fn allocate_names_with_override(
        &self,
        name_allocator: &mut NameAllocator,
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
            if let Some(ident) = naming::rust_ident(name, SymbolKind::Function) {
                if matches!(self.typ, FunctionType::Function | FunctionType::Closure)
                    && name_allocator.is_generated(name)
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    report::warn(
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
                    && (naming::conflicts_with_inherent_class_method(name)
                        || (import_mode.uses_dedup_model()
                            && naming::conflicts_with_root_trait_method(name)))
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    report::warn(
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
                        report::warn(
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
                report::warn(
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
