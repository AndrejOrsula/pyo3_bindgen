use super::Type;
use crate::{PyBindgenError, Result};
use itertools::Itertools;
use pyo3::prelude::*;
use std::str::FromStr;

impl TryFrom<pyo3::Bound<'_, pyo3::types::PyAny>> for Type {
    type Error = PyBindgenError;
    fn try_from(value: pyo3::Bound<pyo3::types::PyAny>) -> Result<Self> {
        match value {
            // None -> Unknown type
            none if none.is_none() => Ok(Self::Unknown),
            // Handle PyType
            t if t.is_instance_of::<pyo3::types::PyType>() => {
                let x = t.cast_into::<pyo3::types::PyType>().unwrap();
                Self::try_from(x)
            }
            // Handle typing
            typing
                if typing
                    .get_type()
                    .getattr(pyo3::intern!(value.py(), "__module__"))?
                    .to_string()
                    == "typing" =>
            {
                Self::from_typing(typing)
            }
            // Handle everything else as string
            _ => {
                if value.is_instance_of::<pyo3::types::PyString>() {
                    Self::from_str(value.cast::<pyo3::types::PyString>().unwrap().to_str()?)
                } else {
                    Self::from_str(&value.to_string())
                }
            }
        }
    }
}

impl TryFrom<pyo3::Bound<'_, pyo3::types::PyType>> for Type {
    type Error = PyBindgenError;
    fn try_from(value: pyo3::Bound<pyo3::types::PyType>) -> Result<Self> {
        Ok(match value {
            t if is_python_enum_type(&t)? => Self::Other(format!(
                "{}.{}",
                t.getattr(pyo3::intern!(t.py(), "__module__"))?,
                t.getattr(pyo3::intern!(t.py(), "__qualname__"))?
            )),

            // Primitives
            t if t.is_subclass_of::<pyo3::types::PyBool>()? => Self::PyBool,
            t if t.is_subclass_of::<pyo3::types::PyByteArray>()? => Self::PyByteArray,
            t if t.is_subclass_of::<pyo3::types::PyBytes>()? => Self::PyBytes,
            t if t.is_subclass_of::<pyo3::types::PyFloat>()? => Self::PyFloat,
            t if t.is_subclass_of::<pyo3::types::PyInt>()? => Self::PyInt,
            t if t.is_subclass_of::<pyo3::types::PyString>()? => Self::PyString,

            // Collections
            t if t.is_subclass_of::<pyo3::types::PyDict>()? => Self::PyDict {
                key_type: Box::new(Self::Unknown),
                value_type: Box::new(Self::Unknown),
            },
            t if t.is_subclass_of::<pyo3::types::PyFrozenSet>()? => {
                Self::PyFrozenSet(Box::new(Self::Unknown))
            }
            t if t.is_subclass_of::<pyo3::types::PyList>()? => {
                Self::PyList(Box::new(Self::Unknown))
            }
            t if t.is_subclass_of::<pyo3::types::PySet>()? => Self::PySet(Box::new(Self::Unknown)),
            t if t.is_subclass_of::<pyo3::types::PyTuple>()? => Self::PyTuple(vec![Self::Unknown]),

            // Additional types - std
            t if t.is_subclass_of::<pyo3::types::PySlice>()? => Self::PySlice,

            // Additional types - num-complex
            t if t.is_subclass_of::<pyo3::types::PyComplex>()? => Self::PyComplex,

            // Additional types - datetime
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyDate>()? => Self::PyDate,
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyDateTime>()? => Self::PyDateTime,
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyDelta>()? => Self::PyDelta,
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyTime>()? => Self::PyTime,
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyTzInfo>()? => Self::PyTzInfo,

            // Python-specific types
            t if t.is_subclass_of::<pyo3::types::PyCapsule>()? => Self::PyCapsule,
            t if t.is_subclass_of::<pyo3::types::PyCFunction>()? => Self::PyCFunction,
            #[cfg(not(Py_LIMITED_API))]
            t if t.is_subclass_of::<pyo3::types::PyCode>()? => Self::PyCode,
            #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
            t if t.is_subclass_of::<pyo3::types::PyFrame>()? => Self::PyFrame,
            #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
            t if t.is_subclass_of::<pyo3::types::PyFunction>()? => Self::PyFunction {
                param_types: vec![Self::PyEllipsis],
                return_annotation: Box::new(Self::Unknown),
            },
            t if t.is_subclass_of::<pyo3::types::PyModule>()? => Self::PyModule,
            #[cfg(not(PyPy))]
            t if t.is_subclass_of::<pyo3::types::PySuper>()? => Self::PySuper,
            t if t.is_subclass_of::<pyo3::types::PyTraceback>()? => Self::PyTraceback,
            t if t.is_subclass_of::<pyo3::types::PyType>()? => Self::PyType,

            // Handle everything else as string
            _ => Self::from_str(&value.to_string())?,
        })
    }
}

fn is_python_enum_type(value: &pyo3::Bound<pyo3::types::PyType>) -> Result<bool> {
    let py = value.py();
    let enum_type = py.import("enum")?.getattr(pyo3::intern!(py, "Enum"))?;
    Ok(value.is_subclass(enum_type.as_any())?)
}

impl Type {
    fn from_typing(value: pyo3::Bound<pyo3::types::PyAny>) -> Result<Self> {
        let py = value.py();
        debug_assert_eq!(
            value
                .get_type()
                .getattr(pyo3::intern!(py, "__module__"))?
                .to_string(),
            "typing"
        );

        if let Ok(wrapping_type) = value.getattr(pyo3::intern!(py, "__origin__")) {
            let wrapping_type = Self::try_from(wrapping_type)?;
            Ok(
                if let Ok(inner_types) = value
                    .getattr(pyo3::intern!(py, "__args__"))
                    .and_then(|inner_types| Ok(inner_types.cast_into::<pyo3::types::PyTuple>()?))
                {
                    let inner_types = inner_types
                        .iter()
                        .map(Self::try_from)
                        .collect::<Result<Vec<_>>>()?;
                    match wrapping_type {
                        Self::Union(..) => {
                            if inner_types.len() == 2 && inner_types.contains(&Self::PyNone) {
                                Self::Optional(Box::new(
                                    inner_types
                                        .iter()
                                        .find(|x| **x != Self::PyNone)
                                        .unwrap_or_else(|| unreachable!())
                                        .to_owned(),
                                ))
                            } else {
                                Self::Union(inner_types)
                            }
                        }
                        Self::Optional(..) => {
                            // debug_assert_eq!(inner_types.len(), 1);
                            Self::Optional(Box::new(inner_types[0].clone()))
                        }
                        Self::PyDict { .. } => {
                            // debug_assert_eq!(inner_types.len(), 2);
                            if inner_types.len() == 2 {
                                Self::PyDict {
                                    key_type: Box::new(inner_types[0].clone()),
                                    value_type: Box::new(inner_types[1].clone()),
                                }
                            } else {
                                Self::PyDict {
                                    key_type: Box::new(Self::Unknown),
                                    value_type: Box::new(Self::Unknown),
                                }
                            }
                        }
                        Self::PyFrozenSet(..) => {
                            // debug_assert_eq!(inner_types.len(), 1);
                            Self::PyFrozenSet(Box::new(inner_types[0].clone()))
                        }
                        Self::PyList(..) => {
                            // debug_assert_eq!(inner_types.len(), 1);
                            Self::PyList(Box::new(inner_types[0].clone()))
                        }
                        Self::PySet(..) => {
                            // debug_assert_eq!(inner_types.len(), 1);
                            Self::PySet(Box::new(inner_types[0].clone()))
                        }
                        Self::PyTuple(..) => Self::PyTuple(inner_types),
                        Self::PyFunction { .. } => {
                            // debug_assert!(!inner_types.is_empty());
                            Self::PyFunction {
                                param_types: match inner_types.len() {
                                    1 => Vec::default(),
                                    _ => inner_types[..inner_types.len() - 1].to_owned(),
                                },
                                return_annotation: Box::new(
                                    inner_types
                                        .last()
                                        .unwrap_or_else(|| unreachable!())
                                        .to_owned(),
                                ),
                            }
                        }
                        Self::PyType => {
                            // debug_assert_eq!(inner_types.len(), 1);
                            inner_types[0].clone()
                        }
                        _ => {
                            // TODO: Handle other types with inner types if useful (e.g. Generator)
                            wrapping_type
                        }
                    }
                } else {
                    // If there are no inner types, return just the wrapping type
                    wrapping_type
                },
            )
        } else {
            // Handle everything else as string
            Type::from_str(&value.to_string())
        }
    }
}

impl std::str::FromStr for Type {
    type Err = PyBindgenError;
    fn from_str(value: &str) -> Result<Self> {
        Ok(match value {
            "Any" => Self::PyAny,

            // Primitives
            "bool" => Self::PyBool,
            "bytearray" => Self::PyByteArray,
            "bytes" => Self::PyBytes,
            "float" => Self::PyFloat,
            "int" => Self::PyInt,
            "str" => Self::PyString,

            // Enums
            //
            // PEP 604 unions (`X | Y`). The split must be bracket-aware and operate on
            // **top-level** `|` only, so that a `|` nested inside a container's type
            // arguments (e.g. `dict[str, int | float]`) is left for the container arm
            // below to recurse into — splitting it here would mangle the container
            // (`["dict[str, int", "float]"]`) and abort generation. A `X | None` shape
            // lowers to `Optional<X>`; a genuine multi-type union (no `None`) has no
            // faithful Rust type, so it falls back to the untyped `Union` (which lowers
            // to `PyAny`) rather than aborting.
            r#union if has_top_level(r#union, '|') => {
                let parts = split_top_level(r#union, '|');
                let non_none = parts
                    .iter()
                    .filter(|part| !matches!(part.as_str(), "None" | "NoneType"))
                    .cloned()
                    .collect_vec();
                let has_none = non_none.len() < parts.len();
                if has_none && non_none.len() == 1 {
                    let inner_type = Self::from_str(&non_none[0])?;
                    Self::Optional(Box::new(inner_type))
                } else {
                    let inner_types = parts
                        .iter()
                        .map(|part| Self::from_str(part))
                        .collect::<Result<_>>()?;
                    Self::Union(inner_types)
                }
            }
            "Union" => Self::Union(vec![Self::Unknown]),
            "" | "None" | "NoneType" => Self::PyNone,

            // Collections
            // Generic collection-protocol container annotation. Only an external
            // IR provider emits `Collection[<elem>]` (the live path emits `list[...]`),
            // so this branch never fires on the live introspection path.
            collection if collection.starts_with("Collection[") && collection.ends_with(']') => {
                let inner_type = Self::from_str(
                    collection
                        .strip_prefix("Collection[")
                        .unwrap_or_else(|| unreachable!())
                        .strip_suffix(']')
                        .unwrap_or_else(|| unreachable!()),
                )?;
                Self::Collection(Box::new(inner_type))
            }
            // Fixed-shape numeric array annotation `Array[<elem>; d1, d2, ...]`.
            // Only an external IR provider emits this (the live path emits
            // `list[...]` for arrays), so this branch never fires on the live
            // introspection path and the live output stays byte-identical.
            fixed_array
                if fixed_array.starts_with("Array[")
                    && fixed_array.ends_with(']')
                    // The `;` separator is what makes this annotation IR-exclusive:
                    // Python subscript syntax cannot contain it, so a live annotation
                    // like `Array[float]` falls through to `Other` instead of aborting
                    // generation here.
                    && fixed_array.contains(';') =>
            {
                let inner = fixed_array
                    .strip_prefix("Array[")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix(']')
                    .unwrap_or_else(|| unreachable!());
                let (elem_str, dims_str) = inner.split_once(';').ok_or_else(|| {
                    PyBindgenError::CodegenError(format!(
                        "Invalid fixed-array annotation '{value}' \
                         (expected 'Array[<elem>; d1, d2, ...]')"
                    ))
                })?;
                let dims = dims_str
                    .split(',')
                    .map(str::trim)
                    .map(|dim| {
                        dim.parse::<usize>().map_err(|_| {
                            PyBindgenError::CodegenError(format!(
                                "Invalid fixed-array dimension '{dim}' in annotation '{value}'"
                            ))
                        })
                    })
                    .collect::<Result<Vec<usize>>>()?;
                let inner_type = Self::from_str(elem_str.trim())?;
                Self::FixedArray(Box::new(inner_type), dims)
            }
            dict if dict.starts_with("dict[") && dict.ends_with(']') => {
                let mut inner_types = dict
                    .strip_prefix("dict[")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix(']')
                    .unwrap_or_else(|| unreachable!())
                    .split(',')
                    .map(|x| x.trim().to_owned())
                    .collect_vec();
                repair_complex_sequence(&mut inner_types, ',')?;
                // debug_assert_eq!(inner_types.len(), 2);
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::from_str(x))
                    .collect::<Result<Vec<_>>>()?;
                if inner_types.len() == 2 {
                    Self::PyDict {
                        key_type: Box::new(inner_types[0].clone()),
                        value_type: Box::new(inner_types[1].clone()),
                    }
                } else {
                    // A subscripted `dict[...]` with other than two arguments is
                    // malformed; surface it rather than silently emitting an untyped
                    // dict (mirrors the crate's "surface malformed IR" stance). A bare
                    // `dict` is still accepted as untyped by the arm below.
                    return Err(PyBindgenError::CodegenError(format!(
                        "Invalid dict annotation '{value}' \
                         (expected two type arguments, 'dict[<key>, <value>]')"
                    )));
                }
            }
            "dict" | "Dict" | "Mapping" => Self::PyDict {
                key_type: Box::new(Self::Unknown),
                value_type: Box::new(Self::Unknown),
            },
            frozenset if frozenset.starts_with("frozenset[") && frozenset.ends_with(']') => {
                let inner_type = Self::from_str(
                    frozenset
                        .strip_prefix("frozenset[")
                        .unwrap_or_else(|| unreachable!())
                        .strip_suffix(']')
                        .unwrap_or_else(|| unreachable!()),
                )?;
                Self::PyFrozenSet(Box::new(inner_type))
            }
            list if list.starts_with("list[") && list.ends_with(']') => {
                let inner_type = Self::from_str(
                    list.strip_prefix("list[")
                        .unwrap_or_else(|| unreachable!())
                        .strip_suffix(']')
                        .unwrap_or_else(|| unreachable!()),
                )?;
                Self::PyList(Box::new(inner_type))
            }
            "list" => Self::PyList(Box::new(Self::Unknown)),
            sequence if sequence.starts_with("Sequence[") && sequence.ends_with(']') => {
                let inner_type = Self::from_str(
                    sequence
                        .strip_prefix("Sequence[")
                        .unwrap_or_else(|| unreachable!())
                        .strip_suffix(']')
                        .unwrap_or_else(|| unreachable!()),
                )?;
                Self::PyList(Box::new(inner_type))
            }
            "Sequence" => Self::PyList(Box::new(Self::Unknown)),
            // `Iterable`/`Iterator` (subscripted or bare) map to `PyAny`, NOT
            // `Vec`/`PyList`: pyo3's `Vec` extraction rejects a generator (the canonical
            // iterator value), so lowering to `Vec` produced bindings that fail at
            // runtime on any real iterator. `PyAny` is the faithful, always-extractable
            // handle; the consumer can `try_iter()` it as needed.
            "Iterable" | "Iterator" => Self::PyAny,
            iterable if iterable.starts_with("Iterable[") && iterable.ends_with(']') => Self::PyAny,
            iterator if iterator.starts_with("Iterator[") && iterator.ends_with(']') => Self::PyAny,
            set if set.starts_with("set[") && set.ends_with(']') => {
                let inner_type = Self::from_str(
                    set.strip_prefix("set[")
                        .unwrap_or_else(|| unreachable!())
                        .strip_suffix(']')
                        .unwrap_or_else(|| unreachable!()),
                )?;
                Self::PySet(Box::new(inner_type))
            }
            tuple if tuple.starts_with("tuple[") && tuple.ends_with(']') => {
                let mut inner_types = tuple
                    .strip_prefix("tuple[")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix(']')
                    .unwrap_or_else(|| unreachable!())
                    .split(',')
                    .map(|x| x.trim().to_owned())
                    .collect_vec();
                repair_complex_sequence(&mut inner_types, ',')?;
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::from_str(x))
                    .collect::<Result<_>>()?;
                Self::PyTuple(inner_types)
            }
            "tuple" => Self::PyTuple(vec![Self::Unknown]),

            // Additional types - std
            "ipaddress.IPv4Address" => Self::IpV4Addr,
            "ipaddress.IPv6Address" => Self::IpV6Addr,
            "os.PathLike" | "pathlib.Path" => Self::Path,
            "slice" => Self::PySlice,

            // Additional types - num-complex
            "complex" => Self::PyComplex,

            // Additional types - datetime
            #[cfg(not(Py_LIMITED_API))]
            "datetime.date" => Self::PyDate,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.datetime" => Self::PyDateTime,
            "timedelta" => Self::PyDelta,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.time" => Self::PyTime,
            #[cfg(not(Py_LIMITED_API))]
            "datetime.tzinfo" => Self::PyTzInfo,

            // Python-specific types
            "capsule" => Self::PyCapsule,
            "cfunction" => Self::PyCFunction,
            #[cfg(not(Py_LIMITED_API))]
            "code" => Self::PyCode,
            "Ellipsis" | "..." => Self::PyEllipsis,
            #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
            "frame" => Self::PyFrame,
            "function" => Self::PyFunction {
                param_types: vec![Self::PyEllipsis],
                return_annotation: Box::new(Self::Unknown),
            },
            callable if callable.starts_with("Callable[") && callable.ends_with(']') => {
                let mut inner_types = callable
                    .strip_prefix("Callable[")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix(']')
                    .unwrap_or_else(|| unreachable!())
                    .split(',')
                    .map(|x| x.trim().to_owned())
                    .collect_vec();
                repair_complex_sequence(&mut inner_types, ',')?;
                // debug_assert!(!inner_types.is_empty());
                let inner_types = inner_types
                    .iter()
                    .map(|x| Self::from_str(x))
                    .collect::<Result<Vec<_>>>()?;
                Self::PyFunction {
                    param_types: match inner_types.len() {
                        1 => Vec::default(),
                        _ => inner_types[..inner_types.len() - 1].to_owned(),
                    },
                    return_annotation: Box::new(
                        inner_types
                            .last()
                            .unwrap_or_else(|| unreachable!())
                            .to_owned(),
                    ),
                }
            }
            "Callable" | "callable" => Self::PyFunction {
                param_types: vec![Self::PyEllipsis],
                return_annotation: Box::new(Self::Unknown),
            },
            "module" => Self::PyModule,
            #[cfg(not(PyPy))]
            "super" => Self::PySuper,
            "traceback" => Self::PyTraceback,
            // `type[X]` is a Python *type object* (a class), not an instance of
            // `X`. Unwrapping it to `X` made return-position extraction always fail (a
            // class object cannot be extracted as an instance) and forward-position
            // callers pass an instance where a class is expected. Map it to the Python
            // type object instead; the inner `X` carries no faithful Rust type here.
            typ if typ.starts_with("type[") && typ.ends_with(']') => Self::PyType,

            // classes
            class if class.starts_with("<class '") && class.ends_with("'>") => Self::from_str(
                class
                    .strip_prefix("<class '")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix("'>")
                    .unwrap_or_else(|| unreachable!()),
            )?,

            // enums
            enume if enume.starts_with("<enum '") && enume.ends_with("'>") => Self::from_str(
                enume
                    .strip_prefix("<enum '")
                    .unwrap_or_else(|| unreachable!())
                    .strip_suffix("'>")
                    .unwrap_or_else(|| unreachable!()),
            )?,

            // typing
            typing if typing.starts_with("typing.") => Self::from_str(
                typing
                    .strip_prefix("typing.")
                    .unwrap_or_else(|| unreachable!()),
            )?,

            // collections.abc
            collections_abc if collections_abc.starts_with("collections.abc.") => Self::from_str(
                collections_abc
                    .strip_prefix("collections.abc.")
                    .unwrap_or_else(|| unreachable!()),
            )?,
            // collections
            collections if collections.starts_with("collections.") => Self::from_str(
                collections
                    .strip_prefix("collections.")
                    .unwrap_or_else(|| unreachable!()),
            )?,

            // Forbidden types
            forbidden if crate::config::FORBIDDEN_TYPE_NAMES.contains(&forbidden) => Self::PyAny,

            // Other types, that might be known (custom types of modules)
            other => Self::Other(other.to_owned()),
        })
    }
}

/// Net `[`/`]` bracket depth of `element`, as a signed count.
///
/// Signed so an element with more `]` than `[` (an unbalanced fragment) yields a
/// negative value instead of underflowing an unsigned subtraction (which panicked
/// under overflow checks — see the unbalanced-bracket regression).
fn bracket_depth(element: &str) -> isize {
    element.matches('[').count() as isize - element.matches(']').count() as isize
}

// TODO: Refactor `repair_complex_sequence()` into something more sensible
/// Repairs complex wrapped sequences.
///
/// A subscript such as `dict[str, int]` is naively split on `,` into
/// `["dict[str", " int]"]`; this rejoins the fragments so each element is again a
/// self-contained (bracket-balanced) type. Returns an [`Err`] on structurally
/// unbalanced brackets (e.g. an excess `]`) rather than panicking on a signed/unsigned
/// mismatch.
fn repair_complex_sequence(sequence: &mut Vec<String>, separator: char) -> Result<()> {
    if sequence.is_empty() {
        return Ok(());
    }

    let mut traversed_all_elements = false;
    let mut start_index = 0;
    'outer: while !traversed_all_elements {
        traversed_all_elements = true;
        'inner: for i in start_index..(sequence.len() - 1) {
            let mut n_scopes = bracket_depth(&sequence[i]);
            if n_scopes < 0 {
                return Err(PyBindgenError::CodegenError(format!(
                    "Unbalanced brackets in type annotation fragment '{}'",
                    sequence[i]
                )));
            }
            if n_scopes == 0 {
                continue;
            }
            for j in (i + 1)..sequence.len() {
                n_scopes += bracket_depth(&sequence[j]);
                if n_scopes < 0 {
                    return Err(PyBindgenError::CodegenError(format!(
                        "Unbalanced brackets in type annotation fragment '{}'",
                        sequence[j]
                    )));
                }
                if n_scopes == 0 {
                    let mut new_element = sequence[i].clone();
                    for relevant_element in sequence.iter().take(j + 1).skip(i + 1) {
                        new_element = format!("{new_element}{separator}{relevant_element}");
                    }
                    sequence[i] = new_element;
                    sequence.drain((i + 1)..=j);
                    if j < sequence.len() - 1 {
                        traversed_all_elements = false;
                        start_index = i;
                        break 'inner;
                    } else {
                        break 'outer;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Whether `s` contains `sep` at bracket-nesting depth zero (i.e. outside any `[...]`).
///
/// Used to detect a **top-level** PEP 604 union `|` so a `|` nested inside a
/// container's type arguments (`dict[str, int | float]`) is not mistaken for a
/// top-level union operator.
fn has_top_level(s: &str, sep: char) -> bool {
    let mut depth: isize = 0;
    for c in s.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ if c == sep && depth <= 0 => return true,
            _ => {}
        }
    }
    false
}

/// Split `s` on `sep` occurrences at bracket-nesting depth zero, trimming each part.
///
/// Nested separators inside `[...]` are preserved intact so the container arms can
/// recurse into them.
fn split_top_level(s: &str, sep: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth: isize = 0;
    let mut current = String::new();
    for c in s.chars() {
        match c {
            '[' => {
                depth += 1;
                current.push(c);
            }
            ']' => {
                depth -= 1;
                current.push(c);
            }
            _ if c == sep && depth <= 0 => {
                parts.push(current.trim().to_owned());
                current = String::new();
            }
            _ => current.push(c),
        }
    }
    parts.push(current.trim().to_owned());
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_repair_complex_sequence() {
        // Arrange
        let mut sequence = vec!["dict[str".to_string(), "Any]".to_string()];

        // Act
        repair_complex_sequence(&mut sequence, ',').unwrap();

        // Assert
        assert_eq!(sequence, vec!["dict[str,Any]".to_string()]);
    }

    // An element carrying an excess `]` (net-negative bracket depth) must be
    // reported as an error, not panic on an unsigned underflow under overflow checks.
    #[test]
    fn repair_complex_sequence_rejects_unbalanced_brackets() {
        // `int]` carries a net-negative bracket depth (excess `]`), the exact shape the
        // `tuple[int], str]` annotation fragments into after the outer `tuple[...]` strip.
        let mut sequence = vec!["int]".to_string(), "str".to_string()];
        assert!(
            repair_complex_sequence(&mut sequence, ',').is_err(),
            "an excess `]` must surface as Err, not panic"
        );
    }

    // An annotation whose fragmentation yields an excess `]` (`tuple[int], str]`)
    // must return Err from `from_str` rather than panicking.
    #[test]
    fn from_str_unbalanced_bracket_annotation_returns_err() {
        assert!(
            Type::from_str("tuple[int], str]").is_err(),
            "unbalanced-bracket annotation must be Err, not panic"
        );
    }

    // A `|` nested inside a container's type arguments must NOT be split at the
    // top level; the container arm handles it (the nested union lowering to PyAny).
    #[test]
    fn nested_union_inside_container_is_not_top_level_split() {
        let parsed = Type::from_str("dict[str, int | float]").unwrap();
        match parsed {
            Type::PyDict {
                key_type,
                value_type,
            } => {
                assert_eq!(*key_type, Type::PyString);
                // The nested `int | float` union is a genuine multi-type union.
                assert!(
                    matches!(*value_type, Type::Union(_)),
                    "nested `int | float` should parse as a union, got {value_type:?}"
                );
            }
            other => panic!("expected PyDict, got {other:?}"),
        }
    }

    // `X | None` at the top level lowers to Optional<X>.
    #[test]
    fn top_level_optional_union() {
        assert_eq!(
            Type::from_str("int | None").unwrap(),
            Type::Optional(Box::new(Type::PyInt))
        );
    }

    // A genuine multi-type union (no None) is a `Union` (lowers to PyAny) rather
    // than aborting generation.
    #[test]
    fn top_level_multi_type_union_is_union_not_abort() {
        let parsed = Type::from_str("int | str | bytes").unwrap();
        assert!(
            matches!(parsed, Type::Union(ref v) if v.len() == 3),
            "a 3-way union must parse as Union(3), got {parsed:?}"
        );
    }

    // `type[X]` maps to a Python type object, not to `X`.
    #[test]
    fn type_subscript_maps_to_py_type() {
        assert_eq!(Type::from_str("type[int]").unwrap(), Type::PyType);
    }

    // Iterator/Iterable annotations map to PyAny (a generator is not extractable
    // as a `Vec`), not to `PyList`.
    #[test]
    fn iterator_iterable_map_to_py_any_not_list() {
        assert_eq!(Type::from_str("Iterator[int]").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterable[int]").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterator").unwrap(), Type::PyAny);
        assert_eq!(Type::from_str("Iterable").unwrap(), Type::PyAny);
    }
}
