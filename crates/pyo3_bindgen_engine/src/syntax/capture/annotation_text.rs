//! Canonical rendering for the supported retained annotation tree.

use std::collections::{BTreeMap, BTreeSet};

use crate::planning::Type;

/// Unknown has the same dynamic generated mapping as Any; unsupported shapes
/// remain unavailable to the caller so it can record a loss at the whole slot.
pub(super) fn render(
    typ: &Type,
    module: &str,
    nominal_paths: &BTreeSet<String>,
    enum_alias_paths: &BTreeMap<(String, String), Option<String>>,
    depth: usize,
) -> Option<String> {
    if depth >= 32 {
        return None;
    }
    let child = |typ: &Type| render(typ, module, nominal_paths, enum_alias_paths, depth + 1);
    let generic = |head: &str, typ: &Type| child(typ).map(|inner| format!("{head}[{inner}]"));
    let multiple = |head: &str, types: &[Type]| {
        let items = types.iter().map(child).collect::<Option<Vec<_>>>()?;
        Some(format!("{head}[{}]", items.join(", ")))
    };
    Some(match typ {
        Type::PyAny | Type::Unknown => "typing.Any".to_owned(),
        Type::Other(name) => {
            if let Some(alias) = enum_alias_paths.get(&(module.to_owned(), name.clone())) {
                return alias.clone();
            }
            if nominal_paths.contains(name) || name == "numpy.ndarray" {
                name.clone()
            } else {
                let qualified = format!("{module}.{name}");
                if nominal_paths.contains(&qualified) {
                    qualified
                } else {
                    return None;
                }
            }
        }
        Type::PyBool => "builtins.bool".to_owned(),
        Type::PyByteArray => "builtins.bytearray".to_owned(),
        Type::PyBytes => "builtins.bytes".to_owned(),
        Type::PyFloat => "builtins.float".to_owned(),
        Type::PyInt => "builtins.int".to_owned(),
        Type::PyString => "builtins.str".to_owned(),
        Type::Optional(inner) => return generic("typing.Optional", inner),
        Type::Union(types) if types.len() >= 2 => return multiple("typing.Union", types),
        Type::Union(_) => return None,
        Type::PyNone => "None".to_owned(),
        // Collection/Array are IR-only semantics even if supplied as live strings.
        Type::Collection(_) | Type::FixedArray(..) => return None,
        Type::PyDict {
            key_type,
            value_type,
        } => format!(
            "builtins.dict[{}, {}]",
            child(key_type)?,
            child(value_type)?
        ),
        Type::PyFrozenSet(inner) => return generic("builtins.frozenset", inner),
        Type::PyList(inner) => return generic("builtins.list", inner),
        Type::PySet(inner) => return generic("builtins.set", inner),
        Type::PyTuple(types) if !types.is_empty() => return multiple("builtins.tuple", types),
        Type::PyTuple(_) => return None,
        Type::IpV4Addr => "ipaddress.IPv4Address".to_owned(),
        Type::IpV6Addr => "ipaddress.IPv6Address".to_owned(),
        Type::Path => "pathlib.Path".to_owned(),
        Type::PySlice => "builtins.slice".to_owned(),
        Type::PyComplex => "builtins.complex".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDate => "datetime.date".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDateTime => "datetime.datetime".to_owned(),
        Type::PyDelta => "datetime.timedelta".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTime => "datetime.time".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTzInfo => "datetime.tzinfo".to_owned(),
        Type::PyCapsule => "builtins.capsule".to_owned(),
        Type::PyCFunction => "builtins.cfunction".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyCode => "builtins.code".to_owned(),
        Type::PyEllipsis => "...".to_owned(),
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        Type::PyFrame => "builtins.frame".to_owned(),
        Type::PyFunction {
            param_types,
            return_annotation,
        } if param_types == &[Type::PyEllipsis] && **return_annotation == Type::Unknown => {
            "builtins.function".to_owned()
        }
        Type::PyFunction { .. } => return None,
        Type::PyModule => "builtins.module".to_owned(),
        #[cfg(not(PyPy))]
        Type::PySuper => "builtins.super".to_owned(),
        Type::PyTraceback => "builtins.traceback".to_owned(),
        Type::PyType => "builtins.type".to_owned(),
    })
}
