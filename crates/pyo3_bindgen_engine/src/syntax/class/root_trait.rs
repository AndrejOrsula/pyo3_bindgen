//! Shared external-IR infrastructure emitted once per generation: the universal root
//! trait, the type-marker trait, the runtime type resolver, and the collection wrapper.

use crate::syntax::lint_allowance;

/// Name of the synthetic, language-neutral universal base trait emitted once per
/// generation on the external-IR path (see [`generate_root_trait`]).
///
/// It is the common base of every generated Python-object newtype (modelling the
/// language/runtime universal object base). The name is deliberately **generic**:
/// no domain/framework concept appears in it.
pub(crate) const ROOT_TRAIT_NAME: &str = "PyObjectBase";

/// Name of the generic type-marker trait emitted once per generation on the
/// external-IR path (see [`generate_root_trait`]).
///
/// Each newtype implements it to expose its registered Python class name plus the
/// unchecked wrap/unwrap of the underlying handle, powering the generic
/// upcast/downcast machinery. The name is deliberately **generic**.
pub(crate) const PY_TYPE_MARKER_NAME: &str = "PyTypeMarker";

/// Name of the generic free helper that resolves a dotted Python class path
/// (e.g. `"pkg.sub.Class"`) to its runtime type object. Emitted once per
/// generation on the external-IR path, alongside the marker/root traits.
pub(crate) const RESOLVE_PY_TYPE_FN_NAME: &str = "__pyo3_bindgen_resolve_py_type";

/// Name of the generic, homogeneous collection-protocol wrapper struct emitted by
/// [`generate_collection_wrapper`] on the external-IR path -- but only when a
/// collection type is actually used (see `Codegen::has_any_collection`), so a
/// class-only crate never carries it.
///
/// A collection property (`Type::Collection`, lowered in `typing::into_rs`) binds
/// to `PyCollection<Element>`. The name is deliberately **generic**: it models any
/// Python `__len__`/`__iter__`/`__getitem__` container, with no domain concept.
/// `typing::into_rs` references it via a dedicated module-relative support path
/// carried by `LocalTypes`, separate from user-defined Python type names.
pub(crate) const COLLECTION_WRAPPER_NAME: &str = "PyCollection";

/// Emit the shared, language-neutral infrastructure declared once per generation on
/// the external-IR path: the synthetic universal base trait ([`ROOT_TRAIT_NAME`]),
/// the generic type-marker trait ([`PY_TYPE_MARKER_NAME`]), and the dotted-path →
/// runtime-type-object helper ([`RESOLVE_PY_TYPE_FN_NAME`]).
///
/// * The root trait exposes the wrapped Python handle via `__pyo3_obj()` so that the
///   per-class `*Methods` traits can carry their members as **default-bodied**
///   methods reaching the handle generically (`self.__pyo3_obj().bind(py)`); it also
///   carries the generic checked-downcast default methods and the shared
///   handle accessors `bind`/`as_any`.
/// * The marker trait records each newtype's registered Python class name and the
///   unchecked wrap/unwrap used by the zero-cost upcast impls and the
///   downcast rewrapping, plus the shared `clone_ref` wrapper
///   boilerplate, whose default body needs both `Self: Sized` and the handle
///   accessor -- hence the [`ROOT_TRAIT_NAME`] supertrait bound.
///
/// `bind`, `as_any` and `clone_ref` are emitted ONCE here as `#[inline]` default
/// methods instead of once per generated newtype's inherent `impl` block. Consumers
/// must therefore have the root/marker trait in scope to call them; both are `pub`
/// at the generated root.
///
/// `into_py_any` is deliberately NOT hoisted: pyo3's
/// `IntoPyObjectExt` has a blanket `impl<T: IntoPyObject> IntoPyObjectExt for T`
/// that supplies a same-named method, so a trait-level `into_py_any` would make
/// `wrapper.into_py_any()` ambiguous (E0034) for any consumer that imports
/// `IntoPyObjectExt`. Per this crate's doctrine (see the E0034 note in
/// `Class::generate`), name ambiguity is resolved by INHERENT methods, never at the
/// trait layer -- an inherent method takes resolution precedence over every
/// same-named trait method -- so `into_py_any` stays a per-class inherent method
/// under both models. Generic code over the marker trait uses `__into_obj`, which
/// is exactly what the old default body forwarded to. `from_py_any` likewise stays
/// per-class: it names the concrete class and its runtime import.
///
/// All three live at the generated root, so the default-method bodies reference the
/// marker trait and the helper by their (root-scoped) bare names.
pub(crate) fn generate_root_trait(nested_classes: bool) -> proc_macro2::TokenStream {
    let trait_ident = quote::format_ident!("{}", ROOT_TRAIT_NAME);
    let marker_ident = quote::format_ident!("{}", PY_TYPE_MARKER_NAME);
    let resolve_fn = quote::format_ident!("{}", RESOLVE_PY_TYPE_FN_NAME);
    let expected_type = if nested_classes {
        quote::quote! { <U as #marker_ident>::__resolve_py_type(py)? }
    } else {
        quote::quote! { #resolve_fn(py, <U as #marker_ident>::PY_CLASS)? }
    };
    let nested_marker_items = nested_classes.then(|| {
        quote::quote! {
            #[doc = "Actual Python module containing this class, when it is nested."]
            const PY_MODULE: &'static ::core::primitive::str = "";
            #[doc = "Attribute path from `PY_MODULE` to this class, when it is nested."]
            const PY_ATTR: &'static ::core::primitive::str = "";
            #[doc = "Resolve this class by importing its real module and following attributes."]
            fn __resolve_py_type<'py>(
                py: ::pyo3::marker::Python<'py>,
            ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
                if Self::PY_MODULE.is_empty() {
                    #resolve_fn(py, Self::PY_CLASS)
                } else {
                    let mut value = py.import(Self::PY_MODULE)?.into_any();
                    for attribute in Self::PY_ATTR.split('.') {
                        value = ::pyo3::types::PyAnyMethods::getattr(
                            value.as_any(),
                            attribute,
                        )?;
                    }
                    ::std::result::Result::Ok(value)
                }
            }
        }
    });
    let allowance = lint_allowance();
    quote::quote! {
        #allowance
        #[doc = "Synthetic universal base trait of every generated Python-object newtype."]
        #[doc = ""]
        #[doc = "Exposes the wrapped Python handle so default-bodied accessor/method"]
        #[doc = "traits can reach it generically. Also provides generic checked"]
        #[doc = "downcasts to any concrete newtype. Emitted once per generation."]
        pub trait #trait_ident {
            #[doc = "Borrow the wrapped Python object handle."]
            fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny>;

            #[doc = "Borrow the wrapped Python object, bound to `py`."]
            #[inline]
            fn bind<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
            ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                self.__pyo3_obj().bind(py)
            }

            #[doc = "Borrow the wrapped Python object as an untyped `PyAny`."]
            #[inline]
            fn as_any<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
            ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                self.bind(py)
            }

            #[doc = "Checked downcast to a concrete newtype `U` via `isinstance`."]
            #[doc = ""]
            #[doc = "Returns `Ok(Some(U))` when the wrapped object is an instance of"]
            #[doc = "`U`'s Python class, `Ok(None)` otherwise."]
            fn try_downcast<U: #marker_ident>(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<::std::option::Option<U>>
            where
                Self: ::core::marker::Sized,
            {
                let expected_type = #expected_type;
                let obj = self.__pyo3_obj().bind(py);
                if ::pyo3::types::PyAnyMethods::is_instance(obj, expected_type.as_any())? {
                    ::std::result::Result::Ok(::std::option::Option::Some(
                        <U as #marker_ident>::__from_obj(self.__pyo3_obj().clone_ref(py)),
                    ))
                } else {
                    ::std::result::Result::Ok(::std::option::Option::None)
                }
            }

            #[doc = "Checked downcast to a concrete newtype `U`, erroring on mismatch."]
            #[doc = ""]
            #[doc = "Like [`try_downcast`](Self::try_downcast) but maps a type mismatch"]
            #[doc = "to a Python `TypeError`."]
            fn downcast<U: #marker_ident>(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<U>
            where
                Self: ::core::marker::Sized,
            {
                match self.try_downcast::<U>(py)? {
                    ::std::option::Option::Some(value) => ::std::result::Result::Ok(value),
                    ::std::option::Option::None => ::std::result::Result::Err(
                        ::pyo3::exceptions::PyTypeError::new_err(
                            "checked downcast failed: object is not an instance of the target Python class",
                        ),
                    ),
                }
            }
        }

        #allowance
        #[doc = "Generic type marker for every generated Python-object newtype."]
        #[doc = ""]
        #[doc = "Records the registered Python class name and the unchecked"]
        #[doc = "wrap/unwrap of the underlying handle, powering the zero-cost upcast"]
        #[doc = "impls and the checked downcasts. Emitted once per generation."]
        pub trait #marker_ident: ::core::marker::Sized + #trait_ident {
            #[doc = "Fully-qualified, dotted Python class name of this newtype."]
            const PY_CLASS: &'static ::core::primitive::str;
            #nested_marker_items
            #[doc = "Wrap a Python handle as this newtype without any type check."]
            fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self;
            #[doc = "Unwrap this newtype back into its underlying Python handle."]
            fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny>;

            #[doc = "Clone this newtype, sharing the underlying Python object."]
            #[inline]
            fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                Self::__from_obj(self.__pyo3_obj().clone_ref(py))
            }
        }

        #allowance
        #[doc = "Resolve a dotted Python class path to its runtime type object."]
        #[doc = ""]
        #[doc = "Imports the module prefix (everything before the final `.`) and"]
        #[doc = "`getattr`s the final segment. Generic helper emitted once per"]
        #[doc = "generation; powers the checked downcasts on [`PyObjectBase`]."]
        pub fn #resolve_fn<'py>(
            py: ::pyo3::marker::Python<'py>,
            py_class: &::core::primitive::str,
        ) -> ::pyo3::PyResult<::pyo3::Bound<'py, ::pyo3::types::PyAny>> {
            match py_class.rsplit_once('.') {
                ::std::option::Option::Some((module_path, attr)) => {
                    let module = py.import(module_path)?;
                    ::std::result::Result::Ok(
                        ::pyo3::types::PyAnyMethods::getattr(module.as_any(), attr)?,
                    )
                }
                ::std::option::Option::None => {
                    ::std::result::Result::Ok(py.import(py_class)?.into_any())
                }
            }
        }
    }
}

/// Generic `PyCollection<T>` wrapper, emitted once per generation (external-IR path)
/// only when a collection-protocol type is actually used -- a class-only IR would
/// otherwise carry it as dead code.
pub(crate) fn generate_collection_wrapper() -> proc_macro2::TokenStream {
    let collection_ident = quote::format_ident!("{}", COLLECTION_WRAPPER_NAME);
    let allowance = lint_allowance();
    quote::quote! {
        #allowance
        #[doc = "Lazy, typed view over an opaque Python object."]
        #[doc = ""]
        #[doc = "Extraction performs no protocol or element validation; each operation"]
        #[doc = "checks the corresponding Python behavior when called. Provides length,"]
        #[doc = "integer indexing, string-keyed lookup, and iteration. Emitted once per"]
        #[doc = "generation; a collection property binds to `PyCollection<Element>`."]
        #[derive(Debug)]
        #[repr(transparent)]
        pub struct #collection_ident<T> {
            obj: ::pyo3::Py<::pyo3::types::PyAny>,
            _marker: ::core::marker::PhantomData<T>,
        }

        // `PyCollection<T>` deliberately keeps its OWN inherent `bind`/`clone_ref`: it
        // implements neither the root nor the marker trait (it is generic over `T` and is
        // itself emitted once per generation), so the shared-method hoist does not apply to it.
        #allowance
        impl<T> #collection_ident<T> {
            #[doc = "Wrap a Python object as this typed collection without validation."]
            pub fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self {
                Self { obj, _marker: ::core::marker::PhantomData }
            }

            #[doc = "Borrow the wrapped Python collection handle."]
            pub fn bind<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
            ) -> &::pyo3::Bound<'py, ::pyo3::types::PyAny> {
                self.obj.bind(py)
            }

            #[doc = "Number of elements in the collection (`len(obj)`)."]
            pub fn len(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<::core::primitive::usize> {
                ::pyo3::types::PyAnyMethods::len(self.obj.bind(py))
            }

            #[doc = "Whether the collection is empty."]
            pub fn is_empty(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<::core::primitive::bool> {
                ::std::result::Result::Ok(self.len(py)? == 0)
            }

            #[doc = "Clone the typed collection, sharing the underlying handle."]
            pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                Self { obj: self.obj.clone_ref(py), _marker: ::core::marker::PhantomData }
            }
        }

        #allowance
        impl<T> #collection_ident<T> {
            #[doc = "Element at integer `index`, or `None` only for Python `IndexError`."]
            #[doc = ""]
            #[doc = "Python `IndexError` becomes `None`; `KeyError`, `TypeError`, and"]
            #[doc = "all other Python errors propagate."]
            pub fn get<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
                index: ::core::primitive::usize,
            ) -> ::pyo3::PyResult<::std::option::Option<T>>
            where
                T: ::pyo3::prelude::FromPyObjectOwned<'py>,
            {
                match ::pyo3::types::PyAnyMethods::get_item(self.obj.bind(py), index) {
                    ::std::result::Result::Ok(item) => ::std::result::Result::Ok(
                        ::std::option::Option::Some(
                            ::pyo3::types::PyAnyMethods::extract::<T>(&item)
                                .map_err(::std::convert::Into::<::pyo3::PyErr>::into)?,
                        ),
                    ),
                    ::std::result::Result::Err(err)
                        if err.is_instance_of::<::pyo3::exceptions::PyIndexError>(py) =>
                    {
                        ::std::result::Result::Ok(::std::option::Option::None)
                    }
                    ::std::result::Result::Err(err) => ::std::result::Result::Err(err),
                }
            }

            #[doc = "Element keyed by `key` (`obj[key]`), or `None` only for Python `KeyError`."]
            #[doc = ""]
            #[doc = "Python `KeyError` becomes `None`; `IndexError`, `TypeError`, and all"]
            #[doc = "other Python errors propagate."]
            pub fn get_by_key<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
                key: &::core::primitive::str,
            ) -> ::pyo3::PyResult<::std::option::Option<T>>
            where
                T: ::pyo3::prelude::FromPyObjectOwned<'py>,
            {
                match ::pyo3::types::PyAnyMethods::get_item(self.obj.bind(py), key) {
                    ::std::result::Result::Ok(item) => ::std::result::Result::Ok(
                        ::std::option::Option::Some(
                            ::pyo3::types::PyAnyMethods::extract::<T>(&item)
                                .map_err(::std::convert::Into::<::pyo3::PyErr>::into)?,
                        ),
                    ),
                    ::std::result::Result::Err(err)
                        if err.is_instance_of::<::pyo3::exceptions::PyKeyError>(py) =>
                    {
                        ::std::result::Result::Ok(::std::option::Option::None)
                    }
                    ::std::result::Result::Err(err) => ::std::result::Result::Err(err),
                }
            }

            #[doc = "Get an element with Python's `obj[key]` operation and convert it to `T`."]
            #[doc = ""]
            #[doc = "The key can be any type PyO3 can convert to a Python object. Python's"]
            #[doc = "indexing and key behavior, including negative sequence indexes, applies."]
            #[doc = "Lookup and conversion errors propagate unchanged."]
            pub fn get_item<'py, K>(
                &self,
                py: ::pyo3::marker::Python<'py>,
                key: K,
            ) -> ::pyo3::PyResult<T>
            where
                K: ::pyo3::IntoPyObject<'py>,
                T: ::pyo3::prelude::FromPyObjectOwned<'py>,
            {
                let item = ::pyo3::types::PyAnyMethods::get_item(self.obj.bind(py), key)?;
                ::pyo3::types::PyAnyMethods::extract::<T>(&item)
                    .map_err(::std::convert::Into::<::pyo3::PyErr>::into)
            }

            #[doc = "Create a lazy iterator that converts each Python item to `T` fallibly."]
            #[doc = ""]
            #[doc = "The returned iterator owns Python's iterator, so it may outlive this"]
            #[doc = "collection wrapper. It remains tied to the current Python attachment."]
            #[doc = "Unvisited items are not fetched or converted."]
            pub fn try_iter<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
            ) -> ::pyo3::PyResult<
                impl ::core::iter::Iterator<Item = ::pyo3::PyResult<T>> + use<'py, T>,
            >
            where
                T: ::pyo3::prelude::FromPyObjectOwned<'py>,
            {
                let iterator = ::pyo3::types::PyAnyMethods::try_iter(self.obj.bind(py))?;
                ::std::result::Result::Ok(iterator.map(|item| {
                    item.and_then(|item| {
                        ::pyo3::types::PyAnyMethods::extract::<T>(&item)
                            .map_err(::std::convert::Into::<::pyo3::PyErr>::into)
                    })
                }))
            }

            #[doc = "Collect every element into a `Vec`, each wrapped as `T`."]
            pub fn iter<'py>(
                &self,
                py: ::pyo3::marker::Python<'py>,
            ) -> ::pyo3::PyResult<::std::vec::Vec<T>>
            where
                T: ::pyo3::prelude::FromPyObjectOwned<'py>,
            {
                let bound = self.obj.bind(py);
                let mut items = ::std::vec::Vec::new();
                for item in ::pyo3::types::PyAnyMethods::try_iter(bound)? {
                    items.push(
                        ::pyo3::types::PyAnyMethods::extract::<T>(&item?)
                            .map_err(::std::convert::Into::<::pyo3::PyErr>::into)?,
                    );
                }
                ::std::result::Result::Ok(items)
            }
        }

        #allowance
        #[automatically_derived]
        impl<'py, T> ::pyo3::FromPyObject<'_, 'py> for #collection_ident<T> {
            type Error = ::pyo3::PyErr;

            fn extract(
                obj: ::pyo3::Borrowed<'_, 'py, ::pyo3::types::PyAny>,
            ) -> ::std::result::Result<Self, Self::Error> {
                ::std::result::Result::Ok(Self {
                    obj: obj.to_owned().unbind(),
                    _marker: ::core::marker::PhantomData,
                })
            }
        }

        #allowance
        #[automatically_derived]
        impl<'py, T> ::pyo3::IntoPyObject<'py> for #collection_ident<T> {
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

        #allowance
        #[automatically_derived]
        impl<'a, 'py, T> ::pyo3::IntoPyObject<'py> for &'a #collection_ident<T> {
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
    }
}
