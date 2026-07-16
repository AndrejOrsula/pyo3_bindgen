use super::{
    AttributeVariant, Function, FunctionImplementation, FunctionType, Ident, ImportMode,
    MethodType, Path, Property, PropertyOwner, TraitMethod,
};
use crate::{report::GenerationDiagnostic, Config, Result};
use itertools::Itertools;
use pyo3::prelude::*;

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

/// Name of the generic, homogeneous collection-protocol wrapper struct emitted
/// once per generation on the external-IR path (see [`generate_root_trait`]).
///
/// A collection property (`Type::Collection`, lowered in `typing::into_rs`) binds
/// to `PyCollection<Element>`. The name is deliberately **generic**: it models any
/// Python `__len__`/`__iter__`/`__getitem__` container, with no domain concept.
/// `typing::into_rs` references it via a module-relative path injected into
/// `local_types` under this reserved key by `Module::generate`.
pub(crate) const COLLECTION_WRAPPER_NAME: &str = "PyCollection";

/// Emit the shared, language-neutral infrastructure declared once per generation on
/// the external-IR path: the synthetic universal base trait ([`ROOT_TRAIT_NAME`]),
/// the generic type-marker trait ([`PY_TYPE_MARKER_NAME`]), and the dotted-path →
/// runtime-type-object helper ([`RESOLVE_PY_TYPE_FN_NAME`]).
///
/// * The root trait exposes the wrapped Python handle via `__pyo3_obj()` so that the
///   per-class `*Methods` traits can carry their members as **default-bodied**
///   methods reaching the handle generically (`self.__pyo3_obj().bind(py)`); it also
///   carries the generic checked-downcast default methods.
/// * The marker trait records each newtype's registered Python class name and the
///   unchecked wrap/unwrap used by the zero-cost upcast impls and the
///   downcast rewrapping.
///
/// All three live at the generated root, so the default-method bodies reference the
/// marker trait and the helper by their (root-scoped) bare names.
pub(crate) fn generate_root_trait() -> proc_macro2::TokenStream {
    let trait_ident = quote::format_ident!("{}", ROOT_TRAIT_NAME);
    let marker_ident = quote::format_ident!("{}", PY_TYPE_MARKER_NAME);
    let resolve_fn = quote::format_ident!("{}", RESOLVE_PY_TYPE_FN_NAME);
    let collection_ident = quote::format_ident!("{}", COLLECTION_WRAPPER_NAME);
    quote::quote! {
        #[doc = "Synthetic universal base trait of every generated Python-object newtype."]
        #[doc = ""]
        #[doc = "Exposes the wrapped Python handle so default-bodied accessor/method"]
        #[doc = "traits can reach it generically. Also provides generic checked"]
        #[doc = "downcasts to any concrete newtype. Emitted once per generation."]
        pub trait #trait_ident {
            #[doc = "Borrow the wrapped Python object handle."]
            fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny>;

            #[doc = "Checked downcast to a concrete newtype `U` via `isinstance`."]
            #[doc = ""]
            #[doc = "Returns `Ok(Some(U))` when the wrapped object is an instance of"]
            #[doc = "`U`'s Python class, `Ok(None)` otherwise."]
            fn try_downcast<U: #marker_ident>(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<::std::option::Option<U>> {
                let expected_type = #resolve_fn(py, <U as #marker_ident>::PY_CLASS)?;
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
            ) -> ::pyo3::PyResult<U> {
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

        #[doc = "Generic type marker for every generated Python-object newtype."]
        #[doc = ""]
        #[doc = "Records the registered Python class name and the unchecked"]
        #[doc = "wrap/unwrap of the underlying handle, powering the zero-cost upcast"]
        #[doc = "impls and the checked downcasts. Emitted once per generation."]
        pub trait #marker_ident: ::core::marker::Sized {
            #[doc = "Fully-qualified, dotted Python class name of this newtype."]
            const PY_CLASS: &'static str;
            #[doc = "Wrap a Python handle as this newtype without any type check."]
            fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self;
            #[doc = "Unwrap this newtype back into its underlying Python handle."]
            fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny>;
        }

        #[doc = "Resolve a dotted Python class path to its runtime type object."]
        #[doc = ""]
        #[doc = "Imports the module prefix (everything before the final `.`) and"]
        #[doc = "`getattr`s the final segment. Generic helper emitted once per"]
        #[doc = "generation; powers the checked downcasts on [`PyObjectBase`]."]
        pub fn #resolve_fn<'py>(
            py: ::pyo3::marker::Python<'py>,
            py_class: &str,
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

        #[doc = "Generic, typed wrapper over a homogeneous Python collection."]
        #[doc = ""]
        #[doc = "Models any Python container implementing the collection protocol"]
        #[doc = "(`__len__` + `__iter__` + `__getitem__`) whose elements are all of"]
        #[doc = "the newtype `T`. Provides length, integer indexing, string-keyed"]
        #[doc = "lookup, and iteration. Emitted once per generation; a collection"]
        #[doc = "property binds to `PyCollection<Element>`."]
        #[derive(Debug)]
        #[repr(transparent)]
        pub struct #collection_ident<T> {
            obj: ::pyo3::Py<::pyo3::types::PyAny>,
            _marker: ::core::marker::PhantomData<T>,
        }

        impl<T> #collection_ident<T> {
            #[doc = "Wrap a Python collection handle as this typed collection."]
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
            pub fn len(&self, py: ::pyo3::marker::Python<'_>) -> ::pyo3::PyResult<usize> {
                ::pyo3::types::PyAnyMethods::len(self.obj.bind(py))
            }

            #[doc = "Whether the collection is empty."]
            pub fn is_empty(&self, py: ::pyo3::marker::Python<'_>) -> ::pyo3::PyResult<bool> {
                ::std::result::Result::Ok(self.len(py)? == 0)
            }

            #[doc = "Clone the typed collection, sharing the underlying handle."]
            pub fn clone_ref(&self, py: ::pyo3::marker::Python<'_>) -> Self {
                Self { obj: self.obj.clone_ref(py), _marker: ::core::marker::PhantomData }
            }
        }

        impl<T: #marker_ident> #collection_ident<T> {
            #[doc = "Element at integer `index`, or `None` if out of range."]
            #[doc = ""]
            #[doc = "Swallows Python `IndexError`/`KeyError` into `None`; any other"]
            #[doc = "Python error propagates."]
            pub fn get(
                &self,
                py: ::pyo3::marker::Python<'_>,
                index: usize,
            ) -> ::pyo3::PyResult<::std::option::Option<T>> {
                match ::pyo3::types::PyAnyMethods::get_item(self.obj.bind(py), index) {
                    ::std::result::Result::Ok(item) => ::std::result::Result::Ok(
                        ::std::option::Option::Some(<T as #marker_ident>::__from_obj(item.unbind())),
                    ),
                    ::std::result::Result::Err(err)
                        if err.is_instance_of::<::pyo3::exceptions::PyIndexError>(py)
                            || err.is_instance_of::<::pyo3::exceptions::PyKeyError>(py) =>
                    {
                        ::std::result::Result::Ok(::std::option::Option::None)
                    }
                    ::std::result::Result::Err(err) => ::std::result::Result::Err(err),
                }
            }

            #[doc = "Element keyed by `key` (`obj[key]`), or `None` if absent."]
            #[doc = ""]
            #[doc = "Works for keyed (mapping-like) collections; swallows Python"]
            #[doc = "`KeyError`/`IndexError`/`TypeError` into `None`, so calling it on a"]
            #[doc = "non-keyed collection simply yields `None`. Any other Python error"]
            #[doc = "propagates."]
            pub fn get_by_key(
                &self,
                py: ::pyo3::marker::Python<'_>,
                key: &str,
            ) -> ::pyo3::PyResult<::std::option::Option<T>> {
                match ::pyo3::types::PyAnyMethods::get_item(self.obj.bind(py), key) {
                    ::std::result::Result::Ok(item) => ::std::result::Result::Ok(
                        ::std::option::Option::Some(<T as #marker_ident>::__from_obj(item.unbind())),
                    ),
                    ::std::result::Result::Err(err)
                        if err.is_instance_of::<::pyo3::exceptions::PyKeyError>(py)
                            || err.is_instance_of::<::pyo3::exceptions::PyIndexError>(py)
                            || err.is_instance_of::<::pyo3::exceptions::PyTypeError>(py) =>
                    {
                        ::std::result::Result::Ok(::std::option::Option::None)
                    }
                    ::std::result::Result::Err(err) => ::std::result::Result::Err(err),
                }
            }

            #[doc = "Collect every element into a `Vec`, each wrapped as `T`."]
            pub fn iter(
                &self,
                py: ::pyo3::marker::Python<'_>,
            ) -> ::pyo3::PyResult<::std::vec::Vec<T>> {
                let bound = self.obj.bind(py);
                let mut items = ::std::vec::Vec::new();
                for item in ::pyo3::types::PyAnyMethods::try_iter(bound)? {
                    items.push(<T as #marker_ident>::__from_obj(item?.unbind()));
                }
                ::std::result::Result::Ok(items)
            }
        }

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

/// Resolve a base-class [`Path`] to its `<Base>Methods` trait path, relative to the
/// module currently being generated.
///
/// The base type's relative path is looked up in `local_types` (the same map used
/// for all other cross-type resolution); the last segment is suffixed with
/// `Methods`. Returns [`None`] when the base is not in scope (its caller drops it
/// from the supertrait list / ancestor impls with a diagnostic).
fn methods_trait_path(
    base: &Path,
    local_types: &super::LocalTypes,
    enum_types: &rustc_hash::FxHashSet<Path>,
) -> Option<syn::Path> {
    // A base that resolves to an enum (or anything that is not a generated class) has
    // no `<Base>Methods` trait; skip it rather than emit a reference to a nonexistent
    // trait.
    if enum_types.contains(base) {
        return None;
    }
    let mut segments = local_types.get(base)?.path.clone();
    let n = segments.len();
    if n == 0 {
        return None;
    }
    // The trait name must be derived from the SANITIZED newtype identifier so it
    // matches the definition site (which emits `<sanitized>Methods`); using the raw
    // Python name here produced a dangling `<Base>Methods` reference for a class whose
    // name was itself sanitized (e.g. `Self` -> `s_Self` -> `s_SelfMethods`).
    let sanitized = super::naming::rust_ident(segments.name(), super::naming::SymbolKind::Class)?;
    segments[n - 1] = Ident::from_rs(&format!("{sanitized}Methods"));
    (&segments).try_into().ok()
}

/// Resolve a base-class [`Path`] to its in-scope **newtype** path, relative to the
/// module currently being generated.
///
/// Unlike [`methods_trait_path`], the last segment is left untouched: this yields the
/// ancestor wrapper struct itself (consumed by the transitive upcast impls).
/// Returns [`None`] when the base is not in scope.
fn newtype_path(
    base: &Path,
    local_types: &super::LocalTypes,
    enum_types: &rustc_hash::FxHashSet<Path>,
) -> Option<syn::Path> {
    // Only a generated class newtype is `#[repr(transparent)]` over `Py<PyAny>`, which
    // is what makes the upcast pointer-retag sound; never emit an unsafe cast to a
    // non-class base (e.g. an enum).
    if enum_types.contains(base) {
        return None;
    }
    // Resolve to the SANITIZED newtype identifier so the reference matches the
    // definition site for a class whose name required sanitization (`Self` -> `s_Self`).
    let mut segments = local_types.get(base)?.path.clone();
    let n = segments.len();
    if n == 0 {
        return None;
    }
    let sanitized = super::naming::rust_ident(segments.name(), super::naming::SymbolKind::Class)?;
    segments[n - 1] = Ident::from_rs(&sanitized.to_string());
    (&segments).try_into().ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Class {
    pub name: Path,
    /// Author-supplied direct bases. Kept separate from the expanded ancestor
    /// closure so multiple direct interfaces remain visible on `*Methods`.
    pub direct_base_classes: Vec<Path>,
    /// Base-class paths, ordered nearest-first (empty for a root).
    ///
    /// Populated only on the external IR path; the live introspection path leaves
    /// this empty. Consumed by [`Self::generate`] to emit the supertrait bound, the
    /// empty ancestor impls, and the zero-cost upcast impls (expected to hold the
    /// full transitive ancestor closure).
    pub base_classes: Vec<Path>,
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
        let mut methods = Vec::new();
        let mut properties = Vec::new();

        // Extract the list of all attribute names in the module.
        let attr_names = class
            .dir()?
            .iter()
            .map(|attr_name| {
                let attr_name = attr_name.to_string();
                Ident::try_from_py(&attr_name, || {
                    format!("class '{name}' __dir__ returned an empty attribute name")
                })
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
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
            direct_base_classes: Vec::new(),
            base_classes: Vec::new(),
            methods,
            properties,
            docstring,
        })
    }

    /// Construct a [`Class`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings: no `dir()`,
    /// `getattr()`, or `AttributeVariant::determine()`.
    pub fn from_ir(
        cfg: &Config,
        ir: &crate::schema::ClassIr,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let base_classes: Vec<Path> = ir
            .base_classes
            .iter()
            .map(|base| Path::from_py(base))
            .collect();
        let methods = ir
            .methods
            .iter()
            .map(|method| {
                let typ = FunctionType::from_ir_kind(&method.kind, Some(&name));
                Function::from_ir(cfg, method, typ, diagnostics)
            })
            .collect::<Result<Vec<_>>>()?;
        let properties = ir
            .properties
            .iter()
            .map(|property| Property::from_ir(cfg, property, PropertyOwner::Class))
            .collect::<Result<Vec<_>>>()?;
        let docstring = ir.docstring.clone();

        Ok(Self {
            name,
            direct_base_classes: base_classes.clone(),
            base_classes,
            methods,
            properties,
            docstring,
        })
    }

    /// Whether any method or property of this class references a collection-protocol
    /// type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_enabled_collection(&self, cfg: &Config) -> bool {
        (cfg.generate_functions
            && self
                .methods
                .iter()
                .any(super::Function::mentions_collection))
            || (cfg.generate_properties
                && self
                    .properties
                    .iter()
                    .any(super::Property::mentions_collection))
    }

    /// Generate the bindings for this class.
    ///
    /// `sibling_classes` is consulted only on the external-IR path, to detect a
    /// Python-style method/property override across the ancestor chain (see the
    /// `ancestor_impls` override handling below): it should list every [`Class`]
    /// resolvable in the current generation scope (in practice, the owning
    /// module's own classes). An ancestor absent from `sibling_classes` (e.g. one
    /// defined in a different module) simply falls back to the previous, empty
    /// ancestor impl -- a same-named override against such an ancestor is not
    /// detected.
    pub fn generate(
        &self,
        cfg: &Config,
        local_types: &super::LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        diagnostics: &mut Vec<GenerationDiagnostic>,
        import_mode: &ImportMode,
        sibling_classes: &[Class],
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
        //
        // The struct identifier is derived through the SHARED `sanitized_struct_ident`
        // transform, the same one every cross-reference site uses, so the definition and its
        // references (`<Base>Methods` supertraits, ancestor upcasts) stay in lock-step for a
        // class whose Python name requires sanitization (`Self` -> `s_Self`).
        let name = self.name.name();
        let struct_ident: syn::Ident = match super::naming::rust_ident(
            name,
            super::naming::SymbolKind::Class,
        ) {
            Some(ident) => {
                if TryInto::<syn::Ident>::try_into(name).is_err() {
                    crate::report::warn(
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
            }
            None => {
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
        };
        let object_name = self.name.to_py();
        let object_import = import_mode.resolve(&self.name);

        // External-IR path only: the newtype is a `#[repr(transparent)]` wrapper over
        // its single `Py<PyAny>` field, which is what makes the zero-cost upcast
        // pointer-retag sound. The live path stays byte-identical (no attr).
        let is_ir = import_mode.is_static();
        let struct_repr_attr = if is_ir {
            quote::quote! { #[repr(transparent)] }
        } else {
            proc_macro2::TokenStream::new()
        };
        output.extend(quote::quote! {
            #[derive(Debug)]
            #struct_repr_attr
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
        let mut scoped_function_names = if cfg.generate_functions {
            super::naming::NameAllocator::from_python_names(
                self.methods.iter().map(|method| method.name.name()),
                super::naming::SymbolKind::Function,
            )
        } else {
            super::naming::NameAllocator::default()
        };
        scoped_function_names.reserve_inherent_class_methods();

        // Generate the struct implementation blocks
        let mut struct_impl = proc_macro2::TokenStream::new();
        let mut method_defs = proc_macro2::TokenStream::new();
        let mut method_impls = proc_macro2::TokenStream::new();
        // External-IR path only (MRO override, see the `ancestor_impls` override
        // handling below): each own method/property's already-generated,
        // default-bodied trait fn tokens, keyed by its Python name. When an ancestor
        // in `self.base_classes` turns out to OWN-declare a member under a name this
        // class also declares, its (otherwise-empty) impl block reuses the matching
        // entry here verbatim instead of silently relying on the ancestor's own
        // default body -- which would leave two default-bodied methods of the same
        // name reachable on the struct (E0034 at any call site with both traits in
        // scope).
        let mut own_member_trait_fns: rustc_hash::FxHashMap<String, proc_macro2::TokenStream> =
            rustc_hash::FxHashMap::default();
        // Methods
        if cfg.generate_functions {
            for method in &self.methods {
                let def = method.generate(
                    cfg,
                    &mut scoped_function_names,
                    local_types,
                    diagnostics,
                    import_mode,
                )?;
                match def {
                    FunctionImplementation::Function(impl_fn) => {
                        struct_impl.extend(impl_fn);
                    }
                    FunctionImplementation::Method(TraitMethod { trait_fn, impl_fn }) => {
                        if is_ir && !trait_fn.is_empty() {
                            own_member_trait_fns
                                .insert(method.name.name().as_py().to_owned(), trait_fn.clone());
                        }
                        method_defs.extend(trait_fn);
                        method_impls.extend(impl_fn);
                    }
                }
            }
        }
        // Properties
        if cfg.generate_properties {
            for property in &self.properties {
                let def =
                    property.generate(cfg, &mut scoped_function_names, local_types, import_mode)?;
                match def {
                    FunctionImplementation::Function(impl_fn) => {
                        struct_impl.extend(impl_fn);
                    }
                    FunctionImplementation::Method(TraitMethod { trait_fn, impl_fn }) => {
                        if is_ir && !trait_fn.is_empty() {
                            own_member_trait_fns
                                .insert(property.name.name().as_py().to_owned(), trait_fn.clone());
                        }
                        method_defs.extend(trait_fn);
                        method_impls.extend(impl_fn);
                    }
                }
            }
        }
        scoped_function_names.validate_resolutions()?;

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

        if import_mode.is_static() {
            // External-IR path: emit a supertrait hierarchy so a descendant newtype
            // inherits its ancestors' methods/properties. This type's OWN members are
            // carried as default-bodied methods (emitted by `Function::generate` /
            // `Property::generate` in this mode), reaching the Python handle
            // generically via the synthetic root trait's `__pyo3_obj()` accessor.
            // Every ancestor (the full transitive chain) plus the root receive an
            // impl satisfying its supertrait bound (`method_impls` is empty in this
            // mode). It stays empty (zero body duplication) UNLESS this class
            // redeclares a member under the same Python name as one the ancestor
            // itself declares -- a same-named override -- in which case the impl
            // carries an explicit copy of this class's own body instead (see the
            // `ancestor_impls` construction below); leaving it empty there would
            // make the name ambiguous between the two default-bodied traits.

            // Module-relative path to the synthetic universal base trait.
            let root_trait_path: syn::Path = {
                let module_path = self.name.parent().unwrap_or_default();
                let relative = module_path.relative_to(&Path::from_rs(ROOT_TRAIT_NAME), false);
                (&relative).try_into()?
            };
            // Module-relative path to the generic type-marker trait.
            let marker_trait_path: syn::Path = {
                let module_path = self.name.parent().unwrap_or_default();
                let relative = module_path.relative_to(&Path::from_rs(PY_TYPE_MARKER_NAME), false);
                (&relative).try_into()?
            };

            // Every direct base contributes its `Methods` interface. Ancestors remain
            // transitively available through those traits and are separately used for
            // concrete impls/upcasts below.
            let direct_supertraits = self
                .direct_base_classes
                .iter()
                .filter_map(|direct_base| {
                    let resolved = methods_trait_path(direct_base, local_types, enum_types);
                    if resolved.is_none() {
                        crate::report::warn(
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
            let supertrait = if direct_supertraits.is_empty() {
                quote::quote! { #root_trait_path }
            } else {
                quote::quote! { #(#direct_supertraits)+* }
            };

            // Per-ancestor impls for the full transitive chain (see the override
            // note above). When the ancestor's own `Class` is resolvable in
            // `sibling_classes`, any of its OWN method/property names that this class
            // also declares get an explicit override reusing this class's own
            // generated body (`own_member_trait_fns`), so exactly one default-bodied
            // definition of that name remains reachable through either trait.
            let ancestor_impls: proc_macro2::TokenStream = self
                .base_classes
                .iter()
                .filter_map(|base| {
                    methods_trait_path(base, local_types, enum_types)
                        .map(|trait_path| (base, trait_path))
                })
                .map(|(base, trait_path)| {
                    let overrides: proc_macro2::TokenStream = sibling_classes
                        .iter()
                        .find(|candidate| candidate.name == *base)
                        .map(|ancestor| {
                            ancestor
                                .methods
                                .iter()
                                .map(|method| method.name.name().as_py())
                                .chain(
                                    ancestor
                                        .properties
                                        .iter()
                                        .map(|property| property.name.name().as_py()),
                                )
                                .filter_map(|name| own_member_trait_fns.get(name).cloned())
                                .collect::<proc_macro2::TokenStream>()
                        })
                        .unwrap_or_default();
                    quote::quote! {
                        #[automatically_derived]
                        impl #trait_path for #struct_ident {
                            #overrides
                        }
                    }
                })
                .collect();

            output.extend(quote::quote! {
                /// These methods are defined on the owning Python object wrapper.
                #[doc(alias = #struct_ident_str)]
                #[automatically_derived]
                pub trait #trait_ident: #supertrait {
                    #method_defs
                }
                #[automatically_derived]
                impl #root_trait_path for #struct_ident {
                    fn __pyo3_obj(&self) -> &::pyo3::Py<::pyo3::types::PyAny> {
                        &self.obj
                    }
                }
                #[automatically_derived]
                impl #trait_ident for #struct_ident {}
                #ancestor_impls
            });

            // Generic type marker for this newtype. Records the registered
            // Python class name and the unchecked wrap/unwrap of the underlying
            // handle (sound because the newtype is `#[repr(transparent)]`).
            output.extend(quote::quote! {
                #[automatically_derived]
                impl #marker_trait_path for #struct_ident {
                    const PY_CLASS: &'static str = #object_name;
                    fn __from_obj(obj: ::pyo3::Py<::pyo3::types::PyAny>) -> Self {
                        Self { obj }
                    }
                    fn __into_obj(self) -> ::pyo3::Py<::pyo3::types::PyAny> {
                        self.obj
                    }
                }
            });

            // Transitive zero-cost upcasts to EVERY ancestor in the full
            // closure (resolved via `local_types`, the same source of truth as the
            // supertrait chain). `AsRef` borrows across the cast; `From`
            // consumes and re-wraps via the marker trait.
            let upcast_impls: proc_macro2::TokenStream = self
                .base_classes
                .iter()
                .filter_map(|base| newtype_path(base, local_types, enum_types))
                .map(|ancestor_path| {
                    quote::quote! {
                        // SAFETY: both `#struct_ident` and the ancestor newtype are
                        // `#[repr(transparent)]` wrappers around the same
                        // `Py<PyAny>`, hence identical in layout; reinterpreting a
                        // reference to one as a reference to the other is sound.
                        #[automatically_derived]
                        impl ::core::convert::AsRef<#ancestor_path> for #struct_ident {
                            fn as_ref(&self) -> &#ancestor_path {
                                unsafe { &*(self as *const Self as *const #ancestor_path) }
                            }
                        }
                        #[automatically_derived]
                        impl ::core::convert::From<#struct_ident> for #ancestor_path {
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
        } else {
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
        }

        Ok(output)
    }
}
