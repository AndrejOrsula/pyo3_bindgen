use super::{FunctionImplementation, Ident, ImportMode, Path, TraitMethod};
use crate::{typing::Type, Config, Result};
use pyo3::prelude::*;
use rustc_hash::FxHashMap as HashMap;
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Property {
    pub name: Path,
    owner: PropertyOwner,
    is_mutable: bool,
    annotation: Type,
    setter_annotation: Type,
    docstring: Option<String>,
    setter_docstring: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PropertyOwner {
    Module,
    Class,
}

impl Property {
    pub fn parse(
        _cfg: &Config,
        property: &pyo3::Bound<pyo3::types::PyAny>,
        name: Path,
        owner: PropertyOwner,
    ) -> Result<Self> {
        let py = property.py();

        // Extract the type of the property
        let typ = property.get_type();

        // Do not extract the docstring of the property, because it would point to the docstring of the type/class itself, not this property
        let mut docstring = None;

        // Determine the mutability and type of the property
        let (is_mutable, annotation, setter_annotation);
        let mut setter_docstring = None;
        match owner {
            PropertyOwner::Module => {
                is_mutable = true;
                annotation = Type::try_from(typ)?;
                setter_annotation = annotation.clone();
                docstring.clone_from(&setter_docstring);
            }
            PropertyOwner::Class => {
                let signature = py
                    .import(pyo3::intern!(py, "inspect"))?
                    .getattr(pyo3::intern!(py, "signature"))?;

                if let Ok(getter) = property.getattr(pyo3::intern!(py, "fget")) {
                    // Extract the annotation from the return of the function (if available)
                    if let Ok(function_signature) = signature.call1((&getter,)) {
                        annotation = {
                            let return_annotation = function_signature
                                .getattr(pyo3::intern!(py, "return_annotation"))?;
                            if return_annotation
                                .is(&function_signature.getattr(pyo3::intern!(py, "empty"))?)
                            {
                                Type::Unknown
                            } else {
                                return_annotation.try_into()?
                            }
                        };
                    } else {
                        annotation = Type::try_from(typ)?;
                    }

                    // Update the docstring if it is empty
                    if docstring.is_none() {
                        docstring = {
                            let docstring =
                                getter.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
                            if docstring.is_empty() || docstring == "None" {
                                None
                            } else {
                                Some(docstring)
                            }
                        };
                    }
                } else {
                    annotation = Type::try_from(typ)?;
                }

                match property.getattr(pyo3::intern!(py, "fset")) {
                    Ok(setter) if !setter.is_none() => {
                        is_mutable = true;

                        // Extract the annotation from the parameter of the function (if available)
                        if let Ok(function_signature) = signature.call1((&setter,)) {
                            setter_annotation = {
                                let param = function_signature
                                    .getattr(pyo3::intern!(py, "parameters"))?
                                    .call_method0(pyo3::intern!(py, "values"))?
                                    .try_iter()?
                                    .nth(1)
                                    .transpose()?;
                                if let Some(param) = param {
                                    let annotation =
                                        param.getattr(pyo3::intern!(py, "annotation"))?;
                                    if annotation.is(&param.getattr(pyo3::intern!(py, "empty"))?) {
                                        Type::Unknown
                                    } else {
                                        annotation.try_into()?
                                    }
                                } else {
                                    Type::Unknown
                                }
                            };
                        } else {
                            setter_annotation = Type::Unknown;
                        }

                        setter_docstring = {
                            let docstring =
                                setter.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
                            if docstring.is_empty() || docstring == "None" {
                                None
                            } else {
                                Some(docstring)
                            }
                        };

                        if docstring.is_none() {
                            // Update the getter docstring to match setter docstring if it is still empty
                            docstring.clone_from(&setter_docstring);
                        } else if setter_docstring.is_none() {
                            // Otherwise, update the setter docstring to match the getter docstring if it is still empty
                            setter_docstring.clone_from(&docstring);
                        }
                    }
                    _ => {
                        is_mutable = false;
                        setter_annotation = Type::Unknown;
                        setter_docstring = None;
                    }
                }
            }
        }

        Ok(Self {
            name,
            owner,
            is_mutable,
            annotation,
            setter_annotation,
            docstring,
            setter_docstring,
        })
    }

    /// Construct a [`Property`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings: no
    /// `inspect.signature()`, no `fget`/`fset` probing.
    pub fn from_ir(
        _cfg: &Config,
        ir: &crate::schema::PropertyIr,
        owner: PropertyOwner,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let is_mutable = !ir.readonly;
        let annotation = Type::from_str(&ir.py_type)?;
        let setter_annotation =
            Type::from_str(ir.setter_type.as_deref().unwrap_or(ir.py_type.as_str()))?;
        let docstring = ir.docstring.clone();
        let setter_docstring = ir.setter_docstring.clone();

        Ok(Self {
            name,
            owner,
            is_mutable,
            annotation,
            setter_annotation,
            docstring,
            setter_docstring,
        })
    }

    /// Whether the getter or setter type references a collection-protocol type that
    /// lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_collection(&self) -> bool {
        self.annotation.mentions_collection() || self.setter_annotation.mentions_collection()
    }

    pub fn generate(
        &self,
        cfg: &Config,
        scoped_function_idents: &[&Ident],
        local_types: &HashMap<Path, Path>,
        import_mode: &ImportMode,
    ) -> Result<FunctionImplementation> {
        Ok(match self.owner {
            PropertyOwner::Module => {
                let mut functions = proc_macro2::TokenStream::new();

                // Getter
                let impl_fn = self
                    .generate_getter(cfg, scoped_function_idents, local_types, import_mode)?
                    .impl_fn;
                functions.extend(quote::quote! { pub #impl_fn });

                // Setter (if mutable)
                if self.is_mutable {
                    let impl_fn = self
                        .generate_setter(cfg, scoped_function_idents, local_types, import_mode)?
                        .impl_fn;
                    functions.extend(quote::quote! { pub #impl_fn });
                }

                FunctionImplementation::Function(functions)
            }
            PropertyOwner::Class => {
                let mut trait_fn = proc_macro2::TokenStream::new();
                let mut impl_fn = proc_macro2::TokenStream::new();

                // Getter
                let getter =
                    self.generate_getter(cfg, scoped_function_idents, local_types, import_mode)?;
                trait_fn.extend(getter.trait_fn);
                impl_fn.extend(getter.impl_fn);

                // Setter (if mutable)
                if self.is_mutable {
                    let setter = self.generate_setter(
                        cfg,
                        scoped_function_idents,
                        local_types,
                        import_mode,
                    )?;
                    trait_fn.extend(setter.trait_fn);
                    impl_fn.extend(setter.impl_fn);
                }

                FunctionImplementation::Method(TraitMethod { trait_fn, impl_fn })
            }
        })
    }

    pub fn generate_getter(
        &self,
        cfg: &Config,
        scoped_function_idents: &[&Ident],
        local_types: &HashMap<Path, Path>,
        import_mode: &ImportMode,
    ) -> Result<TraitMethod> {
        let mut trait_fn = proc_macro2::TokenStream::new();
        let mut impl_fn = proc_macro2::TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function
        let function_ident: syn::Ident = {
            let name = self.name.name();
            if let Ok(ident) = name.try_into() {
                if scoped_function_idents.contains(&name)
                    || crate::config::FORBIDDEN_FUNCTION_NAMES.contains(&name.as_py())
                {
                    let getter_name = Ident::from_py(&format!("get_{}", name.as_py()));
                    if scoped_function_idents.contains(&&getter_name)
                        || crate::config::FORBIDDEN_FUNCTION_NAMES.contains(&getter_name.as_py())
                    {
                        return Ok(TraitMethod::empty());
                    } else {
                        getter_name.try_into()?
                    }
                } else {
                    ident
                }
            } else {
                let getter_name = Ident::from_py(&format!("get_{}", name.as_py()));
                if scoped_function_idents.contains(&&getter_name)
                    || crate::config::FORBIDDEN_FUNCTION_NAMES.contains(&getter_name.as_py())
                {
                    return Ok(TraitMethod::empty());
                } else {
                    getter_name.try_into()?
                }
            }
        };
        let param_name = self.name.name().as_py();
        let param_type = self.annotation.clone().into_rs_owned(local_types);
        match &self.owner {
            PropertyOwner::Module => {
                let import =
                    import_mode.resolve(&self.name.parent().unwrap_or_else(|| unreachable!()));
                impl_fn.extend(quote::quote! {
                    fn #function_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                    ) -> ::pyo3::PyResult<#param_type> {
                        ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                            &::pyo3::types::PyAnyMethods::getattr(#import.as_any(), ::pyo3::intern!(py, #param_name))?
                        )?)
                    }
                });
            }
            PropertyOwner::Class => {
                let param_name = self.name.name().as_py();
                // External-IR path: emit the getter as a *default-bodied* trait method
                // reaching the handle generically via the synthetic root accessor
                // (`Self` is generic in a default body); leave the per-type impl empty.
                let is_ir = import_mode.is_static();
                let obj_access = if is_ir {
                    quote::quote! { self.__pyo3_obj().bind(py) }
                } else {
                    quote::quote! { self.bind(py) }
                };
                let method = quote::quote! {
                    fn #function_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                    ) -> ::pyo3::PyResult<#param_type> {
                        ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                            &::pyo3::types::PyAnyMethods::getattr(#obj_access, ::pyo3::intern!(py, #param_name))?
                        )?)
                    }
                };
                if is_ir {
                    // Move the (already-emitted) docstring into the trait, then append
                    // the default-bodied method.
                    trait_fn.extend(std::mem::take(&mut impl_fn));
                    trait_fn.extend(method);
                } else {
                    trait_fn.extend(quote::quote! {
                        fn #function_ident<'py>(
                            &self,
                            py: ::pyo3::marker::Python<'py>,
                        ) -> ::pyo3::PyResult<#param_type>;
                    });
                    impl_fn.extend(method);
                }
            }
        }

        Ok(TraitMethod { trait_fn, impl_fn })
    }

    pub fn generate_setter(
        &self,
        cfg: &Config,
        scoped_function_idents: &[&Ident],
        local_types: &HashMap<Path, Path>,
        import_mode: &ImportMode,
    ) -> Result<TraitMethod> {
        let mut trait_fn = proc_macro2::TokenStream::new();
        let mut impl_fn = proc_macro2::TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.setter_docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function
        let function_ident: syn::Ident = {
            let setter_name = Ident::from_py(&format!("set_{}", self.name.name().as_py()));
            if scoped_function_idents.contains(&&setter_name)
                || crate::config::FORBIDDEN_FUNCTION_NAMES.contains(&setter_name.as_py())
            {
                return Ok(TraitMethod::empty());
            } else {
                setter_name.try_into()?
            }
        };
        let param_name = self.name.name().as_py();
        // Use the setter's own annotation (the live path derives it from `fset`; the IR
        // path from `setter_type`, falling back to the getter type when absent) so the
        // accepted value type matches the property's actual setter, not the getter.
        let param_preprocessing = self.setter_annotation.preprocess_borrowed(
            &syn::Ident::new("p_value", proc_macro2::Span::call_site()),
            local_types,
            // A property setter value is never the synthetic `**kwargs` parameter.
            false,
        );
        let param_type = self.setter_annotation.clone().into_rs_borrowed(local_types);
        match &self.owner {
            PropertyOwner::Module => {
                let import =
                    import_mode.resolve(&self.name.parent().unwrap_or_else(|| unreachable!()));
                impl_fn.extend(quote::quote! {
                    fn #function_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                        p_value: #param_type,
                    ) -> ::pyo3::PyResult<()> {
                        #param_preprocessing
                        ::pyo3::types::PyAnyMethods::setattr(#import.as_any(), ::pyo3::intern!(py, #param_name), p_value)
                    }
                });
            }
            PropertyOwner::Class => {
                // External-IR path: emit the setter as a *default-bodied* trait method
                // (see the getter above); leave the per-type impl empty.
                let is_ir = import_mode.is_static();
                let obj_access = if is_ir {
                    quote::quote! { self.__pyo3_obj().bind(py) }
                } else {
                    quote::quote! { self.bind(py) }
                };
                let method = quote::quote! {
                    fn #function_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                        p_value: #param_type,
                    ) -> ::pyo3::PyResult<()> {
                        #param_preprocessing
                        ::pyo3::types::PyAnyMethods::setattr(#obj_access, ::pyo3::intern!(py, #param_name), p_value)
                    }
                };
                if is_ir {
                    trait_fn.extend(std::mem::take(&mut impl_fn));
                    trait_fn.extend(method);
                } else {
                    trait_fn.extend(quote::quote! {
                        fn #function_ident<'py>(
                            &self,
                            py: ::pyo3::marker::Python<'py>,
                            p_value: #param_type,
                        ) -> ::pyo3::PyResult<()>;
                    });
                    impl_fn.extend(method);
                }
            }
        }

        Ok(TraitMethod { trait_fn, impl_fn })
    }
}
