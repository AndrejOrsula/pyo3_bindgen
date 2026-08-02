pub(crate) mod from_py;
pub(crate) mod into_rs;

/// Enum that maps Python types to Rust types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub enum Type {
    PyAny,
    Other(String),
    Unknown,

    // Primitives
    PyBool,
    PyByteArray,
    PyBytes,
    PyFloat,
    PyInt,
    PyString,

    // Enums
    Optional(Box<Type>),
    Union(Vec<Type>),
    PyNone,

    // Collections
    /// Lazy opaque typed view over a Python object, with element type `T`.
    /// `FromPyObject` retains only the object handle and performs no protocol or
    /// element validation; `len`, `get`, `get_by_key`, and `iter` invoke their
    /// corresponding Python operations when called. `get` suppresses only
    /// `PyIndexError`, while `get_by_key` suppresses only `PyKeyError`; all other
    /// Python errors propagate. Lowers to the generic `PyCollection<T>` wrapper
    /// emitted once on the external-IR path. **Never produced by the live
    /// introspection path** (which keeps emitting `PyList`/`Vec` for sequences),
    /// so the live output stays byte-identical — only an IR provider that emits
    /// the `Collection[...]` annotation reaches this variant.
    Collection(Box<Type>),
    /// Fixed-shape homogeneous numeric array: lowers to a Rust fixed-size
    /// array `[T; N]` for `dims == [N]`, or a nested `[[T; N]; M]` for
    /// `dims == [M, N]` (**row-major**: the first dimension is the outermost),
    /// with deeper dimensions nesting analogously. The element type `T` resolves
    /// through the SAME mapping as scalars (e.g. Python `float` → `f64`). Parsed
    /// **only** from the `Array[<elem>; d1, d2, ...]` annotation, which the live
    /// introspection path never emits (it keeps emitting `list[...]` for
    /// sequences), so the live output stays byte-identical — only an external IR
    /// provider that emits the `Array[...]` annotation reaches this variant.
    FixedArray(Box<Type>, Vec<usize>),
    PyDict {
        key_type: Box<Type>,
        value_type: Box<Type>,
    },
    PyFrozenSet(Box<Type>),
    PyList(Box<Type>),
    PySet(Box<Type>),
    PyTuple(Vec<Type>),

    // Additional types - std
    IpV4Addr,
    IpV6Addr,
    Path,
    PySlice,

    // Additional types - num-complex
    PyComplex,

    // Additional types - datetime
    #[cfg(not(Py_LIMITED_API))]
    PyDate,
    #[cfg(not(Py_LIMITED_API))]
    PyDateTime,
    PyDelta,
    #[cfg(not(Py_LIMITED_API))]
    PyTime,
    #[cfg(not(Py_LIMITED_API))]
    PyTzInfo,

    // Python-specific types
    PyCapsule,
    PyCFunction,
    #[cfg(not(Py_LIMITED_API))]
    PyCode,
    PyEllipsis,
    #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
    PyFrame,
    PyFunction {
        param_types: Vec<Type>,
        return_annotation: Box<Type>,
    },
    PyModule,
    #[cfg(not(PyPy))]
    PySuper,
    PyTraceback,
    #[allow(clippy::enum_variant_names)]
    PyType,
}

impl Type {
    /// Whether this type (recursively) references a [`Self::Collection`], i.e. lowers
    /// to the generic `PyCollection<T>` wrapper. Used to decide whether the external-IR
    /// path must emit that wrapper even when no class exists.
    pub(crate) fn mentions_collection(&self) -> bool {
        match self {
            Self::Collection(..) => true,
            Self::Optional(inner)
            | Self::PyList(inner)
            | Self::PySet(inner)
            | Self::PyFrozenSet(inner)
            | Self::FixedArray(inner, _) => inner.mentions_collection(),
            Self::Union(types) | Self::PyTuple(types) => {
                types.iter().any(Self::mentions_collection)
            }
            Self::PyDict {
                key_type,
                value_type,
            } => key_type.mentions_collection() || value_type.mentions_collection(),
            Self::PyFunction {
                param_types,
                return_annotation,
            } => {
                return_annotation.mentions_collection()
                    || param_types.iter().any(Self::mentions_collection)
            }
            _ => false,
        }
    }

    fn is_hashable(&self) -> bool {
        matches!(
            self,
            Self::PyBool
                | Self::IpV4Addr
                | Self::IpV6Addr
                | Self::Path
                | Self::PyInt
                | Self::PyString
        )
    }
}
