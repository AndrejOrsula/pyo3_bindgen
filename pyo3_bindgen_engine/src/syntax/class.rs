use super::{
    AttributeVariant, Function, FunctionImplementation, FunctionType, Ident, MethodType, Path,
    Property, PropertyOwner, TraitMethod,
};
use crate::{report::GenerationDiagnostic, Config, Result};
use itertools::Itertools;
use pyo3::prelude::*;
use rustc_hash::FxHashMap as HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Class {
    pub name: Path,
    // subclasses: Vec<Class>,
    methods: Vec<Function>,
    properties: Vec<Property>,
    docstring: Option<String>,
}

impl Class {
    pub fn parse(
        cfg: &Config,
        class: &pyo3::Bound<pyo3::types::PyType>,
        name: Path,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<Self> {
        let py = class.py();

        // Initialize lists for all members of the class
        // let mut subclasses = Vec::new();
        let mut methods = Vec::new();
        let mut properties = Vec::new();

        // Extract the list of all attribute names in the module.
        let attr_names = class
            .dir()?
            .iter()
            .map(|attr_name| Ident::from_py(&attr_name.to_string()))
            .unique()
            .collect_vec();

        for attr_name in attr_names {
            // TODO: Try to first access the attribute via __dict__ because Python's descriptor protocol might change the attributes obtained via getattr()
            //       - For example, classmethod and staticmethod are converted to method/function
            //       - However, this might also change some of the parsing and it would need to be fixed
            let Ok(attr) = class.getattr(attr_name.as_py()) else {
                let attr_name_full = name.join(&attr_name.clone().into());
                crate::report::warn(
                    diagnostics,
                    "class_attribute_inaccessible",
                    attr_name_full.to_py(),
                    format!(
                        "Cannot get attribute '{attr_name}' of '{name}' even though it is listed in its `__dir__`. Bindings will not be generated.",
                    ),
                );
                continue;
            };

            let attr_module = Path::from_py(
                &attr
                    .getattr(pyo3::intern!(py, "__module__"))
                    .map(|a| a.to_string())
                    .unwrap_or_default(),
            );
            let attr_type = attr.get_type();

            if !(cfg.is_attr_allowed(&attr_name, &attr_module, &attr_type)
                || ["__init__", "__call__"].contains(&attr_name.as_py()))
            {
                continue;
            }

            let attr_name_full = name.join(&attr_name.clone().into());
            match AttributeVariant::determine(py, &attr, &attr_type, &attr_module, &name, false)? {
                AttributeVariant::Import => {
                    crate::report::warn(
                        diagnostics,
                        "class_import_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Imports in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::Module => {
                    crate::report::warn(
                        diagnostics,
                        "class_submodule_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Submodules in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated.",
                        ),
                    );
                }
                AttributeVariant::Class => {
                    // let subclass = Self::parse(cfg, attr.cast()?, attr_name_full)?;
                    // subclasses.push(subclass);
                    crate::report::warn(
                        diagnostics,
                        "class_subclass_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Subclasses in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated.",
                        ),
                    );
                }
                AttributeVariant::Function | AttributeVariant::Method => {
                    let method = Function::parse(
                        cfg,
                        &attr,
                        attr_name_full,
                        FunctionType::Method {
                            class_path: name.clone(),
                            typ: match attr_name.as_py() {
                                "__init__" => MethodType::Constructor,
                                "__call__" => MethodType::Callable,
                                _ => MethodType::Unknown,
                            },
                        },
                        diagnostics,
                    )?;
                    methods.push(method);
                }
                AttributeVariant::Closure => {
                    crate::report::warn(
                        diagnostics,
                        "class_closure_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Closures are not supported in classes: '{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::TypeVar => {
                    crate::report::warn(
                        diagnostics,
                        "class_type_var_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "TypeVars are not supported in classes: '{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::Property => {
                    let property =
                        Property::parse(cfg, &attr, attr_name_full, PropertyOwner::Class)?;
                    properties.push(property);
                }
            }
        }

        // Extract the docstring of the class
        let docstring = {
            let docstring = class.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        Ok(Self {
            name,
            // subclasses,
            methods,
            properties,
            docstring,
        })
    }

    pub fn generate(
        &self,
        cfg: &Config,
        local_types: &HashMap<Path, Path>,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<proc_macro2::TokenStream> {
        let mut output = proc_macro2::TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                output.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Generate the struct
        let struct_ident: syn::Ident = {
            let name = self.name.name();
            if let Ok(ident) = name.try_into() {
                ident
            } else {
                // Sanitize the struct name
                let new_name = Ident::from_py(&format!(
                    "s_{}",
                    name.as_py().replace(|c: char| !c.is_alphanumeric(), "_")
                ));
                if let Ok(sanitized_ident) = new_name.clone().try_into() {
                    crate::report::warn(
                        diagnostics,
                        "class_invalid_ident_renamed",
                        self.name.to_py(),
                        format!(
                            "Struct '{}' is an invalid Rust ident for a struct name. Renamed to '{}'.",
                            self.name,
                            self.name.parent().unwrap_or_default().join(&new_name.into())
                        ),
                    );
                    sanitized_ident
                } else {
                    crate::report::warn(
                        diagnostics,
                        "class_invalid_ident_skipped",
                        self.name.to_py(),
                        format!(
                            "Struct '{}' is an invalid Rust ident for a struct name. Renaming failed. Bindings will not be generated.",
                            self.name
                        ),
                    );
                    return Ok(proc_macro2::TokenStream::new());
                }
            }
        };
        let object_name = self.name.to_py();
        let object_import = pyo3::Python::attach(|py| self.name.import_quote(py));
        output.extend(quote::quote! {
            #[derive(Debug)]
            pub struct #struct_ident {
                obj: ::pyo3::Py<::pyo3::types::PyAny>,
            }

            #[automatically_derived]
            impl #struct_ident {
                pub fn from_py_any<'py>(
                    obj: ::pyo3::Bound<'py, ::pyo3::types::PyAny>,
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

                pub fn bind<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.obj.bind(py)
                }

                pub fn as_any<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                    self.bind(py)
                }

                pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                    Self {
                        obj: self.obj.clone_ref(py),
                    }
                }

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

        // Get the names of all methods to avoid name clashes
        let mut scoped_function_idents = self
            .methods
            .iter()
            .map(|method| method.name.name())
            .collect::<Vec<_>>();

        // Generate the struct implementation blocks
        let mut struct_impl = proc_macro2::TokenStream::new();
        let mut method_defs = proc_macro2::TokenStream::new();
        let mut method_impls = proc_macro2::TokenStream::new();
        // Methods
        self.methods
            .iter()
            .map(|method| method.generate(cfg, &scoped_function_idents, local_types, diagnostics))
            .try_for_each(|def| {
                match def? {
                    FunctionImplementation::Function(impl_fn) => {
                        struct_impl.extend(impl_fn);
                    }
                    FunctionImplementation::Method(TraitMethod { trait_fn, impl_fn }) => {
                        method_defs.extend(trait_fn);
                        method_impls.extend(impl_fn);
                    }
                }
                Result::Ok(())
            })?;
        // Properties
        {
            let mut scoped_function_idents_extra = Vec::with_capacity(2);
            if self.methods.iter().any(|method| {
                matches!(
                    method.typ,
                    FunctionType::Method {
                        typ: MethodType::Constructor,
                        ..
                    }
                )
            }) {
                scoped_function_idents_extra.push(Ident::from_py("new"));
            }
            if self.methods.iter().any(|method| {
                matches!(
                    method.typ,
                    FunctionType::Method {
                        typ: MethodType::Callable,
                        ..
                    }
                )
            }) {
                scoped_function_idents_extra.push(Ident::from_py("call"));
            }
            scoped_function_idents.extend(scoped_function_idents_extra.iter());
            self.properties
                .iter()
                .map(|property| property.generate(cfg, &scoped_function_idents, local_types))
                .try_for_each(|def| {
                    match def? {
                        FunctionImplementation::Function(impl_fn) => {
                            struct_impl.extend(impl_fn);
                        }
                        FunctionImplementation::Method(TraitMethod { trait_fn, impl_fn }) => {
                            method_defs.extend(trait_fn);
                            method_impls.extend(impl_fn);
                        }
                    }
                    Result::Ok(())
                })?;
        }

        // Add the implementation block for the struct
        output.extend(quote::quote! {
            #[automatically_derived]
            impl #struct_ident {
                #struct_impl
            }
        });

        // Add the trait and implementation block for bounded struct
        let trait_ident: syn::Ident =
            Ident::from_py(&format!("{struct_ident}Methods")).try_into()?;
        let struct_ident_str = struct_ident.to_string();
        output.extend(quote::quote! {
            /// These methods are defined on the owning Python object wrapper.
            #[doc(alias = #struct_ident_str)]
            #[automatically_derived]
            pub trait #trait_ident {
                #method_defs
            }
            #[automatically_derived]
            impl #trait_ident for #struct_ident {
                #method_impls
            }
        });

        Ok(output)
    }
}
