use crate::{syntax::Path, Result};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyModule;

pub enum AttributeVariant {
    Import,
    Module,
    Class,
    Function,
    Method,
    Closure,
    TypeVar,
    Property,
}

impl AttributeVariant {
    pub fn determine(
        py: pyo3::prelude::Python,
        attr: &pyo3::Bound<pyo3::prelude::PyAny>,
        attr_type: &pyo3::Bound<pyo3::types::PyType>,
        attr_module: &Path,
        owner_name: &Path,
        consider_import: bool,
    ) -> Result<Self> {
        // Cheapest signals first: C-level subclass-flag checks, no Python-level call.
        let is_submodule = attr_type
            .is_subclass_of::<pyo3::types::PyModule>()
            .unwrap_or(false);
        let is_class = attr_type
            .is_subclass_of::<pyo3::types::PyType>()
            .unwrap_or(false);
        let is_builtin_function = attr_type
            .is_subclass_of::<pyo3::types::PyCFunction>()
            .unwrap_or(false);

        // `inspect.isfunction`/`ismethod` are GIL round-trips; evaluate each at most once,
        // and only when the decision actually reaches for it -- a submodule or class is
        // settled by the cheap flags above without ever calling `inspect`.
        let mut function_flag: Option<bool> = None;
        let mut method_flag: Option<bool> = None;

        // Import classification (module path only), ordered cheapest-first: the module
        // comparison and the C-level flags gate the `inspect` calls, and `str(attr)` --
        // which can be arbitrarily expensive for a heavy `__repr__` and is never consulted
        // off the import path -- is evaluated last, only once everything else has matched.
        // Boolean `&&`/`||` are commutative in value, so this yields exactly the original
        // `consider_import && is_external && (is_submodule || is_class || is_function ||
        // is_method)` (with `is_external = !is_in_locals && attr_module != owner_name`).
        let is_import = consider_import
            && attr_module != owner_name
            && (is_submodule
                || is_class
                || cached_flag(&mut function_flag, || is_function(py, attr))?
                || cached_flag(&mut method_flag, || is_method(py, attr))?)
            && !attr.to_string().contains("<locals>");
        if is_import {
            return Ok(Self::Import);
        }
        if is_submodule {
            return Ok(Self::Module);
        }
        if is_class {
            return Ok(Self::Class);
        }
        if is_builtin_function || cached_flag(&mut function_flag, || is_function(py, attr))? {
            return Ok(Self::Function);
        }
        if cached_flag(&mut method_flag, || is_method(py, attr))? {
            return Ok(Self::Method);
        }

        // Closure and type-variable classification need the attribute type's defining
        // module and name. Fetch them lazily here -- the common submodule/class/function/
        // method attributes returned above never consult them.
        // `attr_type.name()` can be empty/absent for a pathological metaclass; keep it a raw
        // string (an empty one is harmless here) rather than `Ident::from_py`, which
        // debug-asserts on empty input. It is only compared against the literal "partial".
        let attr_type_name = attr_type.name().map(|n| n.to_string()).unwrap_or_default();
        let attr_type_module = Path::from_py(
            &attr_type
                .getattr(pyo3::intern!(py, "__module__"))
                .map(|a| a.to_string())
                .unwrap_or_default(),
        );

        let is_closure =
            attr_type_module.to_py().as_str() == "functools" && attr_type_name == "partial";
        if is_closure {
            return Ok(Self::Closure);
        }

        // Type-variable-like attributes are the annotation machinery a module re-exports:
        // `TypeVar`/`ParamSpec`/`NewType` instances, subscripted generic aliases, special
        // forms, and PEP 604 unions. `typing` exports essentially nothing but that
        // machinery, so the defining module of the attribute's type is a sound signal
        // there. `types` is NOT: it is mostly ordinary runtime objects (a plain
        // `config = types.SimpleNamespace(...)` must stay a property), so its type-like
        // members are matched positively by instance -- `types.UnionType` (`int | str`) and
        // `types.GenericAlias` (`list[int]`, PEP 585 generics) -- via `is_union_type` /
        // `is_generic_alias`.
        let is_type = attr_type_module.to_py().as_str() == "typing"
            || is_union_type(py, attr)
            || is_generic_alias(py, attr);
        if is_type {
            return Ok(Self::TypeVar);
        }

        Ok(Self::Property)
    }
}

/// Return a memoized boolean, computing it once on first request. The backing signals are
/// independent `inspect` GIL round-trips, so this avoids both recomputation and -- when the
/// classification returns before the flag is ever needed -- any evaluation at all.
fn cached_flag(slot: &mut Option<bool>, compute: impl FnOnce() -> Result<bool>) -> Result<bool> {
    match slot {
        Some(value) => Ok(*value),
        None => {
            let value = compute()?;
            *slot = Some(value);
            Ok(value)
        }
    }
}

/// The `inspect` module, imported once per interpreter process and reused across every
/// attribute (the previous code re-imported it for each one).
fn inspect_module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    static INSPECT: PyOnceLock<Py<PyModule>> = PyOnceLock::new();
    Ok(INSPECT
        .get_or_try_init(py, || py.import("inspect").map(Bound::unbind))?
        .bind(py)
        .clone())
}

fn is_function(py: Python<'_>, attr: &Bound<PyAny>) -> Result<bool> {
    Ok(inspect_module(py)?
        .call_method1(pyo3::intern!(py, "isfunction"), (attr,))?
        .is_truthy()?)
}

fn is_method(py: Python<'_>, attr: &Bound<PyAny>) -> Result<bool> {
    Ok(inspect_module(py)?
        .call_method1(pyo3::intern!(py, "ismethod"), (attr,))?
        .is_truthy()?)
}

/// Whether `attr` is a PEP 604 union value (`int | str`), matched by *identity* against a
/// once-imported `types.UnionType`. Identity, not `isinstance`: Python 3.14 aliases
/// `types.UnionType` to `typing.Union`, and `isinstance(x, typing.Union)` raises
/// `TypeError` (which would silently degrade to `false`); `UnionType` has no subclasses, so
/// identity equals `isinstance` on every earlier version. A missing `types.UnionType`
/// (older interpreters) degrades to `false`, exactly as the previous inline code did.
fn is_union_type(py: Python<'_>, attr: &Bound<PyAny>) -> bool {
    static UNION_TYPE: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    UNION_TYPE
        .get_or_try_init(py, || {
            py.import("types")?.getattr("UnionType").map(Bound::unbind)
        })
        .is_ok_and(|union_type| attr.get_type().is(union_type.bind(py)))
}

/// Whether `attr` is a PEP 585 subscripted generic (`list[int]`, `dict[str, int]`),
/// matched by `isinstance` against a once-imported `types.GenericAlias`. Deliberately
/// classified type-like even though it is not a subclass of `type`, so a builtin generic is
/// treated the same as the equivalent `typing.List[int]`. A missing sentinel degrades to
/// `false`, as the previous inline code did.
fn is_generic_alias(py: Python<'_>, attr: &Bound<PyAny>) -> bool {
    static GENERIC_ALIAS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    GENERIC_ALIAS
        .get_or_try_init(py, || {
            py.import("types")?
                .getattr("GenericAlias")
                .map(Bound::unbind)
        })
        .is_ok_and(|generic_alias| attr.is_instance(generic_alias.bind(py)).unwrap_or(false))
}
