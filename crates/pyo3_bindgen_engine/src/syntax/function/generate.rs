//! Callable emission: signature lowering, the call body, and the call-builder shape
//! (`Function::generate`).

use super::{
    Function, FunctionGenerationPolicy, FunctionType, MethodType, Parameter, ParameterKind,
    literal_spelling_has_local_shadow, param_binding_suffix,
};
use crate::annotation::{AnnotationFacts, CallableKind, CallableObservations};
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::syntax::{Forwarder, FunctionImplementation, Ident, ImportModeView, TraitMethod};
use crate::{Config, Result};
use proc_macro2::TokenStream;

struct LoweredFunctionSignature {
    param_idents: Vec<syn::Ident>,
    param_types: Vec<crate::typing::into_rs::LoweredType>,
    param_preprocessing: Vec<TokenStream>,
    return_type: crate::typing::into_rs::LoweredType,
    return_declared: bool,
    return_is_none: bool,
}

struct FunctionAssemblyContext<'a, 'mode> {
    diagnostics: &'a mut Vec<DomainDiagnostic>,
    import_mode: &'a ImportModeView<'mode>,
    call_builders: bool,
    signature_ordinal: Option<usize>,
}

impl Function {
    fn lower_signature(
        &self,
        local_types: &crate::syntax::LocalTypes,
        observations: Option<&CallableObservations>,
        explicit_none: bool,
        async_return_handle: bool,
    ) -> Result<LoweredFunctionSignature> {
        let param_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        // Lower each parameter once, then derive preprocessing from that finalized
        // decision. Re-resolving the original annotation here can cross a selected
        // alias/namespace boundary and leave the body conversion inconsistent with
        // the emitted signature.
        let param_types: Vec<_> = self
            .parameters
            .iter()
            .map(|param| {
                let observation = observations.and_then(|observed| {
                    observed
                        .bindings
                        .iter()
                        .find(|binding| binding.rust_name == param.name.as_rs())
                        .and_then(|binding| binding.original)
                        .and_then(|index| observed.parameters.get(index))
                        .map(|parameter| &parameter.annotation)
                });
                let none_value =
                    observation.is_some_and(AnnotationFacts::is_none_value_declaration);
                let declared = explicit_none
                    && (none_value
                        || (matches!(&param.annotation, Type::PyNone)
                            && observation.is_some_and(AnnotationFacts::is_parsed_declaration)));
                let typed_numpy_spelling =
                    observation.and_then(AnnotationFacts::typed_numpy_spelling);
                let literal_union_spelling =
                    observation.and_then(AnnotationFacts::literal_union_spelling);
                let literal_union_fallback =
                    observation.and_then(AnnotationFacts::literal_union_fallback);
                let annotation = if none_value {
                    Type::PyNone
                } else if local_types.typed_numpy() {
                    typed_numpy_spelling.map_or_else(
                        || param.annotation.clone(),
                        |spelling| {
                            Type::from_typed_numpy_spelling(spelling)
                                .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                        },
                    )
                } else {
                    param.annotation.clone()
                };
                if let Some(spelling) = literal_union_spelling.filter(|spelling| {
                    local_types.literal_unions_enabled()
                        && !literal_spelling_has_local_shadow(spelling, local_types)
                }) {
                    match crate::typing::literal_union::parse_static(spelling) {
                        Ok(plan) if plan.uses_helper() => {
                            let ident = local_types
                                .literal_union_helper(plan.clone())
                                .expect("enabled literal unions allocate a module helper");
                            annotation.into_rs_literal_union_observed(
                                local_types,
                                &ident,
                                &plan,
                                true,
                            )
                        }
                        Err(reason) => {
                            let lowered = if declared {
                                annotation
                                    .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                            } else {
                                annotation.into_rs_borrowed_observed(local_types)
                            };
                            Type::mark_literal_union_fallback(lowered, reason)
                        }
                        Ok(_) => {
                            if declared {
                                annotation
                                    .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                            } else {
                                annotation.into_rs_borrowed_observed(local_types)
                            }
                        }
                    }
                } else if local_types.literal_unions_enabled() {
                    if let Some(reason) = literal_union_fallback {
                        let lowered = if declared {
                            annotation
                                .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                        } else {
                            annotation.into_rs_borrowed_observed(local_types)
                        };
                        Type::mark_literal_union_fallback(lowered, reason)
                    } else if declared {
                        annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
                    } else {
                        annotation.into_rs_borrowed_observed(local_types)
                    }
                } else if declared {
                    annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
                } else {
                    annotation.into_rs_borrowed_observed(local_types)
                }
            })
            .collect();
        let param_preprocessing: Vec<TokenStream> = self
            .parameters
            .iter()
            .zip(param_idents.iter())
            .zip(param_types.iter())
            .map(|((param, param_ident), lowered)| {
                lowered
                    .decision
                    .preprocess_borrowed(param_ident, param.kind == ParameterKind::VarKeyword)
            })
            .collect();
        let return_none_value = observations.is_some_and(|observed| {
            AnnotationFacts::is_none_value_declaration(&observed.return_annotation)
        });
        let return_observed = observations.map(|observed| &observed.return_annotation);
        let return_declared = explicit_none
            && (return_none_value
                || (matches!(&self.return_annotation, Type::PyNone)
                    && return_observed.is_some_and(AnnotationFacts::is_parsed_declaration)));
        let typed_numpy_spelling = return_observed.and_then(AnnotationFacts::typed_numpy_spelling);
        let literal_union_spelling =
            return_observed.and_then(AnnotationFacts::literal_union_spelling);
        let literal_union_fallback =
            return_observed.and_then(AnnotationFacts::literal_union_fallback);
        let return_annotation = if async_return_handle {
            Type::PyAny
        } else if return_none_value {
            Type::PyNone
        } else if local_types.typed_numpy() {
            typed_numpy_spelling.map_or_else(
                || self.return_annotation.clone(),
                |spelling| {
                    Type::from_typed_numpy_spelling(spelling)
                        .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                },
            )
        } else {
            self.return_annotation.clone()
        };
        let return_is_none = matches!(&return_annotation, Type::PyNone);
        let return_type = if let Some(spelling) = literal_union_spelling.filter(|spelling| {
            local_types.literal_unions_enabled()
                && !literal_spelling_has_local_shadow(spelling, local_types)
        }) {
            match crate::typing::literal_union::parse_static(spelling) {
                Ok(plan) if plan.uses_helper() => {
                    let ident = local_types
                        .literal_union_helper(plan.clone())
                        .expect("enabled literal unions allocate a module helper");
                    return_annotation.into_rs_literal_union_observed(
                        local_types,
                        &ident,
                        &plan,
                        false,
                    )
                }
                Err(reason) => {
                    let lowered = if return_declared {
                        return_annotation
                            .into_rs_owned_observed_with_explicit_none(local_types, true)
                    } else {
                        return_annotation.into_rs_owned_observed(local_types)
                    };
                    Type::mark_literal_union_fallback(lowered, reason)
                }
                Ok(_) => {
                    if return_declared {
                        return_annotation
                            .into_rs_owned_observed_with_explicit_none(local_types, true)
                    } else {
                        return_annotation.into_rs_owned_observed(local_types)
                    }
                }
            }
        } else if local_types.literal_unions_enabled() {
            if let Some(reason) = literal_union_fallback {
                let lowered = if return_declared {
                    return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
                } else {
                    return_annotation.into_rs_owned_observed(local_types)
                };
                Type::mark_literal_union_fallback(lowered, reason)
            } else if return_declared {
                return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
            } else {
                return_annotation.into_rs_owned_observed(local_types)
            }
        } else if return_declared {
            return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
        } else {
            return_annotation.into_rs_owned_observed(local_types)
        };
        Ok(LoweredFunctionSignature {
            param_idents,
            param_types,
            param_preprocessing,
            return_type,
            return_declared,
            return_is_none,
        })
    }

    fn call_arguments(&self, function_dispatcher: &TokenStream) -> Result<TokenStream> {
        let positional_args_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .filter(|param| {
                [
                    ParameterKind::PositionalOnly,
                    ParameterKind::PositionalOrKeyword,
                ]
                .contains(&param.kind)
            })
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_positional_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarPositional)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_positional_args =
            !positional_args_idents.is_empty() || var_positional_args_ident.is_some();
        let positional_args = if let Some(var_positional_args_ident) =
            var_positional_args_ident.as_ref()
        {
            if positional_args_idents.is_empty() {
                quote::quote! {
                    #var_positional_args_ident
                }
            } else {
                let n_args_fixed = positional_args_idents.len();
                quote::quote! {
                    {
                        let mut __internal__args = ::std::vec::Vec::with_capacity(#n_args_fixed + ::pyo3::types::PyTupleMethods::len(#var_positional_args_ident));
                        __internal__args.extend([#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*]);
                        __internal__args.extend(::pyo3::types::PyTupleMethods::iter(#var_positional_args_ident).map(|__internal__arg| __internal__arg.into_any()));
                        ::pyo3::types::PyTuple::new(
                            py,
                            __internal__args,
                        )?
                    }
                }
            }
        } else if positional_args_idents.is_empty() {
            quote::quote! {
                ()
            }
        } else {
            quote::quote! {
                ::pyo3::types::PyTuple::new(
                    py,
                    [#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*],
                )?
            }
        };
        let keyword_args: Vec<&Parameter> = self
            .parameters
            .iter()
            .filter(|param| param.kind == ParameterKind::KeywordOnly)
            .collect();
        let keyword_args_names: Vec<&str> = keyword_args
            .iter()
            .map(|param| param.name.as_py())
            .collect();
        let keyword_args_idents: Vec<syn::Ident> = keyword_args
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_keyword_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarKeyword)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_keyword_args = !keyword_args_idents.is_empty() || var_keyword_args_ident.is_some();
        let keyword_args = if let Some(var_keyword_args_ident) = var_keyword_args_ident.as_ref() {
            if keyword_args_idents.is_empty() {
                quote::quote! {
                    #var_keyword_args_ident
                }
            } else {
                quote::quote! {
                    {
                        let __internal__kwargs =
                            ::pyo3::types::PyDictMethods::copy(&#var_keyword_args_ident)?;
                        #(
                            if ::pyo3::types::PyDictMethods::contains(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, #keyword_args_names),
                            )? {
                                return ::std::result::Result::Err(
                                    ::pyo3::exceptions::PyTypeError::new_err(
                                        ::std::format!(
                                            "got multiple values for keyword argument '{}'",
                                            #keyword_args_names,
                                        ),
                                    ),
                                );
                            }
                            ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                        )*
                        __internal__kwargs
                    }
                }
            }
        } else if keyword_args_idents.is_empty() {
            quote::quote! {
                ::pyo3::types::PyDict::new(py)
            }
        } else {
            quote::quote! {
                {
                    let __internal__kwargs = ::pyo3::types::PyDict::new(py);
                    #(
                        ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                    )*
                    __internal__kwargs
                }
            }
        };
        let call = if let FunctionType::Method {
            typ: MethodType::Constructor | MethodType::Callable,
            ..
        } = &self.typ
        {
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call(#function_dispatcher, #positional_args, ::core::option::Option::Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call1(#function_dispatcher, #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call0(#function_dispatcher)
                }
            }
        } else {
            let method_name = self.name.name().as_py();
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args, ::core::option::Option::Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method1(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method0(#function_dispatcher, ::pyo3::intern!(py, #method_name))
                }
            }
        };

        Ok(call)
    }

    fn assemble(
        &self,
        function_ident: syn::Ident,
        method_ident: syn::Ident,
        lowered: LoweredFunctionSignature,
        mut impl_fn: TokenStream,
        context: FunctionAssemblyContext<'_, '_>,
    ) -> Result<FunctionImplementation> {
        use crate::syntax::common::function_definition::{MemberKind, Signature, SignatureResult};
        let FunctionAssemblyContext {
            diagnostics,
            import_mode,
            call_builders,
            signature_ordinal,
        } = context;
        let LoweredFunctionSignature {
            param_idents,
            param_types,
            param_preprocessing,
            return_type,
            return_declared,
            return_is_none,
        } = lowered;
        let sized_receiver = matches!(
            self.typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            }
        ) && param_types
            .iter()
            .any(crate::syntax::common::function_definition::lowered_type_is_impl_trait);
        let receiver_bound =
            sized_receiver.then(|| quote::quote!(where Self: ::core::marker::Sized));
        let crate::syntax::PyLifetime {
            generics: py_generics,
            lifetime: py_lifetime,
        } = crate::syntax::PyLifetime::for_uses(
            param_types
                .iter()
                // Constructors return `Self` rather than the lowered result.
                .chain(
                    (!matches!(
                        self.typ,
                        FunctionType::Method {
                            typ: MethodType::Constructor,
                            ..
                        }
                    ))
                    .then_some(&return_type),
                )
                .map(|lowered| &lowered.tokens),
        );
        let fn_contract = match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod,
                ..
            } => {
                quote::quote! {
                    fn #function_ident #py_generics(
                        &self,
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type> #receiver_bound
                }
            }
            FunctionType::Method {
                typ: MethodType::Callable,
                ..
            } => {
                let call_fn_ident = &method_ident;
                quote::quote! {
                    fn #call_fn_ident #py_generics(
                        &self,
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type> #receiver_bound
                }
            }
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            } => {
                let new_fn_ident = &method_ident;
                quote::quote! {
                    pub fn #new_fn_ident #py_generics(
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<Self>
                }
            }
            _ => {
                quote::quote! {
                    pub fn #function_ident #py_generics(
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
        };
        impl_fn.extend(fn_contract.clone());

        // Function body (function dispatcher)
        let function_dispatcher = match &self.typ {
            FunctionType::Function | FunctionType::Closure => import_mode.resolve(
                &self
                    .name
                    .parent()
                    .expect("a module-level function path includes its module"),
            )?,
            FunctionType::Method {
                class_path,
                typ: MethodType::ClassMethod | MethodType::StaticMethod | MethodType::Constructor,
            } => import_mode.resolve(class_path)?,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                // External-IR path: the body becomes a trait *default* method, where
                // `Self` is generic, so reach the handle via the synthetic root trait
                // accessor instead of the concrete inherent `self.bind(py)`.
                if import_mode.uses_dedup_model() {
                    quote::quote! {
                        self.__pyo3_obj().bind(py)
                    }
                } else {
                    quote::quote! {
                        self.bind(py)
                    }
                }
            }
            FunctionType::Method {
                typ: MethodType::Unknown,
                ..
            } => {
                crate::report::warn(
                    diagnostics,
                    "method_unknown_type_skipped",
                    self.name.to_py(),
                    format!(
                        "Method '{}' has an unknown type. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(FunctionImplementation::empty_method());
            }
        };
        // The instance/callable dispatcher already evaluates to `&Bound<PyAny>`
        // (`self.bind(py)` / `self.__pyo3_obj().bind(py)`), so the `.as_any()` the call sites
        // would otherwise append is an identity no-op. Only the module/class/static
        // dispatchers -- an imported module or type handle -- need the widening, so apply it
        // once here rather than emitting a redundant `.as_any()` on every instance call.
        let function_dispatcher = if matches!(
            &self.typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            }
        ) {
            function_dispatcher
        } else {
            quote::quote! { #function_dispatcher.as_any() }
        };

        let call = self.call_arguments(&function_dispatcher)?;
        // PyO3 deliberately has no FromPyObject implementation for unit. Check the
        // Python result directly so only the singleton None is accepted.
        let return_conversion = if return_declared
            && return_is_none
            && !matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::Constructor,
                    ..
                }
            ) {
            quote::quote! {
                let __pyo3_bindgen_result = #call?;
                if ::pyo3::types::PyAnyMethods::is_none(&__pyo3_bindgen_result) {
                    ::std::result::Result::Ok(())
                } else {
                    ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                        "expected Python None for an explicitly declared None return",
                    ))
                }
            }
        } else {
            quote::quote! {
                ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                    &#call?
                )?)
            }
        };
        // Function body
        impl_fn.extend(quote::quote! {
            {
                #(#param_preprocessing)*
                #return_conversion
            }
        });

        let forwarder_params = quote::quote! { #(#param_idents: #param_types),* };
        let forwarder_args = quote::quote! { #(#param_idents),* };
        let forwarder_return = return_type.tokens.clone();
        let signature = std::rc::Rc::new(Signature {
            call_builder: call_builders.then(|| crate::syntax::call_builder::CallShape {
                parameters: self
                    .parameters
                    .iter()
                    .zip(param_preprocessing)
                    .map(
                        |(parameter, preprocessing)| crate::syntax::call_builder::CallParameter {
                            python_name: parameter.name.as_py().to_owned(),
                            kind: parameter.kind,
                            has_default: parameter.has_default,
                            preprocessing,
                        },
                    )
                    .collect(),
                dispatcher: function_dispatcher,
                method: self.name.name().as_py().to_owned(),
                receiver: matches!(
                    self.typ,
                    FunctionType::Method {
                        typ: MethodType::InstanceMethod | MethodType::Callable,
                        ..
                    }
                ),
                direct: matches!(
                    self.typ,
                    FunctionType::Method {
                        typ: MethodType::Constructor | MethodType::Callable,
                        ..
                    }
                ),
            }),
            member: self.name.clone(),
            kind: MemberKind::Callable(match &self.typ {
                FunctionType::Function => CallableKind::Function,
                FunctionType::Closure => CallableKind::Closure,
                FunctionType::Method { .. } => CallableKind::Method,
            }),
            ident: method_ident.clone(),
            receiver: matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::InstanceMethod | MethodType::Callable,
                    ..
                }
            ),
            signature_ordinal,
            parameters: param_idents.into_iter().zip(param_types).collect(),
            result: if matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::Constructor,
                    ..
                }
            ) {
                SignatureResult::Constructor
            } else {
                SignatureResult::Lowered(return_type)
            },
        });

        Ok(match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                if import_mode.uses_dedup_model() {
                    // External-IR path: the full method (with body) becomes a
                    // default-bodied trait method; the per-type impl stays empty.
                    // The newtype also gets an inherent forwarder to this trait
                    // method, so a call resolves unambiguously regardless of which
                    // ancestor `*Methods` traits the caller has in scope.
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: impl_fn,
                        impl_fn: TokenStream::new(),
                        forwarders: vec![Forwarder {
                            ident: method_ident,
                            params: forwarder_params,
                            args: forwarder_args,
                            return_type: forwarder_return,
                            signature: signature.clone(),
                        }],
                        signatures: vec![signature],
                    })
                } else {
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: quote::quote! { #fn_contract ; },
                        impl_fn,
                        forwarders: Vec::new(),
                        signatures: vec![signature],
                    })
                }
            }
            _ => FunctionImplementation::Function(impl_fn, vec![signature]),
        })
    }
}

impl Function {
    pub(crate) fn generate(
        &self,
        cfg: &Config,
        name_allocator: &mut crate::syntax::naming::NameAllocator,
        local_types: &crate::syntax::LocalTypes,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportModeView<'_>,
        policy: FunctionGenerationPolicy<'_>,
    ) -> Result<FunctionImplementation> {
        let FunctionGenerationPolicy {
            call_builders,
            explicit_none,
            observations,
            signature_ordinal,
            rust_name_override,
            async_return_handle,
        } = policy;
        let mut impl_fn = TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function signature
        let Some((function_ident, method_ident)) = self.allocate_names_with_override(
            name_allocator,
            diagnostics,
            import_mode,
            rust_name_override.as_ref(),
        ) else {
            return Ok(FunctionImplementation::empty_function());
        };
        let LoweredFunctionSignature {
            param_idents,
            param_types,
            param_preprocessing,
            return_type,
            return_declared,
            return_is_none,
        } = self.lower_signature(
            local_types,
            observations,
            explicit_none,
            async_return_handle,
        )?;
        self.assemble(
            function_ident,
            method_ident,
            LoweredFunctionSignature {
                param_idents,
                param_types,
                param_preprocessing,
                return_type,
                return_declared,
                return_is_none,
            },
            impl_fn,
            FunctionAssemblyContext {
                diagnostics,
                import_mode,
                call_builders,
                signature_ordinal,
            },
        )
    }
}
