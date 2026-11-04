pub(crate) mod async_task;
pub(crate) mod enum_value;
pub(crate) mod from_py;
pub(crate) mod into_rs;
pub(crate) mod literal_union;
#[cfg(feature = "numpy")]
pub(crate) mod numpy_array;
mod parse;

/// Enum that maps Python types to Rust types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum Type {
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
    Optional(Box<Self>),
    Union(Vec<Self>),
    PyNone,

    // Collections
    Collection(Box<Self>),
    FixedArray(Box<Self>, Vec<usize>),
    PyDict {
        key_type: Box<Self>,
        value_type: Box<Self>,
    },
    PyFrozenSet(Box<Self>),
    PyList(Box<Self>),
    PySet(Box<Self>),
    PyTuple(Vec<Self>),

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
        param_types: Vec<Self>,
        return_annotation: Box<Self>,
    },
    PyModule,
    #[cfg(not(PyPy))]
    PySuper,
    PyTraceback,
    #[expect(clippy::enum_variant_names)]
    PyType,
}

impl Type {
    /// Iteratively count type nodes and maximum annotation depth.
    pub(crate) fn resource_shape(&self) -> (usize, usize) {
        let mut nodes = 0;
        let mut max_depth = 0;
        let mut pending = vec![(self, 1usize)];
        while let Some((current, depth)) = pending.pop() {
            nodes += 1;
            max_depth = max_depth.max(depth);
            match current {
                Self::Optional(inner)
                | Self::Collection(inner)
                | Self::PyFrozenSet(inner)
                | Self::PyList(inner)
                | Self::PySet(inner) => pending.push((inner, depth + 1)),
                Self::FixedArray(inner, dimensions) => {
                    nodes += dimensions.len();
                    pending.push((inner, depth + 1));
                }
                Self::Union(types) | Self::PyTuple(types) => {
                    pending.extend(types.iter().map(|item| (item, depth + 1)));
                }
                Self::PyDict {
                    key_type,
                    value_type,
                } => {
                    pending.push((key_type, depth + 1));
                    pending.push((value_type, depth + 1));
                }
                Self::PyFunction {
                    param_types,
                    return_annotation,
                } => {
                    pending.extend(param_types.iter().map(|item| (item, depth + 1)));
                    pending.push((return_annotation, depth + 1));
                }
                _ => {}
            }
        }
        (nodes, max_depth)
    }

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

    pub(crate) fn is_hashable(&self) -> bool {
        matches!(
            self,
            Self::PyBool
                | Self::PyBytes
                | Self::IpV4Addr
                | Self::IpV6Addr
                | Self::Path
                | Self::PyInt
                | Self::PyString
        )
    }
}

#[cfg(test)]
mod resource_shape_tests {
    use super::Type;

    fn boxed(ty: Type) -> Box<Type> {
        Box::new(ty)
    }

    #[test]
    fn resource_shape_counts_every_node_and_the_deepest_level() {
        // A leaf is one node at depth one.
        assert_eq!(Type::PyInt.resource_shape(), (1, 1));
        // Each single-child wrapper adds a node and a level.
        for wrapper in [
            Type::Optional(boxed(Type::PyInt)),
            Type::Collection(boxed(Type::PyInt)),
            Type::PyFrozenSet(boxed(Type::PyInt)),
            Type::PyList(boxed(Type::PyInt)),
            Type::PySet(boxed(Type::PyInt)),
        ] {
            assert_eq!(wrapper.resource_shape(), (2, 2), "{wrapper:?}");
        }
        // Fixed-array dimensions count as nodes but not as levels.
        assert_eq!(
            Type::FixedArray(boxed(Type::PyFloat), vec![2, 3, 4]).resource_shape(),
            (5, 2)
        );
        // Union and tuple members sit one level below; the deepest member decides depth.
        for members in [Type::Union, Type::PyTuple] {
            let ty = members(vec![
                Type::PyInt,
                Type::PyString,
                Type::Optional(boxed(Type::PyBytes)),
            ]);
            assert_eq!(ty.resource_shape(), (5, 3), "{ty:?}");
        }
        // Dictionaries count both key and value subtrees.
        assert_eq!(
            Type::PyDict {
                key_type: boxed(Type::PyString),
                value_type: boxed(Type::PyList(boxed(Type::PyInt))),
            }
            .resource_shape(),
            (4, 3)
        );
        assert_eq!(
            Type::PyDict {
                key_type: boxed(Type::Optional(boxed(Type::PyString))),
                value_type: boxed(Type::PyInt),
            }
            .resource_shape(),
            (4, 3)
        );
        // Callables count every parameter and the return annotation.
        assert_eq!(
            Type::PyFunction {
                param_types: vec![Type::PyInt, Type::PyBool],
                return_annotation: boxed(Type::Optional(boxed(Type::PyString))),
            }
            .resource_shape(),
            (5, 3)
        );
        assert_eq!(
            Type::PyFunction {
                param_types: vec![Type::PyInt, Type::PyList(boxed(Type::PyBool))],
                return_annotation: boxed(Type::PyString),
            }
            .resource_shape(),
            (5, 3)
        );
    }
}
