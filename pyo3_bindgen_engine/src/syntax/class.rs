use super::{
    AttributeVariant, Function, FunctionImplementation, FunctionType, Ident, ImportMode,
    MethodType, Path, Property, PropertyOwner,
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

/// Name of the generic, homogeneous collection-protocol wrapper struct emitted by
/// [`generate_collection_wrapper`] on the external-IR path -- but only when a
/// collection type is actually used (see `Codegen::has_any_collection`), so a
/// class-only crate never carries it.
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
    }
}

/// Generic `PyCollection<T>` wrapper, emitted once per generation (external-IR path)
/// only when a collection-protocol type is actually used -- a class-only IR would
/// otherwise carry it as dead code. Depends on the marker trait from
/// [`generate_root_trait`], so it must be emitted alongside (after) that block.
pub(crate) fn generate_collection_wrapper() -> proc_macro2::TokenStream {
    let marker_ident = quote::format_ident!("{}", PY_TYPE_MARKER_NAME);
    let collection_ident = quote::format_ident!("{}", COLLECTION_WRAPPER_NAME);
    quote::quote! {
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

/// The live class hierarchy captured for the deduplicated path: `(direct_base_classes,
/// base_classes, member_owners)` -- see [`Class::capture_live_hierarchy`].
type CapturedHierarchy = (Vec<Path>, Vec<Path>, Vec<(String, Path)>);

/// The tokens produced by generating one class's own members.
struct GeneratedMembers {
    /// Inherent `impl` items for members that are not trait methods (e.g. static
    /// methods, constructors, module-owned helpers).
    struct_impl: proc_macro2::TokenStream,
    /// Trait method declarations (and default bodies on the external-IR path).
    method_defs: proc_macro2::TokenStream,
    /// Per-type trait method bodies (the live path; empty under external IR).
    method_impls: proc_macro2::TokenStream,
    /// `(python name, forwarders)` per own member, declaration order. Empty on the
    /// live path.
    forwarders: Vec<(String, Vec<super::Forwarder>)>,
    /// Rust identifiers already claimed for this class's own members -- including the
    /// inherent methods on `struct_impl` (constructors, static/class methods) whose
    /// Rust ident may differ from the Python name. Seeds the inherent-forwarder
    /// collision set so a synthesized diamond forwarder cannot duplicate one of them
    /// (E0201). Empty on the live path.
    inherent_idents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Class {
    pub name: Path,
    /// Author-supplied direct bases. Kept separate from the expanded ancestor
    /// closure so multiple direct interfaces remain visible on `*Methods`.
    ///
    /// Excluded from the serialized fingerprint: on the external-IR path the authoritative
    /// bases are already hashed via the schema bytes (`ir_input_hash`); on the live path
    /// the base lists are `__mro__`-derived generation scratch, and hashing them would make
    /// the input hash depend on the deduplication toggle even when the emitted code is
    /// byte-identical (a change in real bases already shifts the hash through the members
    /// `dir()` reports).
    #[serde(skip)]
    pub direct_base_classes: Vec<Path>,
    /// Base-class paths, ordered nearest-first (empty for a root).
    ///
    /// Populated on the external-IR path (from the schema, expanded to the full
    /// transitive closure) and on the deduplicated live path (from Python's `__mro__`,
    /// filtered to in-scope class newtypes). Left empty on the non-deduplicated live
    /// path. Consumed by [`Self::generate`] to emit the supertrait bound, the empty
    /// ancestor impls, and the zero-cost upcast impls.
    ///
    /// Excluded from the serialized fingerprint (see `direct_base_classes`).
    #[serde(skip)]
    pub base_classes: Vec<Path>,
    /// Deduplicated live path only: for each member gathered from `dir()` (by Python
    /// name), the dotted `module.qualname` path of the nearest MRO class that owns it in
    /// its `__dict__`. Consumed by [`Self::apply_inheritance_dedup`] to drop members that
    /// an in-scope ancestor already carries on its `*Methods` supertrait. Empty on the
    /// external-IR and non-deduplicated live paths.
    ///
    /// Transient generation scratch, not part of the class's identity: excluded from the
    /// serialized fingerprint.
    #[serde(skip)]
    member_owners: Vec<(String, Path)>,
    methods: Vec<Function>,
    properties: Vec<Property>,
    docstring: Option<String>,
    /// Deduplicated live path only: whether this class participates in in-scope
    /// inheritance (has an in-scope ancestor, or is the ancestor of an in-scope class)
    /// and therefore uses the deduplicated object model. An isolated class stays on the
    /// flat model so it never pays the model's per-class overhead (root/marker impls,
    /// forwarders, supertrait indirection) for a hierarchy it cannot exploit -- making
    /// deduplication a strict size win. Set by [`Codegen::deduplicate_live_inheritance`];
    /// always `false` on the external-IR path (which uses the deduplicated model
    /// unconditionally) and the non-deduplicated live path.
    ///
    /// [`Codegen::deduplicate_live_inheritance`]: crate::Codegen
    ///
    /// Transient generation scratch, not part of the class's identity: excluded from the
    /// serialized fingerprint (the decision is derived deterministically from the class
    /// hierarchy the fingerprint already captures).
    #[serde(skip)]
    is_dedup_participant: bool,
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

            // `__init__`/`__call__` are always kept (they seed the constructor and the
            // callable protocol) even though their leading underscore fails the name check;
            // every other attribute rejected by name alone is dropped here, before the
            // `__module__`/type introspection the module-path check would need.
            let is_constructor_or_callable = ["__init__", "__call__"].contains(&attr_name.as_py());
            if !is_constructor_or_callable && !cfg.is_name_allowed(&attr_name) {
                continue;
            }

            let attr_module = Path::from_py(
                &attr
                    .getattr(pyo3::intern!(py, "__module__"))
                    .map(|a| a.to_string())
                    .unwrap_or_default(),
            );
            let attr_type = attr.get_type();

            if !is_constructor_or_callable && !cfg.is_module_allowed(&attr_module) {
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

        // Deduplicated live path: capture the class hierarchy (Python's `__mro__`, which
        // is already the C3 linearization) and, per member, the nearest MRO class that
        // owns it. `Codegen::deduplicate_live_inheritance` later filters these to the
        // in-scope generated classes and drops members reachable through a supertrait.
        // Left empty on the non-deduplicated live path so its output stays byte-identical.
        let (direct_base_classes, base_classes, member_owners) =
            if cfg.deduplicate_inherited_members {
                Self::capture_live_hierarchy(class, &methods, &properties)?
            } else {
                (Vec::new(), Vec::new(), Vec::new())
            };

        Ok(Self {
            name,
            direct_base_classes,
            base_classes,
            member_owners,
            methods,
            properties,
            docstring,
            // Set by `Codegen::deduplicate_live_inheritance` once the full class set is known.
            is_dedup_participant: false,
        })
    }

    /// Capture the live class hierarchy for the deduplicated live path: direct bases
    /// (`__bases__`), the transitive ancestor closure (`__mro__` minus the class itself,
    /// nearest-first) and, per member, the dotted `module.qualname` of the nearest MRO
    /// class whose `__dict__` owns it. All three use the canonical `module.qualname`
    /// identity; [`Codegen::deduplicate_live_inheritance`] reconciles them against the
    /// generated class names, so any ancestor/owner that is out of scope simply keeps its
    /// member re-declared (never dropped) -- the partition is safe by construction.
    ///
    /// [`Codegen::deduplicate_live_inheritance`]: crate::Codegen
    fn capture_live_hierarchy(
        class: &pyo3::Bound<pyo3::types::PyType>,
        methods: &[Function],
        properties: &[Property],
    ) -> Result<CapturedHierarchy> {
        let py = class.py();

        let canonical_path = |typ: &pyo3::Bound<pyo3::types::PyAny>| -> Option<Path> {
            let module = typ
                .getattr(pyo3::intern!(py, "__module__"))
                .ok()?
                .extract::<String>()
                .ok()?;
            let qualname = typ
                .getattr(pyo3::intern!(py, "__qualname__"))
                .ok()?
                .extract::<String>()
                .ok()?;
            let dotted = if module.is_empty() || module == "builtins" {
                qualname
            } else {
                format!("{module}.{qualname}")
            };
            (!dotted.is_empty()).then(|| Path::from_py(&dotted))
        };

        // Direct bases (`__bases__`), in declaration order.
        let direct_base_classes: Vec<Path> = class
            .getattr(pyo3::intern!(py, "__bases__"))?
            .try_iter()?
            .filter_map(|base| base.ok())
            .filter_map(|base| canonical_path(&base))
            .collect();

        // Full MRO (nearest-first, includes the class itself at index 0).
        let mro: Vec<pyo3::Bound<pyo3::types::PyAny>> = class
            .getattr(pyo3::intern!(py, "__mro__"))?
            .try_iter()?
            .filter_map(|typ| typ.ok())
            .collect();

        // Ancestor closure: the MRO minus the class head.
        let base_classes: Vec<Path> = mro.iter().skip(1).filter_map(canonical_path).collect();

        // For each MRO class, its canonical path plus the names it owns directly
        // (`__dict__`); a member's owner is then the first MRO class that carries it.
        let mro_dicts: Vec<(Path, rustc_hash::FxHashSet<String>)> = mro
            .iter()
            .filter_map(|typ| {
                let path = canonical_path(typ)?;
                let names = typ
                    .getattr(pyo3::intern!(py, "__dict__"))
                    .ok()?
                    .try_iter()
                    .ok()?
                    .filter_map(|key| key.ok())
                    .filter_map(|key| key.extract::<String>().ok())
                    .collect();
                Some((path, names))
            })
            .collect();

        let owner_of = |py_name: &str| -> Option<Path> {
            mro_dicts
                .iter()
                .find(|(_, names)| names.contains(py_name))
                .map(|(path, _)| path.clone())
        };
        let mut member_owners: Vec<(String, Path)> = Vec::new();
        for method in methods {
            let py_name = method.name.name().as_py();
            if let Some(owner) = owner_of(py_name) {
                member_owners.push((py_name.to_owned(), owner));
            }
        }
        for property in properties {
            let py_name = property.name.name().as_py();
            if let Some(owner) = owner_of(py_name) {
                member_owners.push((py_name.to_owned(), owner));
            }
        }

        Ok((direct_base_classes, base_classes, member_owners))
    }

    /// Deduplicated live path: reconcile the captured hierarchy against the set of
    /// generated class newtype paths. Drops out-of-scope entries from the base lists and
    /// removes any member whose owner is an in-scope ancestor -- that member stays
    /// callable through the ancestor's `*Methods` supertrait, so nothing is lost. A
    /// member whose owner is out of scope (e.g. `object`, a C-level base, or a class not
    /// being generated) is kept and re-declared, exactly as on the non-deduplicated path.
    ///
    /// Returns the number of members dropped -- the direct size saving this class gets
    /// from the deduplicated model, weighed against the model's per-class overhead when
    /// [`Codegen::deduplicate_live_inheritance`] decides whether the class's inheritance
    /// component is worth deduplicating.
    ///
    /// [`Codegen::deduplicate_live_inheritance`]: crate::Codegen
    /// Deduplicated live path, step 1: filter the captured hierarchy to the in-scope
    /// classes and report `(dropped_forwarder_units, estimated_saving_bytes)` for the
    /// members deduplication would drop -- their forwarder-unit count (a mutable property
    /// counts as two; subtracted from [`Self::forwarder_units`] for the surviving-own
    /// tally) and the estimated bytes the flat model would otherwise re-emit for them,
    /// measured against `cfg` so a docs-disabled or generation-gated build is not credited
    /// bytes it never emits (the direct size saving the per-component cost model weighs).
    /// Members are NOT dropped yet; a class only drops
    /// them (via [`Self::apply_inheritance_dedup`]) once its whole component is judged worth
    /// deduplicating, because a flat class has no supertrait to inherit them through.
    pub(crate) fn filter_bases_report_droppable(
        &mut self,
        class_paths: &rustc_hash::FxHashSet<Path>,
        cfg: &Config,
    ) -> (usize, i64) {
        self.direct_base_classes
            .retain(|base| class_paths.contains(base));
        self.base_classes.retain(|base| class_paths.contains(base));

        let inherited = self.inherited_member_names();
        let mut dropped_units = 0usize;
        let mut saving = 0i64;
        for method in &self.methods {
            if inherited.contains(method.name.name().as_py()) {
                dropped_units += 1;
                saving += method.estimated_flat_size(cfg);
            }
        }
        for property in &self.properties {
            if inherited.contains(property.name.name().as_py()) {
                // A mutable property re-declares a getter and a setter, so it counts as two
                // forwarder units (mirrors `forwarder_units`).
                dropped_units += if property.is_mutable() { 2 } else { 1 };
                saving += property.estimated_flat_size(cfg);
            }
        }
        (dropped_units, saving)
    }

    /// Deduplicated live path, step 2: drop the members reachable through an in-scope
    /// ancestor's `*Methods` supertrait. Called only once this class's whole inheritance
    /// component has been judged worth deduplicating -- a flat class must keep every
    /// member, since it has no supertrait through which to inherit them.
    pub(crate) fn apply_inheritance_dedup(&mut self) {
        let inherited = self.inherited_member_names();
        self.methods
            .retain(|method| !inherited.contains(method.name.name().as_py()));
        self.properties
            .retain(|property| !inherited.contains(property.name.name().as_py()));
    }

    /// Names of members whose nearest MRO owner is an in-scope ancestor AND that are
    /// carried on a `*Methods` supertrait, so a subclass inherits them rather than
    /// re-declaring them.
    ///
    /// Only instance/callable methods and properties lower to trait items (see
    /// [`super::Function::generate`] / [`super::Property::generate`]); static methods,
    /// class methods and constructors (`__init__`) lower to INHERENT `impl` items, which
    /// Rust does not inherit across newtypes. Such a member must stay re-declared on the
    /// subclass -- exactly as the flat model does -- or it would be silently uncallable
    /// (e.g. a subclass with no own `__init__` would lose its constructor). Restricting
    /// the drop to trait-carried members is what keeps the partition lossless.
    fn inherited_member_names(&self) -> rustc_hash::FxHashSet<String> {
        let ancestors: rustc_hash::FxHashSet<Path> = self.base_classes.iter().cloned().collect();
        let mut trait_carried: rustc_hash::FxHashSet<&str> = self
            .methods
            .iter()
            .filter(|method| {
                matches!(
                    method.typ,
                    FunctionType::Method {
                        typ: MethodType::InstanceMethod | MethodType::Callable,
                        ..
                    }
                )
            })
            .map(|method| method.name.name().as_py())
            .collect();
        for property in &self.properties {
            trait_carried.insert(property.name.name().as_py());
        }
        self.member_owners
            .iter()
            .filter(|(name, owner)| {
                ancestors.contains(owner) && trait_carried.contains(name.as_str())
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Number of inherent forwarders the deduplicated model emits for this class's own
    /// members: one per method and getter-only property, two for a mutable property
    /// (getter + setter). The cost model charges the per-surviving-member forwarder tax
    /// against this.
    pub(crate) fn forwarder_units(&self) -> usize {
        self.methods.len()
            + self
                .properties
                .iter()
                .map(|property| if property.is_mutable() { 2 } else { 1 })
                .sum::<usize>()
    }

    /// Number of in-scope ancestors (after
    /// [`Self::filter_bases_report_droppable`] filtering).
    pub(crate) fn ancestor_count(&self) -> usize {
        self.base_classes.len()
    }

    /// Direct + transitive in-scope bases, used to union a class with its ancestors into
    /// one inheritance component.
    pub(crate) fn base_class_paths(&self) -> &[Path] {
        &self.base_classes
    }

    /// Deduplicated live path: record whether this class's inheritance component was
    /// judged worth deduplicating (see [`Codegen::deduplicate_live_inheritance`]). Every
    /// class in one component shares the same decision -- a deduplicated class cannot
    /// inherit from a flat one -- so the choice is made per component, not per class.
    ///
    /// [`Codegen::deduplicate_live_inheritance`]: crate::Codegen
    pub(crate) fn set_dedup_participant(&mut self, participate: bool) {
        self.is_dedup_participant = participate;
    }

    /// Whether this class emits the deduplicated object model (and thus references the
    /// synthetic root trait). Always `false` on the external-IR path, which gates the root
    /// trait on [`crate::Codegen`]'s IR check instead.
    pub(crate) fn is_dedup_participant(&self) -> bool {
        self.is_dedup_participant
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
            member_owners: Vec::new(),
            methods,
            properties,
            docstring,
            // Unused on the external-IR path (it uses the deduplicated model unconditionally).
            is_dedup_participant: false,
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

    /// This class's own generated members: inherent `impl` items, trait method
    /// declarations/bodies, per-type impl bodies, and (external-IR path only) the
    /// data needed to emit one inherent forwarder per callable name, keyed by the
    /// member's Python name.
    fn generate_members(
        &self,
        cfg: &Config,
        local_types: &super::LocalTypes,
        diagnostics: &mut Vec<GenerationDiagnostic>,
        import_mode: &ImportMode,
    ) -> Result<GeneratedMembers> {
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
        if import_mode.uses_dedup_model() {
            // The root/marker trait methods (`downcast`, `__pyo3_obj`, ...) exist only
            // on the external-IR path; reserve their names so a same-named Python
            // member is renamed instead of shadowing the generic handle/downcast API.
            scoped_function_names.reserve_root_trait_methods();
        }

        let mut struct_impl = proc_macro2::TokenStream::new();
        let mut method_defs = proc_macro2::TokenStream::new();
        let mut method_impls = proc_macro2::TokenStream::new();
        // (name, forwarders) per own member, in declaration order. Empty on the live
        // path; on the external-IR path each entry drives an inherent forwarder that
        // takes resolution precedence over every same-named ancestor trait method.
        let mut forwarders: Vec<(String, Vec<super::Forwarder>)> = Vec::new();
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
                    FunctionImplementation::Method(tm) => {
                        if !tm.forwarders.is_empty() {
                            forwarders.push((method.name.name().as_py().to_owned(), tm.forwarders));
                        }
                        method_defs.extend(tm.trait_fn);
                        method_impls.extend(tm.impl_fn);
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
                    FunctionImplementation::Method(tm) => {
                        if !tm.forwarders.is_empty() {
                            forwarders
                                .push((property.name.name().as_py().to_owned(), tm.forwarders));
                        }
                        method_defs.extend(tm.trait_fn);
                        method_impls.extend(tm.impl_fn);
                    }
                }
            }
        }
        scoped_function_names.validate_resolutions()?;

        Ok(GeneratedMembers {
            struct_impl,
            method_defs,
            method_impls,
            forwarders,
            inherent_idents: scoped_function_names.resolved_idents(),
        })
    }

    /// Build the inherent `pub fn` forwarders emitted on this newtype's own inherent
    /// `impl` (external-IR path only). See the mechanism note in [`Self::generate`].
    ///
    /// Two sources contribute:
    /// - Rule (a): this class's OWN members (`member_forwarders`), each delegating to
    ///   `<Self as CMethods>::name`.
    /// - Rule (b): a name declared by two or more of this class's ancestors that this
    ///   class does NOT itself declare (a diamond). Without an inherent method such a
    ///   name is ambiguous (E0034) or uncallable (E0599) for every caller import
    ///   combination. The nearest ancestor (MRO order) wins; the forwarder delegates to
    ///   `<Self as WinnerMethods>::name`. Ancestors are resolved through `all_classes`,
    ///   the GLOBAL class registry, so a diamond whose colliding ancestors live in
    ///   DIFFERENT modules is handled identically to a same-module one: the winner trait
    ///   is nameable from the subclass's module (module-relative via `local_types`), and
    ///   the forwarder compiles across the one generated crate.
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
    #[allow(clippy::too_many_arguments)]
    fn inherent_forwarders(
        &self,
        struct_ident: &syn::Ident,
        trait_ident: &syn::Ident,
        member_forwarders: &[(String, Vec<super::Forwarder>)],
        own_inherent_idents: &[String],
        local_types: &super::LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        cfg: &Config,
        import_mode: &ImportMode,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<proc_macro2::TokenStream> {
        // Every inherent identifier already present on the newtype, so a synthesized
        // rule-(b) forwarder can never collide (which would be E0201). Seed with the
        // boilerplate inherent methods every newtype carries, the always-in-scope
        // root/marker trait method names, and this class's OWN inherent methods --
        // constructors, static and class methods land on the inherent `impl` under a
        // Rust ident (`__init__` -> `new`) that `owns_name` (which compares Python
        // names) cannot see.
        let mut emitted: rustc_hash::FxHashSet<String> = super::naming::INHERENT_CLASS_METHODS
            .iter()
            .chain(super::naming::RESERVED_ROOT_TRAIT_METHODS.iter())
            .map(|name| (*name).to_owned())
            .chain(own_inherent_idents.iter().cloned())
            .collect();

        let render = |forwarder: &super::Forwarder, trait_path: &proc_macro2::TokenStream| {
            let super::Forwarder {
                ident,
                params,
                args,
                ret,
            } = forwarder;
            quote::quote! {
                #[inline]
                pub fn #ident<'py>(
                    &self,
                    py: ::pyo3::marker::Python<'py>,
                    #params
                ) -> ::pyo3::PyResult<#ret> {
                    <Self as #trait_path>::#ident(self, py, #args)
                }
            }
        };

        let mut forwarders_tokens = proc_macro2::TokenStream::new();

        // Rule (a): this class's own members. Their idents come from the same
        // allocator that reserved the boilerplate, so they are collision-free.
        let own_trait_path = quote::quote! { #trait_ident };
        for (_py_name, fwds) in member_forwarders {
            for forwarder in fwds {
                emitted.insert(forwarder.ident.to_string());
                forwarders_tokens.extend(render(forwarder, &own_trait_path));
            }
        }

        // Rule (b): names inherited from two or more ancestors (in ANY module, resolved
        // through the global `all_classes` registry) that this class does not itself
        // declare.
        let owns_name = |name: &str| {
            self.methods
                .iter()
                .any(|method| method.name.name().as_py() == name)
                || self
                    .properties
                    .iter()
                    .any(|property| property.name.name().as_py() == name)
        };
        // `name -> ancestors declaring it`, ancestors kept in nearest-first order.
        let mut declarers: rustc_hash::FxHashMap<String, Vec<&Path>> =
            rustc_hash::FxHashMap::default();
        // Preserve first-seen (nearest-first) order for deterministic emission.
        let mut collision_order: Vec<String> = Vec::new();
        for base in &self.base_classes {
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            let member_names = ancestor
                .methods
                .iter()
                .map(|method| method.name.name().as_py())
                .chain(
                    ancestor
                        .properties
                        .iter()
                        .map(|property| property.name.name().as_py()),
                );
            for member_name in member_names {
                let entry = declarers.entry(member_name.to_owned()).or_insert_with(|| {
                    collision_order.push(member_name.to_owned());
                    Vec::new()
                });
                entry.push(base);
            }
        }

        for name in &collision_order {
            let bases = &declarers[name];
            if bases.len() < 2 || owns_name(name) {
                continue;
            }
            // Nearest-first winner. `bases` is in `base_classes` order.
            let winner_base = bases[0];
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
                        self.name,
                        bases.len(),
                        winner_base,
                    ),
                );
                continue;
            };
            let winner_trait_tokens = quote::quote! { #winner_trait_path };
            let Some(winner_class) = all_classes.get(winner_base) else {
                continue;
            };
            // Replay the winner's member generation to recover the exact emitted
            // forwarder (ident and signature) for this name -- its Rust ident may have
            // been renamed by the winner's own collision handling, so it cannot be
            // reconstructed by hand.
            let winner_members =
                winner_class.generate_members(cfg, local_types, &mut Vec::new(), import_mode)?;
            let Some((_, fwds)) = winner_members
                .forwarders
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
                if !emitted.insert(ident) {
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
    fn detect_ambiguous_without_forwarders(
        &self,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) {
        let owns_name = |name: &str| {
            self.methods
                .iter()
                .any(|method| method.name.name().as_py() == name)
                || self
                    .properties
                    .iter()
                    .any(|property| property.name.name().as_py() == name)
        };
        // `name -> number of ancestors declaring it`, first-seen order for deterministic
        // diagnostics.
        let mut declarers: rustc_hash::FxHashMap<String, usize> = rustc_hash::FxHashMap::default();
        let mut collision_order: Vec<String> = Vec::new();
        for base in &self.base_classes {
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            let member_names = ancestor
                .methods
                .iter()
                .map(|method| method.name.name().as_py())
                .chain(
                    ancestor
                        .properties
                        .iter()
                        .map(|property| property.name.name().as_py()),
                );
            for member_name in member_names {
                let count = declarers.entry(member_name.to_owned()).or_insert_with(|| {
                    collision_order.push(member_name.to_owned());
                    0
                });
                *count += 1;
            }
        }
        for name in &collision_order {
            if declarers[name] >= 2 && !owns_name(name) {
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

    /// Generate the bindings for this class.
    ///
    /// `all_classes` is the GLOBAL class registry (full Python path -> [`Class`],
    /// spanning every module), consulted only on the deduplicated object model to
    /// synthesize inherent forwarders for names inherited from two or more ancestors
    /// (see the inherent-forwarder handling below). Because it is global, a diamond
    /// whose colliding ancestors span different modules is resolved exactly like a
    /// same-module one. When inherent forwarders are suppressed, it still drives a
    /// detection-only ambiguity diagnostic (no tokens emitted).
    pub fn generate(
        &self,
        cfg: &Config,
        local_types: &super::LocalTypes,
        enum_types: &rustc_hash::FxHashSet<Path>,
        diagnostics: &mut Vec<GenerationDiagnostic>,
        import_mode: &ImportMode,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
    ) -> Result<proc_macro2::TokenStream> {
        let mut output = proc_macro2::TokenStream::new();

        // Adaptive live path: an isolated class -- one that neither has an in-scope
        // ancestor nor is one -- gains nothing from the deduplicated object model, so it
        // emits with the flat model instead and avoids that model's per-class overhead
        // (root/marker impls, inherent forwarders, supertrait indirection). Participants
        // and the external-IR path keep the deduplicated model. `ImportMode::Live` and
        // `ImportMode::LiveDeduped` resolve imports identically, so this only changes the
        // emitted object model, never the runtime import behavior.
        let flat_mode = ImportMode::Live;
        let import_mode =
            if matches!(import_mode, ImportMode::LiveDeduped) && !self.is_dedup_participant {
                &flat_mode
            } else {
                import_mode
            };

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

        // Deduplicated model only (external-IR and live participants): the newtype is a
        // `#[repr(transparent)]` wrapper over its single `Py<PyAny>` field, which is what
        // makes the zero-cost upcast pointer-retag sound. A flat class (a live
        // isolated class) omits the attr, staying byte-identical to the non-deduplicated
        // live output.
        let uses_dedup_model = import_mode.uses_dedup_model();
        let struct_repr_attr = if uses_dedup_model {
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

        // Generate this class's own members (methods + properties). Factored out so
        // the external-IR diamond handling below can replay a DIFFERENT class's member
        // generation to recover the exact emitted forwarder for an inherited name.
        let GeneratedMembers {
            struct_impl,
            method_defs,
            method_impls,
            forwarders: member_forwarders,
            inherent_idents: member_inherent_idents,
        } = self.generate_members(cfg, local_types, diagnostics, import_mode)?;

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

        if import_mode.uses_dedup_model() {
            // External-IR path: emit a supertrait hierarchy so a descendant newtype
            // inherits its ancestors' methods/properties. This type's OWN members are
            // carried as default-bodied methods (emitted by `Function::generate` /
            // `Property::generate` in this mode), reaching the Python handle
            // generically via the synthetic root trait's `__pyo3_obj()` accessor.
            // Every ancestor (the full transitive chain) plus the root receive an
            // impl satisfying its supertrait bound; those impls are UNCONDITIONALLY
            // empty (`method_impls` is empty in this mode).
            //
            // Ambiguity between same-named members declared on more than one in-scope
            // `*Methods` trait (E0034) is NOT resolved at the trait layer. Instead the
            // newtype carries an INHERENT forwarder per callable name (built below): an
            // inherent method takes resolution precedence over every same-named trait
            // method for a concrete receiver, so a call binds to exactly one item no
            // matter which ancestor traits the caller imports. Each forwarder delegates
            // through UFCS (`<Self as SomeMethods>::name(...)`) and never names
            // `__pyo3_obj`, so it stays sound in a concrete impl.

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

            // Per-ancestor impls for the full transitive chain, satisfying each
            // ancestor `*Methods` supertrait bound. These are unconditionally empty:
            // every callable name is served by the inherent forwarders below, so no
            // trait method is overridden here.
            let ancestor_impls: proc_macro2::TokenStream = self
                .base_classes
                .iter()
                .filter_map(|base| methods_trait_path(base, local_types, enum_types))
                .map(|trait_path| {
                    quote::quote! {
                        #[automatically_derived]
                        impl #trait_path for #struct_ident {}
                    }
                })
                .collect();

            // Inherent forwarders. Emitting one `pub fn` per callable name on the
            // newtype makes that name resolve to a single inherent item regardless of
            // how many ancestor `*Methods` traits are in scope at the call site. Gated
            // by `generate_inherent_forwarders` (default on): when disabled, the whole
            // inherent `impl` block is omitted and members are reached only through the
            // `*Methods` traits -- a large size reduction for wide hierarchies. Leaving
            // the block (empty or not) unchanged when enabled keeps the default output
            // byte-identical.
            let inherent_forwarder_impl = if cfg.generate_inherent_forwarders {
                let inherent_forwarders = self.inherent_forwarders(
                    &struct_ident,
                    &trait_ident,
                    &member_forwarders,
                    &member_inherent_idents,
                    local_types,
                    enum_types,
                    all_classes,
                    cfg,
                    import_mode,
                    diagnostics,
                )?;
                quote::quote! {
                    #[automatically_derived]
                    impl #struct_ident {
                        #inherent_forwarders
                    }
                }
            } else {
                // Inherent forwarders suppressed (`--no-inherent-forwarders` mode):
                // the whole inherent `impl` block is omitted, so a name inherited from two
                // or more ancestors has no inherent method to disambiguate it and stays
                // ambiguous (E0034) for a consumer importing more than one ancestor
                // `*Methods` trait. Run a detection-only pass that warns per such name.
                // Byte-neutral by construction: it emits no tokens (the branch's value is
                // the empty stream below), only appends diagnostics.
                self.detect_ambiguous_without_forwarders(all_classes, diagnostics);
                proc_macro2::TokenStream::new()
            };

            output.extend(quote::quote! {
                /// These methods are defined on the owning Python object wrapper.
                #[doc(alias = #struct_ident_str)]
                #[automatically_derived]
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
                #ancestor_impls
                #inherent_forwarder_impl
            });

            // Generic type marker for this newtype. Records the registered
            // Python class name and the unchecked wrap/unwrap of the underlying
            // handle (sound because the newtype is `#[repr(transparent)]`).
            output.extend(quote::quote! {
                #[automatically_derived]
                impl #marker_trait_path for #struct_ident {
                    const PY_CLASS: &'static str = #object_name;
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
                            #[inline]
                            fn as_ref(&self) -> &#ancestor_path {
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
