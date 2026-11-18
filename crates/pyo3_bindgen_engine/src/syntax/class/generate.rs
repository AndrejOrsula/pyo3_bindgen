//! Class emission: the newtype, its `*Methods` trait, and the trait, upcast, and
//! conversion impls.

#[path = "prepare.rs"]
mod prepare;

use super::{BuilderNames, Class, InheritedMemberPlan};
use crate::annotation::AnnotationFacts;
use crate::report::DomainDiagnostic;
use crate::syntax::common::function_definition::{BuilderDecision, EmittedSignature};
use crate::syntax::naming::NameAllocator;
use crate::syntax::selected::ClassRenderInputs;
use crate::syntax::{ImportModeView, LocalTypes, Path, SelectedMembers};
use crate::{Config, Result};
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
                let inputs = ClassRenderInputs {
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
