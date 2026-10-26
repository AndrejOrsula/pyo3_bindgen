use crate::Result;
use crate::runtime_sentinels::{self, StdlibModule};
use crate::syntax::Path;
use pyo3::prelude::*;

#[derive(Clone, Copy)]
pub(crate) enum AttributeVariant {
    Import,
    Module,
    Class,
    Function,
    Method,
    Closure,
    TypeVar,
    Property,
}

/// Whether attribute classification should recognize imports from foreign modules.
#[derive(Clone, Copy)]
pub(crate) enum ImportClassification {
    /// Include import classification in the decision.
    ConsiderImports,
    /// Treat foreign-module members according to their runtime attribute kind.
    IgnoreImports,
}

impl AttributeVariant {
    /// Whether a callable may use `None` to report an unavailable defining-module
    /// origin. Callable instances are excluded: only Python functions/methods and
    /// built-in callables have that metadata contract.
    pub(crate) fn allows_unavailable_module_origin(
        py: Python<'_>,
        attr: &Bound<'_, PyAny>,
        attr_type: &Bound<'_, pyo3::types::PyType>,
    ) -> Result<bool> {
        if attr_type
            .is_subclass_of::<pyo3::types::PyType>()
            .unwrap_or(false)
        {
            return Ok(false);
        }
        if attr.is_instance_of::<pyo3::types::PyFunction>()
            || attr_type
                .is_subclass_of::<pyo3::types::PyCFunction>()
                .unwrap_or(false)
            || is_builtin_method_descriptor(py, attr)
        {
            return Ok(true);
        }
        if !attr.is_callable() {
            return Ok(false);
        }
        is_method(py, attr)
    }

    pub(crate) fn determine(
        py: Python<'_>,
        attr: &Bound<'_, PyAny>,
        attr_type: &Bound<'_, pyo3::types::PyType>,
        attr_module: &Path,
        owner_name: &Path,
        import_classification: ImportClassification,
    ) -> Result<Self> {
        // Cheapest signals first: C-level subclass-flag checks, no Python-level call.
        let is_submodule = attr_type.is_subclass_of::<PyModule>().unwrap_or(false);
        let is_class = attr_type
            .is_subclass_of::<pyo3::types::PyType>()
            .unwrap_or(false);
        let is_builtin_function = attr_type
            .is_subclass_of::<pyo3::types::PyCFunction>()
            .unwrap_or(false);
        let is_builtin_method_descriptor =
            matches!(import_classification, ImportClassification::IgnoreImports)
                && is_builtin_method_descriptor(py, attr);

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
        // `ImportClassification::ConsiderImports && is_external &&
        // (is_submodule || is_class || is_function || is_method)` (with
        // `is_external = !is_in_locals && attr_module != owner_name`).
        let is_import = matches!(import_classification, ImportClassification::ConsiderImports)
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
        if is_builtin_method_descriptor || cached_flag(&mut method_flag, || is_method(py, attr))? {
            return Ok(Self::Method);
        }

        // Closure and type-variable classification need the attribute type's defining
        // module and name. Fetch them lazily here -- the common submodule/class/function/
        // method attributes returned above never consult them.
        // `attr_type.name()` can be empty/absent for a pathological metaclass; keep it a raw
        // string (an empty one is harmless here) rather than `Ident::from_py`, which
        // debug-asserts on empty input. It is only compared against the literal "partial".
        let attr_type_name = attr_type.name().map(|n| n.to_string()).unwrap_or_default();
        let attr_type_module = Path::from_live_metadata(
            &attr_type
                .getattr(pyo3::intern!(py, "__module__"))
                .map(|a| a.to_string())
                .unwrap_or_default(),
        )?;

        let attr_type_module = attr_type_module.to_py();
        let is_closure = attr_type_module.as_str() == "functools"
            && attr_type_name == "partial"
            && Self::is_exact_functools_partial(py, attr)?;
        if is_closure {
            return Ok(Self::Closure);
        }

        // Type-variable-like attributes are the annotation machinery a module re-exports:
        // `TypeVar`/`ParamSpec`/`NewType` instances, subscripted generic aliases, special
        // forms, and PEP 604 unions. `typing` and `typing_extensions` export essentially
        // nothing but that machinery, so the defining module of the attribute's type is a
        // sound signal there. This includes backported metadata such as `Self` and
        // `TypeAliasType`. `types` is NOT: it is mostly ordinary runtime objects (a plain
        // `config = types.SimpleNamespace(...)` must stay a property), so its type-like
        // members are matched positively by instance -- `types.UnionType` (`int | str`) and
        // `types.GenericAlias` (`list[int]`, PEP 585 generics) -- via `is_union_type` /
        // `is_generic_alias`.
        let is_type = matches!(attr_type_module.as_str(), "typing" | "typing_extensions")
            || is_union_type(py, attr)
            || is_generic_alias(py, attr);
        if is_type {
            return Ok(Self::TypeVar);
        }

        Ok(Self::Property)
    }

    /// Exact runtime identity for the only closure object supported by generation.
    ///
    /// Both `type.__name__` and `type.__module__` are writable on user-defined classes;
    /// they remain a cheap candidate filter in [`Self::determine`], but cannot authorize
    /// closure lowering. This cached canonical type object is shared with function
    /// signature/async traversal.
    pub(crate) fn is_exact_functools_partial(
        py: Python<'_>,
        attr: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let partial = runtime_sentinels::functools_partial(py)?;
        Ok(attr.get_type().as_any().is(&partial))
    }

    pub(crate) fn is_exact_functools_partialmethod(
        py: Python<'_>,
        attr: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let partialmethod = runtime_sentinels::functools_partialmethod(py)?;
        Ok(attr.get_type().as_any().is(&partialmethod))
    }
}

/// Return a memoized boolean, computing it once on first request. The backing signals are
/// independent `inspect` GIL round-trips, so this avoids both recomputation and -- when the
/// classification returns before the flag is ever needed -- any evaluation at all.
fn cached_flag(slot: &mut Option<bool>, compute: impl FnOnce() -> Result<bool>) -> Result<bool> {
    if let Some(value) = slot {
        Ok(*value)
    } else {
        let value = compute()?;
        *slot = Some(value);
        Ok(value)
    }
}

fn is_function(py: Python<'_>, attr: &Bound<'_, PyAny>) -> Result<bool> {
    Ok(runtime_sentinels::inspect_isfunction(py)?
        .call1((attr,))?
        .is_truthy()?)
}

fn is_method(py: Python<'_>, attr: &Bound<'_, PyAny>) -> Result<bool> {
    Ok(runtime_sentinels::inspect_ismethod(py)?
        .call1((attr,))?
        .is_truthy()?)
}

/// Class-level C methods such as `list.append` and slot wrappers such as
/// `object.__init__` are descriptors, not `inspect.ismethod`/`inspect.isfunction`
/// objects. Classify their exact runtime types as methods before they fall through to
/// properties. The corresponding `types.*DescriptorType` module attributes are
/// writable, so classify against `CPython`'s canonical type objects.
fn is_builtin_method_descriptor(_py: Python<'_>, attr: &Bound<'_, PyAny>) -> bool {
    // SAFETY: `attr` is a live PyO3 `Bound` object, and CPython exposes each of
    // these canonical descriptor types as a valid type object for subtype checks.
    // The C-level test preserves real subtypes without invoking replaceable Python
    // `types` exports or user-defined instance checks.
    unsafe {
        pyo3::ffi::PyObject_TypeCheck(
            attr.as_ptr(),
            std::ptr::addr_of_mut!(pyo3::ffi::PyMethodDescr_Type),
        ) != 0
            || pyo3::ffi::PyObject_TypeCheck(
                attr.as_ptr(),
                std::ptr::addr_of_mut!(pyo3::ffi::PyWrapperDescr_Type),
            ) != 0
            || pyo3::ffi::PyObject_TypeCheck(
                attr.as_ptr(),
                std::ptr::addr_of_mut!(pyo3::ffi::PyClassMethodDescr_Type),
            ) != 0
    }
}

/// Whether `attr` is a PEP 604 union value (`int | str`), matched by *identity* against the
/// pre-target `types.UnionType`. Identity, not `isinstance`: Python 3.14 aliases
/// `types.UnionType` to `typing.Union`, and `isinstance(x, typing.Union)` raises
/// `TypeError` (which would silently degrade to `false`); `UnionType` has no subclasses, so
/// identity equals `isinstance` on every earlier version. A missing `types.UnionType`
/// (older interpreters) degrades to `false`, exactly as the previous inline code did.
fn is_union_type(py: Python<'_>, attr: &Bound<'_, PyAny>) -> bool {
    runtime_sentinels::optional_attr(py, StdlibModule::Types, "UnionType").is_ok_and(|union_type| {
        union_type.is_some_and(|union_type| attr.get_type().is(&union_type))
    })
}

/// Whether `attr` is a PEP 585 subscripted generic (`list[int]`, `dict[str, int]`),
/// matched by `isinstance` against the pre-target `types.GenericAlias`. Deliberately
/// classified type-like even though it is not a subclass of `type`, so a builtin generic is
/// treated the same as the equivalent `typing.List[int]`. A missing sentinel degrades to
/// `false`, as the previous inline code did.
fn is_generic_alias(py: Python<'_>, attr: &Bound<'_, PyAny>) -> bool {
    runtime_sentinels::attr(py, StdlibModule::Types, "GenericAlias")
        .is_ok_and(|generic_alias| attr.is_instance(&generic_alias).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::{PyAnyMethods, PyDict, PyDictMethods};

    #[test]
    fn closure_classification_fixture_waits_for_runtime_restoration() {
        use std::sync::mpsc;
        use std::time::Duration;

        Python::initialize();
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let (worker, observation) = Python::attach(|py| {
            let permit = crate::io_utils::acquire_python_runtime(py)
                .expect("fixture must acquire the Python runtime permit");
            let functools = py
                .import(pyo3::intern!(py, "functools"))
                .expect("fixture must import functools");
            let original = functools
                .getattr("partial")
                .expect("fixture must find functools.partial");
            functools
                .delattr("partial")
                .expect("fixture must hide functools.partial while the worker waits");
            let worker = std::thread::spawn(move || {
                started_tx
                    .send(())
                    .expect("fixture start receiver must remain connected");
                closure_classification_requires_exact_functools_partial_type();
                // The timed observation owns and drops the receiver before this worker
                // resumes; completion notification is therefore best-effort by design.
                let _ = finished_tx.send(());
            });
            let observation = py.detach(move || {
                let started = started_rx.recv_timeout(Duration::from_secs(5));
                let finished = finished_rx.recv_timeout(Duration::from_millis(250));
                (started, finished)
            });
            // Restore and release before joining so the worker can finish against
            // the canonical stdlib object and no poisoned sentinel escapes.
            functools
                .setattr("partial", original)
                .expect("fixture must restore functools.partial");
            drop(permit);
            (worker, observation)
        });
        worker
            .join()
            .expect("classification fixture worker must finish without panicking");
        assert!(observation.0.is_ok(), "fixture worker must start");
        assert!(
            matches!(observation.1, Err(mpsc::RecvTimeoutError::Timeout)),
            "fixture must wait for the runtime permit before reading functools"
        );
    }

    #[test]
    fn closure_classification_requires_exact_functools_partial_type() {
        Python::initialize();
        Python::attach(|py| {
            let _runtime_permit = crate::io_utils::acquire_python_runtime(py)
                .expect("fixture must acquire the Python runtime permit");
            let globals = PyDict::new(py);
            py.run(
                pyo3::ffi::c_str!(
                    "import functools\n\
                     real = functools.partial(lambda: None)\n\
                     partial = type('partial', (), {'__module__': 'functools'})\n\
                     spoof = partial()\n"
                ),
                Some(&globals),
                None,
            )
            .expect("fixture Python source must define its partial objects");

            let functools = Path::from_py("functools");
            let owner = Path::from_py("fixture");
            let determine = |name: &str| {
                let value = globals
                    .get_item(name)
                    .expect("fixture global lookup must succeed")
                    .expect("fixture must define the requested global");
                AttributeVariant::determine(
                    py,
                    &value,
                    &value.get_type(),
                    &functools,
                    &owner,
                    ImportClassification::IgnoreImports,
                )
                .expect("fixture attribute classification must succeed")
            };
            assert!(
                matches!(determine("real"), AttributeVariant::Closure),
                "an exact functools.partial must remain a generated closure",
            );
            assert!(
                matches!(determine("spoof"), AttributeVariant::Property),
                "writable type name/module metadata must not impersonate functools.partial",
            );
        });
    }

    #[test]
    fn builtin_descriptor_classification_ignores_mutated_types_sentinels() {
        Python::initialize();
        Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(py, false, false, || {
                runtime_sentinels::prime(py)?;
                let types = py.import(pyo3::intern!(py, "types"))?;
                let names = [
                    "MethodDescriptorType",
                    "WrapperDescriptorType",
                    "ClassMethodDescriptorType",
                ];
                let _restore = names
                    .iter()
                    .map(|name| runtime_sentinels::TestAttributeRestore::new(py, &types, name))
                    .collect::<PyResult<Vec<_>>>()?;
                for name in names {
                    types.setattr(name, py.get_type::<PyAny>())?;
                }

                let inspect = py.import(pyo3::intern!(py, "inspect"))?;
                let method = inspect.call_method1(
                    pyo3::intern!(py, "getattr_static"),
                    (py.get_type::<pyo3::types::PyList>(), "append"),
                )?;
                let wrapper = inspect.call_method1(
                    pyo3::intern!(py, "getattr_static"),
                    (py.get_type::<PyAny>(), "__init__"),
                )?;
                let class_method = inspect.call_method1(
                    pyo3::intern!(py, "getattr_static"),
                    (py.get_type::<PyDict>(), "fromkeys"),
                )?;
                let results = [&method, &wrapper, &class_method]
                    .map(|descriptor| is_builtin_method_descriptor(py, descriptor));

                assert!(
                    results.into_iter().all(std::convert::identity),
                    "canonical C descriptor types must survive mutable `types` aliases",
                );
                Ok(())
            })
            .expect("descriptor classification fixture must succeed");
        });
    }

    #[test]
    fn type_like_classification_ignores_mutated_types_sentinels() {
        Python::initialize();
        Python::attach(|py| {
            crate::io_utils::with_suppressed_python_output(py, false, false, || {
                runtime_sentinels::prime(py)?;
                let types = py.import(pyo3::intern!(py, "types"))?;
                let _restore = ["GenericAlias", "UnionType"]
                    .iter()
                    .map(|name| runtime_sentinels::TestAttributeRestore::new(py, &types, name))
                    .collect::<PyResult<Vec<_>>>()?;
                let generic_type = types.getattr("GenericAlias").ok().map(Bound::unbind);
                let union_type = types.getattr("UnionType").ok().map(Bound::unbind);
                let generic = generic_type.as_ref().map(|_| {
                    py.eval(pyo3::ffi::c_str!("list[int]"), None, None)
                        .expect("fixture must construct a list generic alias")
                        .unbind()
                });
                let union = union_type.as_ref().map(|_| {
                    py.eval(pyo3::ffi::c_str!("int | str"), None, None)
                        .expect("fixture must construct a union type")
                        .unbind()
                });
                let poison = py.get_type::<PyAny>();
                if generic_type.is_some() {
                    types.setattr("GenericAlias", &poison)?;
                }
                if union_type.is_some() {
                    types.setattr("UnionType", &poison)?;
                }

                let classified: PyResult<_> = runtime_sentinels::with_restored(py, || {
                    Ok((
                        generic
                            .as_ref()
                            .map(|value| is_generic_alias(py, value.bind(py))),
                        union
                            .as_ref()
                            .map(|value| is_union_type(py, value.bind(py))),
                    ))
                });
                let generic_poison_restored = generic_type.as_ref().is_none_or(|_| {
                    types
                        .getattr("GenericAlias")
                        .expect("types.GenericAlias must remain present")
                        .is(poison.as_any())
                });
                let union_poison_restored = union_type.as_ref().is_none_or(|_| {
                    types
                        .getattr("UnionType")
                        .expect("types.UnionType must remain present")
                        .is(poison.as_any())
                });

                let (generic_classified, union_classified) = classified?;
                assert_ne!(
                    generic_classified,
                    Some(false),
                    "mutated types.GenericAlias changed generic-alias classification",
                );
                assert_ne!(
                    union_classified,
                    Some(false),
                    "mutated types.UnionType changed union classification",
                );
                assert!(
                    generic_poison_restored && union_poison_restored,
                    "canonical-global guard did not restore target types mutations",
                );
                Ok(())
            })
            .expect("type-like classification fixture must succeed");
        });
    }
}
