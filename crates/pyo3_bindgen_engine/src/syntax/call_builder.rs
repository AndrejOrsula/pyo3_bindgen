//! Call assembly from the ordinary signature's already-lowered types.

use super::common::function_definition::{Signature, SignatureResult};
use super::function::ParameterKind;
use crate::typing::Type;
use crate::typing::into_rs::Mapping;
use crate::{PyBindgenError, Result};
use proc_macro2::TokenStream;
use quote::quote;

#[derive(Debug, Clone)]
pub(crate) struct CallParameter {
    pub(crate) python_name: String,
    pub(crate) kind: ParameterKind,
    pub(crate) has_default: bool,
    pub(crate) preprocessing: TokenStream,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BuilderParameter {
    pub(crate) python_name: String,
    pub(crate) kind: ParameterKind,
    pub(crate) has_default: bool,
    pub(crate) required: bool,
}

impl CallParameter {
    fn required(&self) -> bool {
        !self.has_default
            && !matches!(
                self.kind,
                ParameterKind::VarPositional | ParameterKind::VarKeyword
            )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CallShape {
    pub(crate) parameters: Vec<CallParameter>,
    pub(crate) dispatcher: TokenStream,
    pub(crate) method: String,
    pub(crate) receiver: bool,
    pub(crate) direct: bool,
}

pub(crate) struct BuilderParts {
    pub(crate) definition: TokenStream,
    pub(crate) declaration: TokenStream,
    pub(crate) body: TokenStream,
    pub(crate) params: TokenStream,
    pub(crate) args: TokenStream,
    pub(crate) result: TokenStream,
    pub(crate) setters: Vec<syn::Ident>,
}

#[derive(Clone, Copy)]
pub(crate) enum BuilderObservation {
    CodeOnly,
    RecordManifestObservations,
}

pub(crate) fn name_stem(ident: &syn::Ident) -> String {
    let name = ident.to_string();
    if let Some(stripped) = name.strip_prefix("r#") {
        stripped.to_owned()
    } else {
        name
    }
}

impl CallShape {
    /// Number of retained private observation nodes for one emitted builder.
    ///
    /// The caller charges this before allocating or cloning the corresponding
    /// observation vectors. Optional parameters are exactly the setters emitted
    /// by [`Self::emit`], including any allocator collision suffixes.
    pub(crate) fn builder_observation_nodes(&self, location_count: usize) -> usize {
        let setter_count = self
            .parameters
            .iter()
            .filter(|parameter| !parameter.required())
            .count();
        1usize
            .saturating_add(self.parameters.len())
            .saturating_add(setter_count)
            .saturating_add(location_count)
    }

    pub(crate) fn builder_parameters(&self) -> Vec<BuilderParameter> {
        self.parameters
            .iter()
            .map(|parameter| BuilderParameter {
                python_name: parameter.python_name.clone(),
                kind: parameter.kind,
                has_default: parameter.has_default,
                required: parameter.required(),
            })
            .collect()
    }

    pub(crate) fn emit(
        &self,
        signature: &Signature,
        builder: &syn::Ident,
        entry: &syn::Ident,
        class: Option<&syn::Ident>,
        observation: BuilderObservation,
    ) -> Result<BuilderParts> {
        if self.parameters.len() != signature.parameters.len() {
            return Err(PyBindgenError::CodegenError(
                "call-builder signature shape mismatch".into(),
            ));
        }
        let result = match &signature.result {
            SignatureResult::Lowered(value) => value.tokens.clone(),
            SignatureResult::Constructor => {
                let class = class.ok_or_else(|| {
                    PyBindgenError::CodegenError(
                        "constructor builder has no containing class".into(),
                    )
                })?;
                quote!(#class)
            }
            SignatureResult::Setter => {
                return Err(PyBindgenError::CodegenError(
                    "property setters have no call builder".into(),
                ));
            }
        };
        let explicit_none_result = matches!(
            &signature.result,
            SignatureResult::Lowered(value)
                if matches!(&value.decision.input, Type::PyNone)
                    && matches!(value.decision.resolution.mapping, Mapping::Direct)
        );
        let required = signature
            .parameters
            .iter()
            .zip(&self.parameters)
            .filter(|(_, parameter)| parameter.required())
            .collect::<Vec<_>>();
        let required_params = required
            .iter()
            .map(|((ident, typ), _)| quote!(#ident: #typ));
        let required_args = required.iter().map(|((ident, _), _)| ident);
        let params = quote!(#(#required_params),*);
        let args = quote!(#(#required_args),*);
        let preprocessing = required
            .iter()
            .map(|(_, parameter)| &parameter.preprocessing);
        let fields = signature.parameters.iter().map(|(ident, _)| {
            quote! {
                #ident: ::std::option::Option<::pyo3::Bound<'py, ::pyo3::types::PyAny>>
            }
        });
        let initializers = signature.parameters.iter().zip(&self.parameters).map(|((ident, _), parameter)| {
            if parameter.required() {
                quote!(#ident: ::std::option::Option::Some(::pyo3::IntoPyObjectExt::into_bound_py_any(#ident, py)?))
            } else {
                quote!(#ident: ::std::option::Option::None)
            }
        });
        let dispatcher = &self.dispatcher;
        let receiver_field = self.receiver.then(|| {
            quote! {
                __pyo3_receiver: ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
            }
        });
        let receiver_init = self.receiver.then(|| {
            quote! {
                __pyo3_receiver: (#dispatcher).clone(),
            }
        });
        let receiver_arg = self.receiver.then(|| quote!(&self,));
        let receiver_bound = (self.receiver
            && required.iter().any(|((_, lowered), _)| {
                super::common::function_definition::lowered_type_is_impl_trait(lowered)
            }))
        .then(|| quote!(where Self: ::core::marker::Sized));
        let declaration = quote! {
            fn #entry<'py>(#receiver_arg py: ::pyo3::Python<'py>, #params)
                -> ::pyo3::PyResult<#builder<'py>> #receiver_bound
        };
        let body = quote! {
            #(#preprocessing)*
            ::std::result::Result::Ok(#builder {
                __pyo3_py: py,
                #receiver_init
                #(#initializers),*
            })
        };
        let mut setters = TokenStream::new();
        let mut setter_names = super::naming::NameAllocator::default();
        setter_names.reserve_ident(&syn::parse_quote!(call));
        let mut emitted_setters = Vec::new();
        let setter_parameters = signature.parameters.iter().zip(&self.parameters);
        for ((ident, typ), parameter) in setter_parameters {
            if parameter.required() {
                continue;
            }
            let name = name_stem(ident);
            let name = name.strip_prefix("p_").unwrap_or(&name);
            let setter = setter_names.allocate(&format!("with_{name}"));
            if matches!(observation, BuilderObservation::RecordManifestObservations) {
                emitted_setters.push(setter.clone());
            }
            let preprocessing = &parameter.preprocessing;
            let mut docs = format!(
                "Supply Python argument {:?}. Replaces a previous supplied value. Conversion can execute Python now; leaving this setter unused omits the argument.",
                parameter.python_name
            );
            if parameter.kind == ParameterKind::VarKeyword {
                docs.push_str(" None supplies an empty keyword dictionary.");
            }
            setters.extend(quote! {
                #[doc = #docs]
                pub fn #setter(mut self, #ident: #typ) -> ::pyo3::PyResult<Self> {
                    let py = self.__pyo3_py;
                    #preprocessing
                    self.#ident = ::std::option::Option::Some(::pyo3::IntoPyObjectExt::into_bound_py_any(#ident, py)?);
                    ::std::result::Result::Ok(self)
                }
            });
        }
        let raw_keywords = signature
            .parameters
            .iter()
            .zip(&self.parameters)
            .find(|(_, parameter)| parameter.kind == ParameterKind::VarKeyword)
            .map(|((ident, _), _)| ident);
        let keywords = raw_keywords.map_or_else(|| quote!(::pyo3::types::PyDict::new(py)), |ident| quote! {
            if let ::std::option::Option::Some(value) = self.#ident {
                ::pyo3::types::PyDictMethods::copy(&value.cast_into::<::pyo3::types::PyDict>()?)?
            } else {
                ::pyo3::types::PyDict::new(py)
            }
        });
        let variadic = signature
            .parameters
            .iter()
            .zip(&self.parameters)
            .find(|(_, parameter)| parameter.kind == ParameterKind::VarPositional)
            .map(|((ident, _), _)| ident);
        let variadic_prepare = variadic.map_or_else(|| quote!(let __pyo3_has_variadic = false;), |ident| quote! {
            let __pyo3_variadic = self.#ident.map(|value| value.cast_into::<::pyo3::types::PyTuple>()).transpose()?;
            let __pyo3_has_variadic = __pyo3_variadic.as_ref().is_some_and(|value| ::pyo3::types::PyTupleMethods::len(value) != 0);
        });
        let variadic_append = variadic.map(|_| {
            quote! {
                if let ::std::option::Option::Some(values) = __pyo3_variadic {
                    __pyo3_args.extend(::pyo3::types::PyTupleMethods::iter(&values));
                }
            }
        });
        let mut packing = TokenStream::new();
        let packing_parameters = signature.parameters.iter().zip(&self.parameters);
        for ((ident, _), parameter) in packing_parameters {
            let name = &parameter.python_name;
            let collision = raw_keywords.map(|_| quote! {
                if ::pyo3::types::PyDictMethods::contains(&__pyo3_kwargs, #name)? {
                    return ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                        ::std::format!("got multiple values for keyword argument '{}'", #name)));
                }
            });
            let omitted = format!(
                "argument {name:?} must be supplied before nonempty variadic positional arguments"
            );
            match parameter.kind {
                ParameterKind::PositionalOnly => packing.extend(quote! {
                    if let ::std::option::Option::Some(value) = self.#ident {
                        if __pyo3_positional_gap {
                            return ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err("cannot supply a positional-only argument after an omitted positional-only slot"));
                        }
                        __pyo3_args.push(value);
                    } else {
                        if __pyo3_has_variadic {
                            return ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(#omitted));
                        }
                        __pyo3_positional_gap = true;
                    }
                }),
                ParameterKind::PositionalOrKeyword => packing.extend(quote! {
                    if let ::std::option::Option::Some(value) = self.#ident {
                        #collision
                        if __pyo3_has_variadic {
                            __pyo3_args.push(value);
                        } else {
                            ::pyo3::types::PyDictMethods::set_item(&__pyo3_kwargs, #name, value)?;
                        }
                    } else if __pyo3_has_variadic {
                        return ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(#omitted));
                    }
                }),
                ParameterKind::KeywordOnly => packing.extend(quote! {
                    if let ::std::option::Option::Some(value) = self.#ident {
                        #collision
                        ::pyo3::types::PyDictMethods::set_item(&__pyo3_kwargs, #name, value)?;
                    }
                }),
                ParameterKind::VarPositional | ParameterKind::VarKeyword => (),
            }
        }
        let target = if self.receiver {
            quote!(&self.__pyo3_receiver)
        } else {
            dispatcher.clone()
        };
        let method = &self.method;
        let call = if self.direct {
            quote!(::pyo3::types::PyAnyMethods::call(#target, __pyo3_args, ::std::option::Option::Some(&__pyo3_kwargs)))
        } else {
            quote!(::pyo3::types::PyAnyMethods::call_method(#target, ::pyo3::intern!(py, #method), __pyo3_args, ::std::option::Option::Some(&__pyo3_kwargs)))
        };
        let result_conversion = if explicit_none_result {
            quote! {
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
            quote! {
                ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(&#call?)?)
            }
        };
        let docs = format!(
            "Attachment-bound arguments for {}. Unused setters omit arguments; supplied None for a named Optional stays Python None. Defaults and the callable are resolved by call. Conversions may execute Python in the entry point or setters.",
            signature.member
        );
        let definition = quote! {
            #[doc = #docs]
            pub struct #builder<'py> {
                __pyo3_py: ::pyo3::Python<'py>,
                #receiver_field
                #(#fields),*
            }
            impl<'py> #builder<'py> {
                #setters
                /// Invoke the current Python callable, using Python's current defaults.
                /// Nonempty variadic positional arguments require every preceding positional slot.
                pub fn call(self) -> ::pyo3::PyResult<#result> {
                    let py = self.__pyo3_py;
                    let __pyo3_kwargs = #keywords;
                    #variadic_prepare
                    let mut __pyo3_args = ::std::vec::Vec::<::pyo3::Bound<'py, ::pyo3::types::PyAny>>::new();
                    let mut __pyo3_positional_gap = false;
                    #packing
                    #variadic_append
                    let __pyo3_args = ::pyo3::types::PyTuple::new(py, __pyo3_args)?;
                    #result_conversion
                }
            }
        };
        Ok(BuilderParts {
            definition,
            declaration,
            body,
            params,
            args,
            result: quote!(#builder<'py>),
            setters: emitted_setters,
        })
    }
}
