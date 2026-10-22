use super::Type;
use crate::planning::{KnownTypeResolution, LocalTypes, Path};
use quote::quote;
use std::rc::Rc;

/// Private branch observations, not the public precision reason taxonomy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Mapping {
    #[default]
    Direct,
    Dynamic,
    Local {
        is_enum: bool,
    },
    #[cfg(feature = "numpy")]
    Numpy,
    #[cfg(feature = "numpy")]
    TypedNumpy,
    LiteralUnion,
    LiteralUnionFallback(super::literal_union::FallbackReason),
    DictionaryHandle {
        hashable_key: bool,
        dynamic_value: bool,
    },
    SetHandle,
    FrozenSetHandle,
    TupleHandle,
    MissingCollectionWrapper,
}

/// Children exist only for types whose tokens are nested in the chosen mapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Resolution {
    pub(crate) mapping: Mapping,
    pub(crate) reference: Option<Rc<NamedReference>>,
    pub(crate) children: Vec<Self>,
}

/// Identity from the original lookup namespace, never reconstructed from Rust tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NamedReference {
    pub(crate) scope: Option<Rc<Path>>,
    pub(crate) target: ReferenceTarget,
    pub(crate) via_export: Option<Rc<Path>>,
    pub(crate) enum_reference: Option<EnumReferenceEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnumReferenceEvidence {
    pub(crate) bound_symbol: Rc<Path>,
    pub(crate) symbol: Rc<Path>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReferenceTarget {
    Local(Rc<Path>),
    External,
    Unresolved,
}

#[derive(Debug, Clone)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "retained for the private analysis API; default entry points intentionally discard it"
    )
)]
pub(crate) struct TypeDecision {
    pub(crate) input: Type,
    pub(crate) owned: proc_macro2::TokenStream,
    pub(crate) borrowed: proc_macro2::TokenStream,
    /// The existing lowering flag, not a measure of all erased annotation detail.
    pub(crate) contains_py_any: bool,
    /// Complete-namespace lowering retained beside the final selected mapping. This preserves
    /// dependency causes for children erased by a selected dynamic dictionary/set handle.
    pub(crate) original_resolution: Option<Rc<Resolution>>,
    pub(crate) resolution: Resolution,
}

#[derive(Debug, Clone)]
pub(crate) struct LoweredType {
    pub(crate) tokens: proc_macro2::TokenStream,
    /// The selected argument form is anonymous `impl Trait`, carried from the
    /// lowering branch that chose it rather than inferred from rendered tokens.
    pub(crate) argument_impl_trait: bool,
    pub(crate) decision: TypeDecision,
}

impl quote::ToTokens for LoweredType {
    fn to_tokens(&self, tokens: &mut proc_macro2::TokenStream) {
        tokens.extend(self.tokens.clone());
    }
}

impl Type {
    pub(crate) fn into_rs_owned_observed(self, local_types: &LocalTypes) -> LoweredType {
        self.into_rs_observed(local_types, false, false)
    }

    pub(crate) fn into_rs_borrowed_observed(self, local_types: &LocalTypes) -> LoweredType {
        self.into_rs_observed(local_types, true, false)
    }

    pub(crate) fn into_rs_owned_observed_with_explicit_none(
        self,
        local_types: &LocalTypes,
        declared: bool,
    ) -> LoweredType {
        self.into_rs_observed(local_types, false, declared)
    }

    pub(crate) fn into_rs_borrowed_observed_with_explicit_none(
        self,
        local_types: &LocalTypes,
        declared: bool,
    ) -> LoweredType {
        self.into_rs_observed(local_types, true, declared)
    }

    pub(crate) fn into_rs_literal_union_observed(
        self,
        local_types: &LocalTypes,
        helper_path: &syn::Path,
        plan: &super::literal_union::Plan,
        borrowed: bool,
    ) -> LoweredType {
        let input = self;
        let helper_type = quote::quote!(#helper_path);
        let owned = if plan.is_optional() {
            quote::quote!(::std::option::Option<#helper_type>)
        } else {
            helper_type.clone()
        };
        let borrowed_type = if borrowed {
            if plan.is_optional() {
                quote::quote!(::std::option::Option<&#helper_type>)
            } else {
                quote::quote!(&#helper_type)
            }
        } else {
            owned.clone()
        };
        let resolution = Resolution {
            mapping: Mapping::LiteralUnion,
            reference: None,
            children: Vec::new(),
        };
        LoweredType {
            tokens: borrowed_type.clone(),
            argument_impl_trait: false,
            decision: TypeDecision {
                input,
                owned,
                borrowed: borrowed_type,
                contains_py_any: false,
                original_resolution: local_types
                    .has_selection()
                    .then(|| Rc::new(resolution.clone())),
                resolution,
            },
        }
    }

    pub(crate) fn mark_literal_union_fallback(
        mut lowered: LoweredType,
        reason: super::literal_union::FallbackReason,
    ) -> LoweredType {
        lowered.decision.resolution.mapping = Mapping::LiteralUnionFallback(reason);
        if let Some(original) = lowered.decision.original_resolution.as_mut() {
            Rc::make_mut(original).mapping = Mapping::LiteralUnionFallback(reason);
        }
        lowered
    }

    fn into_rs_observed(
        self,
        local_types: &LocalTypes,
        borrowed: bool,
        declared: bool,
    ) -> LoweredType {
        // Copy the input once per signature slot, never once per recursive node.
        let input = self.clone();
        let original_resolution = local_types.has_selection().then(|| {
            Rc::new(
                self.clone()
                    .into_rs_with_explicit_none(&local_types.original_view(), declared, true)
                    .resolution,
            )
        });
        let output = self.into_rs_with_explicit_none(local_types, declared, true);
        let decision = TypeDecision {
            input,
            owned: (*output.owned).clone(),
            borrowed: (*output.borrowed).clone(),
            contains_py_any: output.contains_py_any,
            original_resolution,
            resolution: output.resolution,
        };
        // The observation clones tokens, not their Rc owner. Drop the other direction
        // before extracting so identical owned/borrowed mappings retain the invariant.
        let selected = if borrowed {
            drop(output.owned);
            output.borrowed
        } else {
            drop(output.borrowed);
            output.owned
        };
        LoweredType {
            tokens: Rc::into_inner(selected).expect("the other token owner was dropped above"),
            argument_impl_trait: borrowed && output.argument_impl_trait,
            decision,
        }
    }

    #[cfg(test)]
    fn into_rs(self, local_types: &LocalTypes) -> OutputType {
        self.into_rs_with_explicit_none(local_types, false, true)
    }

    fn into_rs_with_explicit_none(
        self,
        local_types: &LocalTypes,
        declared: bool,
        root: bool,
    ) -> OutputType {
        match self {
            Self::PyAny | Self::Unknown => OutputType::new_dynamic(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                quote!(impl ::pyo3::IntoPyObject<'py>),
            ),
            Self::Other(type_name) => Self::map_type(type_name, local_types),

            // Primitives
            Self::PyBool => OutputType::new_identical(quote!(::core::primitive::bool)),
            Self::PyBytes => OutputType::new(
                quote!(::std::vec::Vec<::core::primitive::u8>),
                quote!(&[::core::primitive::u8]),
            ),
            // `&[u8]: IntoPyObject` always builds an immutable `PyBytes`, so lowering
            // `bytearray` to the same `Vec<u8>`/`&[u8]` shape as `bytes` would silently
            // forward a Python `bytearray` parameter as `bytes` instead of a mutable
            // `bytearray`. Fall back to the native `Bound<'py, PyByteArray>` handle
            // (same pattern as `PySlice` below) so it round-trips as a genuine mutable
            // bytearray in both directions.
            Self::PyByteArray => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyByteArray>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyByteArray>),
            ),
            Self::PyFloat => OutputType::new_identical(quote!(::core::primitive::f64)),
            Self::PyInt => OutputType::new_identical(quote!(::core::primitive::i64)),
            Self::PyString => OutputType::new(
                quote!(::std::string::String),
                quote!(&::core::primitive::str),
            ),

            // Enums
            Self::Optional(inner_type) => {
                let inner_type =
                    inner_type.into_rs_with_explicit_none(local_types, declared, false);
                let contains_py_any = inner_type.contains_py_any;
                let resolution = inner_type.resolution;
                let inner_type = inner_type.owned;
                OutputType::new_identical_with_dynamic(
                    quote!(::std::option::Option<#inner_type>),
                    contains_py_any,
                )
                .with_children(vec![resolution])
            }
            Self::Union(_inner_types) => {
                // A union names no Rust enum or conversion, so it stays dynamic.
                OutputType::new_dynamic(
                    quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                    quote!(impl ::pyo3::IntoPyObject<'py>),
                )
            }
            Self::PyNone => {
                if declared && root {
                    // The dispatcher performs an explicit Python `None` check before
                    // returning this unit type; PyO3 does not provide unit extraction.
                    OutputType::new_identical(quote!(()))
                } else {
                    OutputType::new_dynamic(
                        quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                        quote!(impl ::pyo3::IntoPyObject<'py>),
                    )
                }
            }

            // Collections
            // A collection-protocol container lowers to the generic
            // `PyCollection<T>` wrapper emitted once on the external-IR path. The
            // element type resolves through `local_types` exactly like any other class
            // reference. The wrapper itself is referenced via a module-relative path
            // carried separately from Python-name resolution in `LocalTypes` (see
            // `Module::generate`); if that support path is absent, fall back safely to
            // a dynamic handle.
            Self::Collection(inner_type) => {
                // The generic `PyCollection<T>` wrapper exists only when the external-IR
                // path emits it (its module-relative path is carried separately in
                // `local_types`). When that path is absent — the live path never
                // emits the wrapper, and never produces `Type::Collection` either — fall
                // back to the untyped handle instead of referencing an undefined type.
                let wrapper: Option<syn::Path> = local_types
                    .collection_wrapper()
                    .map(|local_type| local_type.rust_path().clone());
                match wrapper {
                    Some(wrapper) => {
                        let inner_type =
                            inner_type.into_rs_with_explicit_none(local_types, declared, false);
                        let contains_py_any = inner_type.contains_py_any;
                        let resolution = inner_type.resolution;
                        let inner_type = inner_type.owned;
                        OutputType::new_with_dynamic(
                            quote!(#wrapper<#inner_type>),
                            quote!(&#wrapper<#inner_type>),
                            contains_py_any,
                        )
                        .with_children(vec![resolution])
                    }
                    None => OutputType::new_dynamic(
                        quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                        quote!(impl ::pyo3::IntoPyObject<'py>),
                    )
                    .with_mapping(Mapping::MissingCollectionWrapper),
                }
            }
            // Lower a fixed-shape numeric array to a Rust fixed-size array.
            // Row-major nesting: the first dimension is the outermost, so
            // `dims == [M, N]` yields `[[T; N]; M]`. The element type maps exactly
            // like a scalar of the same Python type.
            Self::FixedArray(elem, dims) => {
                let elem_ty = elem.into_rs_with_explicit_none(local_types, declared, false);
                let contains_py_any = elem_ty.contains_py_any;
                let resolution = elem_ty.resolution;
                let elem_ty = elem_ty.owned;
                let mut owned = quote!(#elem_ty);
                for &dim in dims.iter().rev() {
                    let len = proc_macro2::Literal::usize_unsuffixed(dim);
                    owned = quote!([#owned; #len]);
                }
                OutputType::new_with_dynamic(quote!(#owned), quote!(&#owned), contains_py_any)
                    .with_children(vec![resolution])
            }
            Self::PyDict {
                key_type,
                value_type,
            } => {
                let value_type =
                    value_type.into_rs_with_explicit_none(local_types, declared, false);
                let hashable_key = key_type.is_hashable_key(local_types);
                if hashable_key && !value_type.contains_py_any {
                    let key_type =
                        key_type.into_rs_with_explicit_none(local_types, declared, false);
                    let resolutions = vec![key_type.resolution, value_type.resolution];
                    let key_type = key_type.owned;
                    let value_type = value_type.owned;
                    OutputType::new(
                        quote!(::std::collections::HashMap<#key_type, #value_type>),
                        quote!(&::std::collections::HashMap<#key_type, #value_type>),
                    )
                    .with_children(resolutions)
                } else {
                    OutputType::new(
                        quote!(::pyo3::Bound<'py, ::pyo3::types::PyDict>),
                        quote!(impl ::pyo3::IntoPyObject<'py, Target = ::pyo3::types::PyDict>),
                    )
                    .with_argument_impl_trait()
                    .with_mapping(Mapping::DictionaryHandle {
                        hashable_key,
                        dynamic_value: value_type.contains_py_any,
                    })
                }
            }
            // `&HashSet<T>: IntoPyObject` always builds a *mutable* `PySet` via
            // `PySet::new`, so lowering a hashable-element `frozenset[T]` to `HashSet<T>`
            // would silently forward it as a mutable `set`, breaking hashing/isinstance
            // on the Python side. Always fall back to the native
            // `Bound<'py, PyFrozenSet>` handle, regardless of whether the element type
            // is Rust-hashable, so it round-trips as a genuine frozenset in both
            // directions.
            Self::PyFrozenSet(_inner_type) => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyFrozenSet>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyFrozenSet>),
            )
            .with_mapping(Mapping::FrozenSetHandle),
            Self::PyList(inner_type) => {
                let inner_type =
                    inner_type.into_rs_with_explicit_none(local_types, declared, false);
                let contains_py_any = inner_type.contains_py_any;
                let resolution = inner_type.resolution;
                let inner_type = inner_type.owned;
                OutputType::new_with_dynamic(
                    quote!(::std::vec::Vec<#inner_type>),
                    quote!(&[#inner_type]),
                    contains_py_any,
                )
                .with_children(vec![resolution])
            }
            Self::PySet(inner_type) => {
                // Only lower to a typed `HashSet<T>` when the element is known to be
                // Rust-hashable: a primitive, or a generated mirror `enum` (which derives
                // `Eq`/`Hash`). A generated *class* newtype is not hashable (it derives
                // only `Debug`), so a `set[SomeClass]` must fall back to the untyped
                // `Bound<PySet>` rather than a `HashSet<SomeClass>` that fails to compile
                // (`SomeClass: Eq + Hash` unsatisfied). The enum case is resolved via
                // `LocalType::is_enum` (the resolver now carries type kinds), so
                // `set[SomeEnum]` lowers to `HashSet<Enum>`.
                if inner_type.is_hashable_key(local_types) {
                    let inner_type =
                        inner_type.into_rs_with_explicit_none(local_types, declared, false);
                    let resolution = inner_type.resolution;
                    let inner_type = inner_type.owned;
                    OutputType::new(
                        quote!(::std::collections::HashSet<#inner_type>),
                        quote!(&::std::collections::HashSet<#inner_type>),
                    )
                    .with_children(vec![resolution])
                } else {
                    OutputType::new(
                        quote!(::pyo3::Bound<'py, ::pyo3::types::PySet>),
                        quote!(&::pyo3::Bound<'py, ::pyo3::types::PySet>),
                    )
                    .with_mapping(Mapping::SetHandle)
                }
            }
            Self::PyTuple(inner_types) => {
                if inner_types.len() < 2
                    || inner_types.len() > 12
                    || (inner_types.len() == 2 && inner_types.last() == Some(&Self::PyEllipsis))
                    || inner_types.iter().any(is_unpacked_tuple_segment)
                {
                    OutputType::new(
                        quote!(::pyo3::Bound<'py, ::pyo3::types::PyTuple>),
                        quote!(&::pyo3::Bound<'py, ::pyo3::types::PyTuple>),
                    )
                    .with_mapping(Mapping::TupleHandle)
                } else {
                    let mut contains_py_any = false;
                    let mut types = Vec::with_capacity(inner_types.len());
                    let mut resolutions = Vec::with_capacity(inner_types.len());
                    for inner in inner_types {
                        let output = inner.into_rs_with_explicit_none(local_types, declared, false);
                        contains_py_any |= output.contains_py_any;
                        types.push(output.owned);
                        resolutions.push(output.resolution);
                    }
                    OutputType::new_identical_with_dynamic(quote!((#(#types),*)), contains_py_any)
                        .with_children(resolutions)
                }
            }

            // Additional types - std
            // pyo3 0.30 only implements `FromPyObject` for the combined
            // `::std::net::IpAddr` enum (see `pyo3::conversions::std::ipaddr`), not for
            // `Ipv4Addr`/`Ipv6Addr` individually, so an owned/return-position type of a
            // bare `Ipv4Addr`/`Ipv6Addr` would fail to compile wherever it is extracted
            // (`PyAnyMethods::extract`). Fall back to the shared `IpAddr` for the owned
            // side. `IntoPyObject` IS implemented for `Ipv4Addr`/`Ipv6Addr` directly, so
            // the parameter/into-python (borrowed) side keeps the precise type.
            Self::IpV4Addr => {
                OutputType::new(quote!(::std::net::IpAddr), quote!(::std::net::Ipv4Addr))
            }
            Self::IpV6Addr => {
                OutputType::new(quote!(::std::net::IpAddr), quote!(::std::net::Ipv6Addr))
            }
            Self::Path => OutputType::new(quote!(::std::path::PathBuf), quote!(&::std::path::Path)),
            // `std::ops::Range` cannot carry omitted or negative bounds, a step, or the
            // length-dependent normalization of `PySlice::indices`, so slices stay Python objects.
            Self::PySlice => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PySlice>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PySlice>),
            ),

            // Additional types - num-complex
            #[cfg(feature = "num-complex")]
            Self::PyComplex => OutputType::new_identical(quote!(::num_complex::Complex64)),
            #[cfg(not(feature = "num-complex"))]
            Self::PyComplex => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyComplex>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyComplex>),
            ),

            // Additional types - datetime
            #[cfg(not(Py_LIMITED_API))]
            Self::PyDate => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyDate>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyDate>),
            ),
            #[cfg(not(Py_LIMITED_API))]
            Self::PyDateTime => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyDateTime>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyDateTime>),
            ),
            Self::PyDelta => {
                // `Duration` does not round-trip cleanly through PyO3 conversion traits yet.
                // OutputType::new_identical(quote!(::std::time::Duration))
                OutputType::new_dynamic(
                    quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                    quote!(impl ::pyo3::IntoPyObject<'py>),
                )
            }
            #[cfg(not(Py_LIMITED_API))]
            Self::PyTime => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyTime>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyTime>),
            ),
            #[cfg(not(Py_LIMITED_API))]
            Self::PyTzInfo => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyTzInfo>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyTzInfo>),
            ),

            // Python-specific types
            Self::PyCapsule => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyCapsule>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyCapsule>),
            ),
            Self::PyCFunction => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyCFunction>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyCFunction>),
            ),
            #[cfg(not(Py_LIMITED_API))]
            Self::PyCode => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyCode>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyCode>),
            ),
            Self::PyEllipsis => {
                // `...` has no Rust counterpart and its semantics stay deferred, so it lowers
                // dynamically.
                OutputType::new_dynamic(
                    quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                    quote!(impl ::pyo3::IntoPyObject<'py>),
                )
            }
            #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
            Self::PyFrame => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyFrame>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyFrame>),
            ),
            #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
            Self::PyFunction { .. } => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyFunction>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyFunction>),
            ),
            #[cfg(not(all(not(Py_LIMITED_API), not(PyPy))))]
            Self::PyFunction { .. } => OutputType::new_dynamic(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                quote!(impl ::pyo3::IntoPyObject<'py>),
            ),
            Self::PyModule => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyModule>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyModule>),
            ),
            #[cfg(not(PyPy))]
            Self::PySuper => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PySuper>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PySuper>),
            ),
            Self::PyTraceback => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyTraceback>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyTraceback>),
            ),
            Self::PyType => OutputType::new(
                quote!(::pyo3::Bound<'py, ::pyo3::types::PyType>),
                quote!(&::pyo3::Bound<'py, ::pyo3::types::PyType>),
            ),
        }
    }

    /// Resolve a Python type name to its lookup [`Path`], unless it cannot name a
    /// local type at all.
    ///
    /// A Python type name never legitimately contains `::`, the Rust path separator.
    /// But a string annotation on the live path is captured verbatim and is never
    /// validated as an expression (no `eval_str`/`get_type_hints`), so a member such
    /// as `x: "Foo::Bar"` reaches type lowering unchanged. Feeding it to
    /// [`Path::from_py`] -- which asserts the absence of `::` in debug builds, the
    /// profile Cargo uses to compile build scripts -- would abort generation. Such a
    /// name can never match a generated local type, so treat it as absent and let the
    /// caller fall back to a dynamic `PyAny`.
    fn local_type_path(type_name: &str) -> Option<Path> {
        // Ignore any subscript (`Foo[int]` -> `Foo`) so a parameterized reference to a
        // generated local type resolves to that type -- matching `map_type` -- instead
        // of being treated as non-local and redundantly re-preconverted in
        // hashability checks. A path bearing `::` is never a valid local type.
        let base = type_name
            .split_once('[')
            .map_or(type_name, |(head, _)| head);
        (!base.contains("::")).then(|| Path::from_py(base))
    }

    /// Whether this type references a locally-generated mirror `enum`. A mirror enum
    /// derives `Eq`/`Hash` (unlike a class newtype, which derives only `Debug`), so a
    /// `set[Enum]` element can lower to a typed `HashSet<Enum>` instead of `Bound<PySet>`.
    /// Resolution mirrors `map_type`: a subscript is ignored and the base must be a
    /// single-segment local type registered as an enum.
    fn is_local_enum(&self, local_types: &LocalTypes) -> bool {
        let Self::Other(type_name) = self else {
            return false;
        };
        let Some(path) = Self::local_type_path(type_name) else {
            return false;
        };
        if let Some(classification) =
            local_types.classify_original(&path, type_name, path.to_py().as_str(), || {
                Self::try_map_external_type(type_name).is_some()
            })
        {
            return match classification {
                KnownTypeResolution::Local(known) => {
                    let selected_enum = if local_types.is_original_view() {
                        local_types.original_is_enum(&known)
                    } else {
                        local_types.selected_is_enum(&known)
                    };
                    selected_enum
                        || (local_types.enum_alias_identity()
                            && local_types
                                .get(&path)
                                .is_some_and(|local_type| local_type.is_enum))
                }
                KnownTypeResolution::External => false,
                KnownTypeResolution::Unresolved => {
                    local_types.enum_alias_identity()
                        && local_types
                            .get(&path)
                            .is_some_and(|local_type| local_type.is_enum)
                }
            };
        }
        local_types
            .get(&path)
            .is_some_and(|local_type| local_type.is_enum)
    }

    /// Whether this type lowers to a Rust type usable as a `HashMap`/`HashSet` key:
    /// a primitive with `Eq + Hash`, or a locally-generated mirror `enum` (which
    /// derives `Eq + Hash`; see `syntax::enumeration`). A generated *class* newtype
    /// derives only `Debug` and is deliberately excluded, so a `dict`/`set` keyed on a
    /// class degrades to the untyped `Bound<PyDict>`/`Bound<PySet>`. Shared by the dict
    /// and set gates so the two can never drift.
    fn is_hashable_key(&self, local_types: &LocalTypes) -> bool {
        self.is_hashable() || self.is_local_enum(local_types)
    }

    fn map_type(type_name: String, local_types: &LocalTypes) -> OutputType {
        // Try to map the local types
        let type_name_without_delimiters = type_name
            .split_once('[')
            .map_or_else(|| type_name.as_ref(), |s| s.0);
        if let Some(path) = Self::local_type_path(type_name_without_delimiters) {
            if let Some(classification) = local_types.classify_original(
                &path,
                &type_name,
                type_name_without_delimiters,
                || Self::try_map_external_type(&type_name).is_some(),
            ) {
                match classification {
                    KnownTypeResolution::Local(known) => {
                        let is_enum = known.is_enum
                            || (local_types.enum_alias_identity()
                                && local_types
                                    .get(&path)
                                    .is_some_and(|local_type| local_type.is_enum));
                        let via_export = if is_enum && local_types.enum_alias_identity() {
                            // Enum identity lowering targets the canonical owner directly.
                            // Retaining the authored Rust export alias would add an
                            // unsupported selection edge when import emission is disabled.
                            None
                        } else {
                            known.via_export.clone().or_else(|| {
                                known
                                    .emitted
                                    .as_ref()
                                    .and_then(|local| local.via_export.clone())
                            })
                        };
                        let enum_reference =
                            (is_enum && local_types.enum_alias_identity()).then(|| {
                                EnumReferenceEvidence {
                                    bound_symbol: Rc::new(local_types.bound_lookup_path(&path)),
                                    symbol: known.definition.clone(),
                                }
                            });
                        let reference = Some(NamedReference {
                            scope: local_types.annotation_scope(),
                            target: ReferenceTarget::Local(known.definition.clone()),
                            via_export,
                            enum_reference,
                        });
                        if let Some(local_type) = local_types.selected_local_for_emission(&known) {
                            let rust_path = local_type.rust_path();
                            return OutputType::new(quote!(#rust_path), quote!(&#rust_path))
                                .with_mapping(Mapping::Local { is_enum })
                                .with_reference(reference);
                        }
                        if local_types.is_original_view() {
                            // An unavailable original local has no emitted Rust path. Keep an
                            // inert token only to preserve container shape and dependency causes;
                            // this original pass is evidence and is never emitted.
                            return OutputType::new(quote!(()), quote!(&()))
                                .with_mapping(Mapping::Local { is_enum })
                                .with_reference(reference);
                        }
                        return OutputType::new_dynamic(
                            quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                            quote!(impl ::pyo3::IntoPyObject<'py>),
                        )
                        .with_reference(reference);
                    }
                    KnownTypeResolution::External => {
                        if let Some(external_type) =
                            Self::try_map_annotation_type(&type_name, local_types)
                        {
                            return external_type.with_reference(Some(NamedReference {
                                scope: local_types.annotation_scope(),
                                target: ReferenceTarget::External,
                                via_export: None,
                                enum_reference: None,
                            }));
                        }
                        return OutputType::new_dynamic(
                            quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                            quote!(impl ::pyo3::IntoPyObject<'py>),
                        )
                        .with_reference(Some(NamedReference {
                            scope: local_types.annotation_scope(),
                            target: ReferenceTarget::Unresolved,
                            via_export: None,
                            enum_reference: None,
                        }));
                    }
                    KnownTypeResolution::Unresolved => {
                        if !local_types.enum_alias_identity()
                            || !local_types
                                .get(&path)
                                .is_some_and(|local_type| local_type.is_enum)
                        {
                            return OutputType::new_dynamic(
                                quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
                                quote!(impl ::pyo3::IntoPyObject<'py>),
                            )
                            .with_reference(Some(NamedReference {
                                scope: local_types.annotation_scope(),
                                target: ReferenceTarget::Unresolved,
                                via_export: None,
                                enum_reference: None,
                            }));
                        }
                    }
                }
            }
            if let Some(relative_path) = local_types.get(&path) {
                let enum_reference = if relative_path.is_enum && local_types.enum_alias_identity() {
                    relative_path
                        .definition
                        .as_ref()
                        .map(|definition| EnumReferenceEvidence {
                            bound_symbol: Rc::new(local_types.bound_lookup_path(&path)),
                            symbol: definition.clone(),
                        })
                } else {
                    None
                };
                let via_export = if relative_path.is_enum && local_types.enum_alias_identity() {
                    None
                } else {
                    relative_path.via_export.clone()
                };
                let reference = relative_path
                    .definition
                    .clone()
                    .map(|definition| NamedReference {
                        scope: local_types.annotation_scope(),
                        target: ReferenceTarget::Local(definition),
                        via_export,
                        enum_reference,
                    });
                let is_enum = relative_path.is_enum;
                let relative_path = relative_path.rust_path();
                return OutputType::new(quote!(#relative_path), quote!(&#relative_path))
                    .with_mapping(Mapping::Local { is_enum })
                    .with_reference(reference);
            }
        }

        // External adapters are fallback mappings. An explicitly generated local type
        // with the same spelling remains the source of truth.
        if let Some(external_type) = Self::try_map_annotation_type(&type_name, local_types) {
            return external_type.with_reference(Some(NamedReference {
                scope: local_types.annotation_scope(),
                target: ReferenceTarget::External,
                via_export: None,
                enum_reference: None,
            }));
        }

        // Unhandled types
        OutputType::new_dynamic(
            quote!(::pyo3::Bound<'py, ::pyo3::types::PyAny>),
            quote!(impl ::pyo3::IntoPyObject<'py>),
        )
        .with_reference(Some(NamedReference {
            scope: local_types.annotation_scope(),
            target: ReferenceTarget::Unresolved,
            via_export: None,
            enum_reference: None,
        }))
    }

    fn try_map_annotation_type(type_name: &str, local_types: &LocalTypes) -> Option<OutputType> {
        #[cfg(not(feature = "numpy"))]
        let _ = local_types;
        #[cfg(feature = "numpy")]
        if local_types.typed_numpy() {
            if let Ok(plan) = super::numpy_array::plan_static(type_name, true) {
                return Some(
                    OutputType::new(
                        plan.emit(super::numpy_array::TypePosition::Owned),
                        plan.emit(super::numpy_array::TypePosition::Borrowed),
                    )
                    .with_mapping(Mapping::TypedNumpy),
                );
            }
        }
        Self::try_map_external_type(type_name)
    }

    fn try_map_external_type(type_name: &str) -> Option<OutputType> {
        // Only the feature-gated adapters below map other packages' types; a general mapping
        // needs a specified target type and conversions.
        let base_type = type_name
            .split_once('[')
            .map_or(type_name, |(base_type, _)| base_type);
        match base_type {
            #[cfg(feature = "numpy")]
            "numpy.ndarray" => Some(
                OutputType::new(
                    quote!(::pyo3::Bound<'py, ::numpy::PyUntypedArray>),
                    quote!(&::pyo3::Bound<'py, ::numpy::PyUntypedArray>),
                )
                .with_mapping(Mapping::Numpy),
            ),
            #[cfg(feature = "numpy")]
            "numpy.typing.NDArray" => Some(
                OutputType::new(
                    quote!(::pyo3::Bound<'py, ::numpy::PyUntypedArray>),
                    quote!(&::pyo3::Bound<'py, ::numpy::PyUntypedArray>),
                )
                .with_mapping(Mapping::Numpy),
            ),
            _ => None,
        }
    }
}

/// A PEP 646 unpacked tuple element as the string parser keeps it, `*tuple[T, ...]` or
/// `Unpack[...]`. A plain nested `tuple[T, ...]` element is an ordinary tuple member, and
/// a user type whose name merely ends in `Unpack` is not an unpacking form.
pub(crate) fn is_unpacked_tuple_segment(ty: &Type) -> bool {
    let Type::Other(spelling) = ty else {
        return false;
    };
    let spelling = spelling.trim_start();
    spelling.starts_with('*')
        || ["Unpack[", "typing.Unpack[", "typing_extensions.Unpack["]
            .iter()
            .any(|prefix| spelling.starts_with(prefix))
}

impl TypeDecision {
    /// Emit the final selected decision's parameter preconversion. This deliberately reads only
    /// the final mapping: original erased children must explain dependencies, but must not cause
    /// a conversion for a selected dynamic handle. Ordinary dictionary handles pass through
    /// unchanged, so the callee receives the caller's dictionary; only the synthetic
    /// `**kwargs` parameter (`is_var_keyword`) materializes a fresh dictionary, empty for
    /// `None`.
    pub(crate) fn preprocess_borrowed(
        &self,
        ident: &syn::Ident,
        is_var_keyword: bool,
    ) -> proc_macro2::TokenStream {
        let dictionary_handle = |resolution: &Resolution| {
            matches!(resolution.mapping, Mapping::DictionaryHandle { .. })
        };
        let needs_optional_dict =
            |resolution: &Resolution| resolution.children.first().is_some_and(dictionary_handle);
        match &self.input {
            Type::PyNone if matches!(self.resolution.mapping, Mapping::Direct) => quote! {
                let #ident = py.None();
            },
            Type::Optional(inner)
                if is_var_keyword
                    && matches!(inner.as_ref(), Type::PyDict { .. })
                    && needs_optional_dict(&self.resolution) =>
            {
                quote! {
                    let #ident = if let ::core::option::Option::Some(#ident) = #ident {
                        ::pyo3::types::IntoPyDict::into_py_dict(#ident, py)?
                    } else {
                        ::pyo3::types::PyDict::new(py)
                    };
                }
            }
            _ => proc_macro2::TokenStream::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct OutputType {
    owned: Rc<proc_macro2::TokenStream>,
    borrowed: Rc<proc_macro2::TokenStream>,
    contains_py_any: bool,
    argument_impl_trait: bool,
    resolution: Resolution,
}

impl OutputType {
    fn with_reference(mut self, reference: Option<NamedReference>) -> Self {
        self.resolution.reference = reference.map(Rc::new);
        self
    }

    fn with_mapping(mut self, mapping: Mapping) -> Self {
        self.resolution.mapping = mapping;
        self
    }

    fn with_argument_impl_trait(mut self) -> Self {
        self.argument_impl_trait = true;
        self
    }

    fn with_children(mut self, children: Vec<Resolution>) -> Self {
        self.resolution.children = children;
        self
    }

    fn new(owned: proc_macro2::TokenStream, borrowed: proc_macro2::TokenStream) -> Self {
        Self {
            owned: Rc::new(owned),
            borrowed: Rc::new(borrowed),
            contains_py_any: false,
            argument_impl_trait: false,
            resolution: Resolution::default(),
        }
    }

    fn new_dynamic(owned: proc_macro2::TokenStream, borrowed: proc_macro2::TokenStream) -> Self {
        Self {
            owned: Rc::new(owned),
            borrowed: Rc::new(borrowed),
            contains_py_any: true,
            argument_impl_trait: true,
            resolution: Resolution {
                mapping: Mapping::Dynamic,
                reference: None,
                children: Vec::new(),
            },
        }
    }

    fn new_with_dynamic(
        owned: proc_macro2::TokenStream,
        borrowed: proc_macro2::TokenStream,
        contains_py_any: bool,
    ) -> Self {
        Self {
            owned: Rc::new(owned),
            borrowed: Rc::new(borrowed),
            contains_py_any,
            argument_impl_trait: false,
            resolution: Resolution::default(),
        }
    }

    fn new_identical(output_type: proc_macro2::TokenStream) -> Self {
        let output_type = Rc::new(output_type);
        Self {
            owned: output_type.clone(),
            borrowed: output_type,
            contains_py_any: false,
            argument_impl_trait: false,
            resolution: Resolution::default(),
        }
    }

    fn new_identical_with_dynamic(
        output_type: proc_macro2::TokenStream,
        contains_py_any: bool,
    ) -> Self {
        let output_type = Rc::new(output_type);
        Self {
            owned: output_type.clone(),
            borrowed: output_type,
            contains_py_any,
            argument_impl_trait: false,
            resolution: Resolution::default(),
        }
    }
}

#[cfg(all(test, any(feature = "num-complex", feature = "numpy")))]
mod tests {
    use super::*;

    #[cfg(feature = "num-complex")]
    #[test]
    fn num_complex_feature_maps_python_complex_to_complex64() {
        let output = Type::PyComplex.into_rs(&LocalTypes::default());
        assert!(
            output
                .owned
                .to_string()
                .contains("num_complex :: Complex64"),
            "unexpected owned type: {}",
            output.owned,
        );
        assert_eq!(output.owned.to_string(), output.borrowed.to_string());
    }

    #[cfg(feature = "numpy")]
    #[test]
    fn numpy_feature_maps_ndarray_to_untyped_array() {
        let output = Type::Other("numpy.ndarray".to_owned()).into_rs(&LocalTypes::default());
        assert!(
            output.owned.to_string().contains("numpy :: PyUntypedArray"),
            "unexpected owned type: {}",
            output.owned,
        );
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;
    use crate::planning::{KnownType, KnownTypeAvailability, SelectedTypePolicy};
    use std::collections::BTreeSet;

    fn known(
        definition: &str,
        emitted: Option<&str>,
        is_enum: bool,
        availability: KnownTypeAvailability,
    ) -> (Path, KnownType) {
        let definition = Rc::new(Path::from_py(definition));
        let lookup = definition.as_ref().clone();
        let emitted = emitted.map(|path| {
            crate::planning::LocalType::try_from_path(Path::from_rs(path), is_enum).unwrap()
        });
        (
            lookup,
            KnownType::new(definition, None, is_enum, emitted, availability),
        )
    }

    fn selected_types(
        local: impl IntoIterator<Item = (Path, KnownType)>,
        global: impl IntoIterator<Item = (Path, KnownType)>,
        policy: SelectedTypePolicy,
        retained: impl IntoIterator<Item = Path>,
    ) -> LocalTypes {
        LocalTypes::from_maps(Rc::default(), Rc::default(), None)
            .in_module(Path::from_py("pkg"))
            .with_selection(
                local.into_iter().collect(),
                global.into_iter().collect(),
                policy,
                Rc::new(retained.into_iter().collect::<BTreeSet<_>>()),
            )
    }

    #[test]
    fn opted_in_alias_lookup_supplies_enum_kind_when_selection_has_only_canonical_identity() {
        let canonical = Rc::new(Path::from_py("enum_owner.Mode"));
        let emitted = crate::planning::LocalType::try_from_path(
            Path::from_rs("super::enum_owner::Mode"),
            false,
        )
        .unwrap()
        .with_definition(canonical.clone());
        let selected = KnownType::new(
            canonical.clone(),
            None,
            false,
            Some(emitted),
            KnownTypeAvailability::Enabled,
        );
        let alias = crate::planning::LocalType::try_from_path(
            Path::from_rs("super::enum_owner::Mode"),
            true,
        )
        .unwrap()
        .with_definition(canonical.clone());
        let types = LocalTypes::from_maps(
            Rc::new(std::iter::once((Path::from_py("PublicMode"), alias.clone())).collect()),
            Rc::new(std::iter::once((Path::from_py("consumer.PublicMode"), alias)).collect()),
            None,
        )
        .in_module(Path::from_py("consumer"))
        .scoped_to(Path::from_py("consumer"))
        .with_enum_alias_identity(true)
        .with_selection(
            std::iter::once((Path::from_py("consumer.PublicMode"), selected.clone())).collect(),
            std::iter::once((Path::from_py("consumer.PublicMode"), selected)).collect(),
            SelectedTypePolicy::Include,
            Rc::new(std::iter::once(canonical.as_ref().clone()).collect()),
        );

        let lowered = Type::Other("PublicMode".into()).into_rs_owned_observed(&types);
        assert_eq!(
            lowered.decision.resolution.mapping,
            Mapping::Local { is_enum: true }
        );
        let evidence = lowered
            .decision
            .resolution
            .reference
            .as_ref()
            .unwrap()
            .enum_reference
            .as_ref()
            .unwrap();
        assert_eq!(
            evidence.bound_symbol.as_ref(),
            &Path::from_py("consumer.PublicMode")
        );
        assert_eq!(evidence.symbol, canonical);
        assert!(lowered.tokens.to_string().contains("enum_owner"));
    }

    #[test]
    fn selection_observations_keep_canonical_identity_and_declaring_scope() {
        let definition = Rc::new(Path::from_py("pkg.a.Item"));
        let local =
            crate::planning::LocalType::try_from_path(Path::from_rs("super::a::Item"), false)
                .unwrap()
                .with_definition(definition.clone());
        let other = crate::planning::LocalType::try_from_path(Path::from_rs("self::Item"), false)
            .unwrap()
            .with_definition(Rc::new(Path::from_py("pkg.b.Item")));
        let types = LocalTypes::from_maps(
            Rc::new(std::iter::once((Path::from_py("Item"), other.clone())).collect()),
            Rc::new(
                [
                    (Path::from_py("pkg.a.Item"), local.clone()),
                    (Path::from_py("pkg.alias.PublicItem"), local),
                    (Path::from_py("pkg.b.Item"), other),
                ]
                .into_iter()
                .collect(),
            ),
            None,
        )
        .in_module(Path::from_py("pkg.b"));
        let observed = Type::Other("Item".into())
            .into_rs_owned_observed(&types.scoped_to(Path::from_py("pkg.a")));
        let reference = observed.decision.resolution.reference.unwrap();
        assert_eq!(reference.target, ReferenceTarget::Local(definition.clone()));
        assert_eq!(reference.scope.as_deref(), Some(&Path::from_py("pkg.a")));
        assert_eq!(observed.tokens.to_string(), "super :: a :: Item");
        let own = Type::Other("Item".into()).into_rs_owned_observed(&types);
        assert_eq!(
            own.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(Rc::new(Path::from_py("pkg.b.Item")))
        );
        let alias = Type::Other("pkg.alias.PublicItem".into()).into_rs_owned_observed(&types);
        assert_eq!(
            alias.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(definition)
        );
    }

    #[test]
    fn opted_in_enum_identity_keeps_lookup_alias_and_canonical_owner() {
        let canonical = Rc::new(Path::from_py("enum_owner.Mode"));
        let alias =
            crate::planning::LocalType::try_from_path(Path::from_rs("enum_owner::Mode"), true)
                .unwrap()
                .with_definition(canonical.clone());
        let types = LocalTypes::from_maps(
            Rc::new(std::iter::once((Path::from_py("PublicMode"), alias.clone())).collect()),
            Rc::new(std::iter::once((Path::from_py("consumer.PublicMode"), alias)).collect()),
            None,
        )
        .in_module(Path::from_py("consumer"))
        .scoped_to(Path::from_py("consumer"))
        .with_enum_alias_identity(true);

        let lowered = Type::Other("PublicMode".into()).into_rs_owned_observed(&types);
        let reference = lowered.decision.resolution.reference.unwrap();
        let evidence = reference.enum_reference.as_ref().unwrap();
        assert_eq!(
            evidence.bound_symbol.as_ref(),
            &Path::from_py("consumer.PublicMode")
        );
        assert_eq!(evidence.symbol, canonical);
        assert!(lowered.tokens.to_string().contains("enum_owner"));

        let disabled = types.with_enum_alias_identity(false);
        let lowered = Type::Other("PublicMode".into()).into_rs_owned_observed(&disabled);
        assert!(
            lowered
                .decision
                .resolution
                .reference
                .unwrap()
                .enum_reference
                .is_none()
        );
    }

    #[test]
    fn selection_observations_follow_only_retained_type_children() {
        fn local(name: &str, is_enum: bool) -> (Path, crate::planning::LocalType) {
            (
                Path::from_py(name),
                crate::planning::LocalType::try_from_path(Path::from_rs(name), is_enum)
                    .unwrap()
                    .with_definition(Rc::new(Path::from_py(&format!("pkg.{name}")))),
            )
        }
        fn targets(resolution: &Resolution) -> Vec<String> {
            let mut targets = Vec::new();
            let mut pending = vec![resolution];
            while let Some(resolution) = pending.pop() {
                if let Some(NamedReference {
                    target: ReferenceTarget::Local(path),
                    ..
                }) = resolution.reference.as_deref()
                {
                    targets.push(path.to_py());
                }
                pending.extend(&resolution.children);
            }
            targets.sort();
            targets
        }
        let map = Rc::new(
            [local("Item", false), local("Key", true)]
                .into_iter()
                .collect(),
        );
        let types = LocalTypes::from_maps(map, Rc::default(), None).in_module(Path::from_py("pkg"));
        let item = || Type::Other("Item".into());
        let key = || Type::Other("Key".into());
        for (input, expected) in [
            (
                Type::Optional(Box::new(Type::PyList(Box::new(item())))),
                vec!["pkg.Item"],
            ),
            (
                Type::FixedArray(Box::new(item()), vec![2, 3]),
                vec!["pkg.Item"],
            ),
            (
                Type::PyTuple(vec![item(), key()]),
                vec!["pkg.Item", "pkg.Key"],
            ),
            (
                Type::PyDict {
                    key_type: Box::new(key()),
                    value_type: Box::new(item()),
                },
                vec!["pkg.Item", "pkg.Key"],
            ),
            (Type::PySet(Box::new(key())), vec!["pkg.Key"]),
            (
                Type::PyDict {
                    key_type: Box::new(item()),
                    value_type: Box::new(key()),
                },
                vec![],
            ),
            (
                Type::PyDict {
                    key_type: Box::new(key()),
                    value_type: Box::new(Type::Unknown),
                },
                vec![],
            ),
            (Type::PySet(Box::new(item())), vec![]),
            (Type::Union(vec![item(), key()]), vec![]),
            (Type::PyFrozenSet(Box::new(item())), vec![]),
            (Type::PyTuple(vec![item()]), vec![]),
            (Type::PyTuple(vec![item(), Type::PyEllipsis]), vec![]),
            (Type::Collection(Box::new(item())), vec![]),
            (
                Type::PyFunction {
                    param_types: vec![item()],
                    return_annotation: Box::new(key()),
                },
                vec![],
            ),
        ] {
            let output = input.clone().into_rs_owned_observed(&types);
            assert_eq!(targets(&output.decision.resolution), expected, "{input:?}");
        }
        let support =
            crate::planning::LocalType::try_from_path(Path::from_rs("PyCollection"), false)
                .unwrap();
        assert!(support.definition.is_none());
        let types = LocalTypes::from_maps(
            Rc::new(std::iter::once(local("Item", false)).collect()),
            Rc::default(),
            Some(Rc::new(support)),
        );
        let output = Type::Collection(Box::new(item())).into_rs_owned_observed(&types);
        assert_eq!(targets(&output.decision.resolution), vec!["pkg.Item"]);
    }

    #[test]
    fn selection_observations_distinguish_external_and_unresolved_names() {
        let types = LocalTypes::default().in_module(Path::from_py("pkg"));
        let unknown = Type::Other("missing.Type".into()).into_rs_owned_observed(&types);
        assert_eq!(
            unknown.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Unresolved
        );
        let external = Type::Other("numpy.ndarray".into()).into_rs_owned_observed(&types);
        assert_eq!(
            external.decision.resolution.reference.unwrap().target,
            if cfg!(feature = "numpy") {
                ReferenceTarget::External
            } else {
                ReferenceTarget::Unresolved
            }
        );
        let local = crate::planning::LocalType::try_from_path(Path::from_rs("LocalArray"), false)
            .unwrap()
            .with_definition(Rc::new(Path::from_py("numpy.ndarray")));
        let types = LocalTypes::from_maps(
            Rc::new(std::iter::once((Path::from_py("numpy.ndarray"), local)).collect()),
            Rc::default(),
            None,
        );
        let shadow = Type::Other("numpy.ndarray[int]".into()).into_rs_owned_observed(&types);
        assert_eq!(
            shadow.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(Rc::new(Path::from_py("numpy.ndarray")))
        );
        assert_eq!(shadow.tokens.to_string(), "LocalArray");
    }

    #[test]
    fn lowering_decisions_retain_input_and_both_directional_tokens() {
        let types = LocalTypes::default();
        for input in [Type::PyAny, Type::Unknown, Type::PyNone, Type::IpV4Addr] {
            let owned = input.clone().into_rs_owned_observed(&types);
            let borrowed = input.clone().into_rs_borrowed_observed(&types);
            assert_eq!(owned.decision.input, input);
            assert_eq!(borrowed.decision.input, input);
            assert_eq!(owned.tokens.to_string(), owned.decision.owned.to_string());
            assert_eq!(
                borrowed.tokens.to_string(),
                borrowed.decision.borrowed.to_string()
            );
            assert_eq!(
                owned.decision.owned.to_string(),
                borrowed.decision.owned.to_string()
            );
            assert_eq!(
                owned.decision.borrowed.to_string(),
                borrowed.decision.borrowed.to_string()
            );
        }
        let ip = Type::IpV4Addr.into_rs_owned_observed(&types);
        assert_eq!(
            ip.decision.owned.to_string(),
            quote!(::std::net::IpAddr).to_string()
        );
        assert_eq!(
            ip.decision.borrowed.to_string(),
            quote!(::std::net::Ipv4Addr).to_string()
        );
    }

    #[test]
    fn lowering_decisions_distinguish_nested_dynamic_types_from_container_handles() {
        let types = LocalTypes::default();
        let optional = Type::Optional(Box::new(Type::PyList(Box::new(Type::Unknown))))
            .into_rs_owned_observed(&types);
        assert!(optional.decision.contains_py_any);
        assert_eq!(
            optional.decision.resolution.children[0].children[0].mapping,
            Mapping::Dynamic
        );
        let dict = Type::PyDict {
            key_type: Box::new(Type::PyString),
            value_type: Box::new(Type::Unknown),
        }
        .into_rs_owned_observed(&types);
        assert_eq!(
            dict.tokens.to_string(),
            quote!(::pyo3::Bound<'py, ::pyo3::types::PyDict>).to_string()
        );
        assert!(
            !dict.decision.contains_py_any,
            "preserve the legacy dynamic propagation flag"
        );
        assert_eq!(
            dict.decision.resolution.mapping,
            Mapping::DictionaryHandle {
                hashable_key: true,
                dynamic_value: true
            }
        );
        assert!(
            dict.decision.resolution.children.is_empty(),
            "discarded candidate element types are not emitted nested positions"
        );
        let missing_collection =
            Type::Collection(Box::new(Type::PyInt)).into_rs_owned_observed(&types);
        assert_eq!(
            missing_collection.decision.resolution.mapping,
            Mapping::MissingCollectionWrapper
        );
        assert_eq!((missing_collection.decision.resolution.children).len(), 0);
    }

    #[test]
    fn lowering_decisions_preserve_local_type_precedence_and_collection_children() {
        let path = Path::from_py("numpy.ndarray");
        let local =
            crate::planning::LocalType::try_from_path(Path::from_rs("LocalArray"), false).unwrap();
        let map = Rc::new(std::iter::once((path, local)).collect::<rustc_hash::FxHashMap<_, _>>());
        let types = LocalTypes::from_maps(map.clone(), map.clone(), None);
        let named = Type::Other("numpy.ndarray[int]".into()).into_rs_owned_observed(&types);
        assert_eq!(
            named.decision.resolution.mapping,
            Mapping::Local { is_enum: false }
        );
        assert_eq!(named.tokens.to_string(), "LocalArray");
        let typed_types = LocalTypes::from_maps(map.clone(), map, None).with_typed_numpy(true);
        let typed_shadow =
            Type::Other("numpy.ndarray[tuple[int], numpy.dtype[numpy.float32]]".into())
                .into_rs_owned_observed(&typed_types);
        assert_eq!(
            typed_shadow.decision.resolution.mapping,
            Mapping::Local { is_enum: false }
        );
        assert_eq!(typed_shadow.tokens.to_string(), "LocalArray");
        let tuple = Type::PyTuple(vec![Type::PyInt, Type::PyString]).into_rs_owned_observed(&types);
        assert_eq!(tuple.decision.resolution.children.len(), 2);
        assert_eq!(
            tuple.tokens.to_string(),
            quote!((::core::primitive::i64, ::std::string::String)).to_string()
        );
        let short = Type::PyTuple(vec![Type::PyInt]).into_rs_owned_observed(&types);
        assert_eq!(short.decision.resolution.mapping, Mapping::TupleHandle);
        assert_eq!((short.decision.resolution.children).len(), 0);
        let native_twelve = Type::PyTuple(vec![Type::PyInt; 12]).into_rs_owned_observed(&types);
        assert_eq!(native_twelve.decision.resolution.mapping, Mapping::Direct);
        assert_eq!(native_twelve.decision.resolution.children.len(), 12);
        let opaque_thirteen = Type::PyTuple(vec![Type::PyInt; 13]).into_rs_owned_observed(&types);
        assert_eq!(
            opaque_thirteen.decision.resolution.mapping,
            Mapping::TupleHandle
        );
        assert_eq!(opaque_thirteen.decision.resolution.children.len(), 0);
        let variadic =
            Type::PyTuple(vec![Type::PyInt, Type::PyEllipsis]).into_rs_owned_observed(&types);
        assert_eq!(variadic.decision.resolution.mapping, Mapping::TupleHandle);
        let nested_variadic = Type::PyTuple(vec![
            Type::PyInt,
            Type::PyTuple(vec![Type::PyString, Type::PyEllipsis]),
        ])
        .into_rs_owned_observed(&types);
        assert_ne!(
            nested_variadic.decision.resolution.mapping,
            Mapping::TupleHandle,
            "a nested variadic tuple member is not an unpacked segment"
        );
        let spelled_unpacked = Type::PyTuple(vec![
            Type::PyInt,
            Type::Other("*tuple[str, ...]".to_owned()),
        ])
        .into_rs_owned_observed(&types);
        assert_eq!(
            spelled_unpacked.decision.resolution.mapping,
            Mapping::TupleHandle
        );
        for spelling in [
            "Unpack[tuple[str, ...]]",
            "typing_extensions.Unpack[tuple[str, ...]]",
        ] {
            let unpacked = Type::PyTuple(vec![Type::PyInt, Type::Other(spelling.to_owned())])
                .into_rs_owned_observed(&types);
            assert_eq!(
                unpacked.decision.resolution.mapping,
                Mapping::TupleHandle,
                "{spelling}"
            );
        }
        let user_named = Type::PyTuple(vec![
            Type::PyInt,
            Type::Other("pkg.NotUnpack[str]".to_owned()),
        ])
        .into_rs_owned_observed(&types);
        assert_ne!(
            user_named.decision.resolution.mapping,
            Mapping::TupleHandle,
            "a user type whose name ends in Unpack is an ordinary tuple member"
        );
        let empty = Type::PyTuple(vec![]).into_rs_owned_observed(&types);
        assert_eq!(empty.decision.resolution.mapping, Mapping::TupleHandle);
        let set = Type::PySet(Box::new(Type::Other("numpy.ndarray".into())))
            .into_rs_owned_observed(&types);
        assert_eq!(set.decision.resolution.mapping, Mapping::SetHandle);
        let frozen = Type::PyFrozenSet(Box::new(Type::PyInt)).into_rs_owned_observed(&types);
        assert_eq!(frozen.decision.resolution.mapping, Mapping::FrozenSetHandle);
    }

    #[test]
    fn selection_omitted_authored_numpy_shadows_external_adapter() {
        let (definition, item) = known(
            "pkg.numpy.ndarray",
            Some("ShadowedArray"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let types = selected_types(
            [(Path::from_py("numpy.ndarray"), item)],
            [],
            SelectedTypePolicy::Dynamic,
            [],
        );
        let output = Type::Other("numpy.ndarray[int]".into()).into_rs_owned_observed(&types);
        assert_eq!(output.decision.resolution.mapping, Mapping::Dynamic);
        assert_eq!(
            output.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(Rc::new(definition))
        );
        assert_eq!(
            output.decision.original_resolution.unwrap().mapping,
            Mapping::Local { is_enum: false }
        );
    }

    #[cfg(feature = "numpy")]
    #[test]
    fn typed_numpy_lowers_known_rank_and_preserves_untyped_fallback() {
        let types = LocalTypes::default().with_typed_numpy(true);
        let known =
            Type::Other("numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]".into())
                .into_rs_owned_observed(&types);
        assert_eq!(known.decision.resolution.mapping, Mapping::TypedNumpy);
        assert_eq!(
            known.tokens.to_string(),
            quote!(::pyo3::Bound<'py, ::numpy::PyArray2<::core::primitive::f32>>).to_string()
        );

        let unknown =
            Type::Other("numpy.ndarray[tuple[int, ...], numpy.dtype[numpy.complex64]]".into())
                .into_rs_owned_observed(&types);
        assert_eq!(unknown.decision.resolution.mapping, Mapping::Numpy);
        assert!(unknown.tokens.to_string().contains("PyUntypedArray"));
    }

    #[test]
    fn selection_scope_prefers_exact_owner_and_cannot_rebind_to_lower_scope() {
        let (a_definition, a_item) = known(
            "pkg.a.Item",
            Some("AItem"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let (_b_definition, b_item) = known(
            "pkg.b.Item",
            Some("BItem"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let types = selected_types(
            [],
            [
                (Path::from_py("pkg.a.Item"), a_item),
                (Path::from_py("pkg.b.Item"), b_item),
            ],
            SelectedTypePolicy::Include,
            [],
        );
        let output = Type::Other("Item".into())
            .into_rs_owned_observed(&types.scoped_to(Path::from_py("pkg.a")));
        assert_eq!(output.tokens.to_string(), "AItem");
        assert_eq!(
            output.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(Rc::new(a_definition))
        );
    }

    #[test]
    fn selection_disabled_header_stays_local_dynamic_and_never_external() {
        let (definition, item) = known(
            "pkg.numpy.ndarray",
            Some("DisabledArray"),
            false,
            KnownTypeAvailability::Disabled,
        );
        let types = selected_types(
            [(Path::from_py("numpy.ndarray"), item)],
            [],
            SelectedTypePolicy::Include,
            [],
        );
        let output = Type::Other("numpy.ndarray".into()).into_rs_owned_observed(&types);
        assert_eq!(output.decision.resolution.mapping, Mapping::Dynamic);
        assert_eq!(
            output.decision.resolution.reference.unwrap().target,
            ReferenceTarget::Local(Rc::new(definition))
        );
    }

    #[test]
    fn selection_dynamic_keeps_a_canonical_type_retained_by_another_root() {
        let (definition, item) = known(
            "pkg.Item",
            Some("Item"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let types = selected_types(
            [(Path::from_py("Item"), item)],
            [],
            SelectedTypePolicy::Dynamic,
            [definition],
        );
        let output = Type::Other("Item".into()).into_rs_owned_observed(&types);
        assert_eq!(output.tokens.to_string(), "Item");
        assert!(matches!(
            output.decision.resolution.mapping,
            Mapping::Local { .. }
        ));
    }

    #[test]
    fn selection_nested_containers_follow_retained_local_children() {
        let (definition, item) = known(
            "pkg.Item",
            Some("Item"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let types = selected_types(
            [(Path::from_py("Item"), item)],
            [],
            SelectedTypePolicy::Dynamic,
            [definition],
        );
        for input in [
            Type::Optional(Box::new(Type::PyList(Box::new(Type::Other("Item".into()))))),
            Type::FixedArray(Box::new(Type::Other("Item".into())), vec![2, 3]),
            Type::Collection(Box::new(Type::Other("Item".into()))),
        ] {
            let output = input.into_rs_owned_observed(&types);
            assert!(output.decision.original_resolution.is_some());
            assert!(output.decision.resolution.children.len() <= 1);
        }
    }

    #[test]
    fn selection_omitted_enum_erases_dict_and_set_children_but_retains_original_causes() {
        let (definition, key) = known("pkg.Key", Some("Key"), true, KnownTypeAvailability::Enabled);
        let types = selected_types(
            [(Path::from_py("Key"), key)],
            [],
            SelectedTypePolicy::Dynamic,
            [],
        );
        let dict = Type::PyDict {
            key_type: Box::new(Type::Other("Key".into())),
            value_type: Box::new(Type::PyString),
        }
        .into_rs_owned_observed(&types);
        assert!(matches!(
            dict.decision.resolution.mapping,
            Mapping::DictionaryHandle { .. }
        ));
        assert_eq!((dict.decision.resolution.children).len(), 0);
        assert_eq!(
            dict.decision
                .original_resolution
                .as_ref()
                .unwrap()
                .children
                .len(),
            2
        );
        let set = Type::PySet(Box::new(Type::Other("Key".into()))).into_rs_owned_observed(&types);
        assert_eq!(set.decision.resolution.mapping, Mapping::SetHandle);
        assert_eq!((set.decision.resolution.children).len(), 0);
        assert_eq!(
            set.decision
                .original_resolution
                .as_ref()
                .unwrap()
                .children
                .len(),
            1
        );
        assert_eq!(definition.to_py(), "pkg.Key");
    }

    #[test]
    fn selection_unavailable_local_preserves_original_dict_value_identity() {
        let (definition, item) = known("pkg.Item", None, false, KnownTypeAvailability::Disabled);
        let types = selected_types(
            [(Path::from_py("Item"), item)],
            [],
            SelectedTypePolicy::Include,
            [],
        );
        let output = Type::PyDict {
            key_type: Box::new(Type::PyString),
            value_type: Box::new(Type::Other("Item".into())),
        }
        .into_rs_owned_observed(&types);
        assert!(matches!(
            output.decision.resolution.mapping,
            Mapping::DictionaryHandle {
                hashable_key: true,
                dynamic_value: true,
            }
        ));
        assert_eq!((output.decision.resolution.children).len(), 0);
        let original = output.decision.original_resolution.unwrap();
        assert_eq!(original.mapping, Mapping::Direct);
        assert_eq!(original.children.len(), 2);
        assert_eq!(
            original.children[1].mapping,
            Mapping::Local { is_enum: false }
        );
        assert_eq!(
            original.children[1].reference.as_ref().unwrap().target,
            ReferenceTarget::Local(Rc::new(definition))
        );
    }

    #[test]
    fn selection_unavailable_enum_preserves_original_hashability_and_identity() {
        let (definition, key) = known("pkg.Key", None, true, KnownTypeAvailability::Disabled);
        let types = selected_types(
            [(Path::from_py("Key"), key)],
            [],
            SelectedTypePolicy::Dynamic,
            [],
        );
        let set = Type::PySet(Box::new(Type::Other("Key".into()))).into_rs_owned_observed(&types);
        assert_eq!(set.decision.resolution.mapping, Mapping::SetHandle);
        assert_eq!((set.decision.resolution.children).len(), 0);
        let original_set = set.decision.original_resolution.unwrap();
        assert_eq!(original_set.mapping, Mapping::Direct);
        assert_eq!(original_set.children.len(), 1);
        assert_eq!(
            original_set.children[0].mapping,
            Mapping::Local { is_enum: true }
        );
        assert_eq!(
            original_set.children[0].reference.as_ref().unwrap().target,
            ReferenceTarget::Local(Rc::new(definition.clone()))
        );

        let dict = Type::PyDict {
            key_type: Box::new(Type::Other("Key".into())),
            value_type: Box::new(Type::PyString),
        }
        .into_rs_owned_observed(&types);
        assert!(matches!(
            dict.decision.resolution.mapping,
            Mapping::DictionaryHandle {
                hashable_key: false,
                dynamic_value: false,
            }
        ));
        assert_eq!((dict.decision.resolution.children).len(), 0);
        let original_dict = dict.decision.original_resolution.unwrap();
        assert_eq!(original_dict.mapping, Mapping::Direct);
        assert_eq!(original_dict.children.len(), 2);
        assert_eq!(
            original_dict.children[0].mapping,
            Mapping::Local { is_enum: true }
        );
        assert_eq!(
            original_dict.children[0].reference.as_ref().unwrap().target,
            ReferenceTarget::Local(Rc::new(definition))
        );
    }

    #[test]
    fn selection_enabled_enum_keeps_original_typed_container_control() {
        let (_definition, key) =
            known("pkg.Key", Some("Key"), true, KnownTypeAvailability::Enabled);
        let types = selected_types(
            [(Path::from_py("Key"), key)],
            [],
            SelectedTypePolicy::Include,
            [],
        );
        let output =
            Type::PySet(Box::new(Type::Other("Key".into()))).into_rs_owned_observed(&types);
        assert_eq!(output.decision.resolution.mapping, Mapping::Direct);
        assert!(output.tokens.to_string().contains("HashSet"));
        assert_eq!(
            output.decision.original_resolution.unwrap().children[0].mapping,
            Mapping::Local { is_enum: true }
        );
    }

    #[test]
    fn selection_erased_union_and_unknown_container_have_no_original_children() {
        let types = selected_types([], [], SelectedTypePolicy::Dynamic, []);
        let union = Type::Union(vec![Type::Other("missing.Type".into()), Type::PyInt])
            .into_rs_owned_observed(&types);
        assert_eq!(union.decision.resolution.mapping, Mapping::Dynamic);
        assert_eq!(
            (union.decision.original_resolution.unwrap().children).len(),
            0
        );

        let dict = Type::PyDict {
            key_type: Box::new(Type::PyString),
            value_type: Box::new(Type::Unknown),
        }
        .into_rs_owned_observed(&types);
        assert!(matches!(
            dict.decision.resolution.mapping,
            Mapping::DictionaryHandle {
                hashable_key: true,
                dynamic_value: true,
            }
        ));
        assert_eq!(
            (dict.decision.original_resolution.unwrap().children).len(),
            0
        );
    }

    #[test]
    fn selection_memo_reuses_original_identity_across_passes() {
        let (definition, item) = known(
            "pkg.Item",
            Some("Item"),
            false,
            KnownTypeAvailability::Enabled,
        );
        let types = selected_types(
            [(Path::from_py("Item"), item)],
            [],
            SelectedTypePolicy::Include,
            [],
        );
        let first = Type::Other("Item".into()).into_rs_owned_observed(&types);
        let second = Type::Other("Item".into()).into_rs_owned_observed(&types);
        let ReferenceTarget::Local(first_target) =
            &first.decision.resolution.reference.as_ref().unwrap().target
        else {
            panic!("the first lookup resolves to a local type");
        };
        let ReferenceTarget::Local(second_target) = &second
            .decision
            .resolution
            .reference
            .as_ref()
            .unwrap()
            .target
        else {
            panic!("the second lookup resolves to a local type");
        };
        assert!(Rc::ptr_eq(first_target, second_target));
        assert_eq!(first_target.as_ref(), &definition);
    }

    #[test]
    fn final_decision_preprocessing_uses_selected_dictionary_mapping() {
        let (_definition, key) =
            known("pkg.Key", Some("Key"), true, KnownTypeAvailability::Enabled);
        let types = selected_types(
            [(Path::from_py("Key"), key)],
            [],
            SelectedTypePolicy::Dynamic,
            [],
        );
        let ident = quote::format_ident!("value");
        let dictionary = Type::PyDict {
            key_type: Box::new(Type::Other("Key".into())),
            value_type: Box::new(Type::PyString),
        }
        .into_rs_borrowed_observed(&types);
        assert!(
            dictionary
                .decision
                .preprocess_borrowed(&ident, false)
                .is_empty(),
            "ordinary dict arguments must pass through without copying"
        );
        let optional = Type::Optional(Box::new(Type::PyDict {
            key_type: Box::new(Type::Other("Key".into())),
            value_type: Box::new(Type::PyString),
        }))
        .into_rs_borrowed_observed(&types);
        assert!(
            optional
                .decision
                .preprocess_borrowed(&ident, false)
                .is_empty(),
            "ordinary optional dict arguments must pass through without copying"
        );
        let keywords = optional
            .decision
            .preprocess_borrowed(&ident, true)
            .to_string();
        assert!(
            keywords.contains("IntoPyDict :: into_py_dict") && keywords.contains("PyDict :: new"),
            "**kwargs must materialize a fresh dictionary, empty for None: {keywords}"
        );
    }
}

#[cfg(test)]
mod colon_bearing_annotation_tests {
    use super::*;

    /// A live-path string annotation is captured verbatim and never validated as an
    /// expression, so a member such as `x: "Foo::Bar"` reaches type lowering
    /// unchanged. It must degrade to a dynamic `PyAny` rather than abort the
    /// (debug-profile) build through `Path::from_py`'s `::` assertion.
    #[test]
    fn colon_bearing_type_name_falls_back_to_pyany() {
        let output = Type::Other("Foo::Bar".to_owned()).into_rs(&LocalTypes::default());
        assert!(
            output.owned.to_string().contains("PyAny"),
            "a non-Python type name must degrade to PyAny: {}",
            output.owned,
        );
    }

    /// The same name flowing through the preconversion path must not panic either. An
    /// unmapped `Other` type is a pass-through, so its single `IntoPyObject` conversion now
    /// happens at the call sink and `preprocess_borrowed` emits nothing (rather than a
    /// redundant `into_bound_py_any` binding); the property under test is that a
    /// colon-bearing name is handled without panicking.
    #[test]
    fn colon_bearing_type_name_preprocess_does_not_panic() {
        let ident = quote::format_ident!("value");
        let tokens = Type::Other("Foo::Bar".to_owned())
            .into_rs_borrowed_observed(&LocalTypes::default())
            .decision
            .preprocess_borrowed(&ident, false);
        assert!(
            tokens.is_empty(),
            "an unmapped Other type is a pass-through with no preprocessing: {tokens}",
        );
    }
}
