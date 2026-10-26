//! Bounded access to the overload callables registered by Python's public typing APIs.
//!
//! This module only discovers callable objects. Parsing their signatures belongs to the
//! live generation caller, which already owns the Python session and source identity.

use pyo3::prelude::*;
use pyo3::types::{PyAnyMethods, PyList, PyListMethods, PyType};

const MAX_SIGNATURES_PER_GROUP: usize = 64;

#[must_use = "overload inspection outcome must be handled"]
pub(crate) enum LiveOverloads<'py> {
    Unavailable,
    Empty,
    Unreadable,
    Present(Vec<Bound<'py, PyAny>>),
}

/// Return the overload declarations for `callable` in public API source order.
///
/// The result distinguishes absent inspection support from an empty registration and from
/// unusable API output. The returned values are the original Python function objects; this
/// function does not inspect annotations or execute any declaration body.
pub(crate) fn inspect<'py>(py: Python<'py>, callable: &Bound<'py, PyAny>) -> LiveOverloads<'py> {
    let get_overloads = match get_overloads_api(py) {
        ApiLookup::Unavailable => return LiveOverloads::Unavailable,
        ApiLookup::Unreadable => return LiveOverloads::Unreadable,
        ApiLookup::Available(api) => api,
    };
    inspect_with_api(callable, &get_overloads)
}

fn inspect_with_api<'py>(
    callable: &Bound<'py, PyAny>,
    get_overloads: &Bound<'py, PyAny>,
) -> LiveOverloads<'py> {
    let Ok(overloads) = get_overloads.call1((callable,)) else {
        return LiveOverloads::Unreadable;
    };
    let Ok(overloads) = overloads.cast_exact::<PyList>() else {
        return LiveOverloads::Unreadable;
    };

    let length = overloads.len();
    if length == 0 {
        return LiveOverloads::Empty;
    }
    // Check the advertised resource bound before reserving or retaining any list elements.
    if length > MAX_SIGNATURES_PER_GROUP {
        return LiveOverloads::Unreadable;
    }
    let Some((classmethod_type, staticmethod_type)) = descriptor_types(callable.py()) else {
        return LiveOverloads::Unreadable;
    };

    let mut declarations = Vec::with_capacity(length);
    for index in 0..length {
        let Ok(declaration) = overloads.get_item(index) else {
            return LiveOverloads::Unreadable;
        };
        if !is_overload_entry(&declaration, &classmethod_type, &staticmethod_type) {
            return LiveOverloads::Unreadable;
        }
        declarations.push(declaration);
    }
    LiveOverloads::Present(declarations)
}

fn descriptor_types(py: Python<'_>) -> Option<(Bound<'_, PyType>, Bound<'_, PyType>)> {
    let classmethod_type = crate::runtime_sentinels::attr(
        py,
        crate::runtime_sentinels::StdlibModule::Builtins,
        "classmethod",
    )
    .ok()?
    .cast_into_exact::<PyType>()
    .ok()?;
    let staticmethod_type = crate::runtime_sentinels::attr(
        py,
        crate::runtime_sentinels::StdlibModule::Builtins,
        "staticmethod",
    )
    .ok()?
    .cast_into_exact::<PyType>()
    .ok()?;
    Some((classmethod_type, staticmethod_type))
}

fn is_overload_entry(
    declaration: &Bound<'_, PyAny>,
    classmethod_type: &Bound<'_, PyType>,
    staticmethod_type: &Bound<'_, PyType>,
) -> bool {
    let actual_type = declaration.get_type();
    if actual_type.is(classmethod_type.as_any()) || actual_type.is(staticmethod_type.as_any()) {
        return declaration
            .getattr(pyo3::intern!(declaration.py(), "__func__"))
            .is_ok_and(|function| function.is_callable());
    }
    declaration.is_callable()
}

#[must_use = "typing API lookup outcome determines overload inspection"]
enum ApiLookup<'py> {
    Unavailable,
    Unreadable,
    Available(Bound<'py, PyAny>),
}

fn get_overloads_api(py: Python<'_>) -> ApiLookup<'_> {
    match crate::runtime_sentinels::optional_attr(
        py,
        crate::runtime_sentinels::StdlibModule::Typing,
        "get_overloads",
    ) {
        Ok(Some(api)) if api.is_callable() => return ApiLookup::Available(api),
        Ok(Some(_)) | Err(_) => return ApiLookup::Unreadable,
        Ok(None) => {}
    }

    let extensions = match py.import("typing_extensions") {
        Ok(module) => module,
        Err(error)
            if crate::runtime_sentinels::is_exact_missing_module(
                py,
                &error,
                "typing_extensions",
            ) =>
        {
            return ApiLookup::Unavailable;
        }
        Err(_) => return ApiLookup::Unreadable,
    };
    match extensions.getattr("get_overloads") {
        Ok(api) if api.is_callable() => ApiLookup::Available(api),
        Err(error) if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            ApiLookup::Unavailable
        }
        Ok(_) | Err(_) => ApiLookup::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::exceptions::PyModuleNotFoundError;
    use pyo3::ffi::c_str;
    use pyo3::types::{PyDict, PyDictMethods, PyModule, PyModuleMethods};

    fn with_python_runtime(f: impl for<'py> FnOnce(Python<'py>)) {
        #[cfg(not(any(PyPy, GraalPy)))]
        Python::initialize();
        Python::attach(|py| {
            let _runtime_permit = crate::io_utils::acquire_python_runtime(py)
                .expect("Python runtime coordination permit");
            f(py);
        });
    }

    fn module<'py>(py: Python<'py>, source: &str, name: &str) -> Bound<'py, PyModule> {
        let module = PyModule::new(py, name).expect("test module");
        py.import("builtins")
            .expect("builtins")
            .getattr("exec")
            .expect("exec")
            .call1((source, module.dict()))
            .expect("execute test fixture");
        module
    }

    fn api_returning_values<'py>(py: Python<'py>, values: &Bound<'py, PyAny>) -> Bound<'py, PyAny> {
        let locals = PyDict::new(py);
        locals.set_item("values", values).expect("test values");
        py.eval(c_str!("lambda f: values"), Some(&locals), Some(&locals))
            .expect("controlled overload provider")
    }

    #[test]
    fn returns_real_overload_functions_in_registration_order_without_calling_them() {
        with_python_runtime(|py| {
            crate::runtime_sentinels::prime(py).expect("runtime sentinel priming");
            let fixture = module(
                py,
                "import typing\ntry:\n    import typing_extensions\nexcept ImportError:\n    typing_extensions = typing\n_overload = typing.overload if hasattr(typing, 'get_overloads') else typing_extensions.overload\n\ndef f(x):\n    raise AssertionError('overload body ran')\n\n@_overload\ndef f(x: int):\n    raise AssertionError('overload body ran')\n\n@_overload\ndef f(x: str):\n    raise AssertionError('overload body ran')\n\ndef f(x):\n    return x\n\ndef declaration_int(x):\n    raise AssertionError('controlled overload body ran')\n\ndef declaration_str(x):\n    raise AssertionError('controlled overload body ran')\n",
                "live_overloads_order",
            );
            let function = fixture.getattr("f").expect("implementation");
            match get_overloads_api(py) {
                ApiLookup::Available(api) => {
                    let expected = api.call1((&function,)).expect("registered declarations");
                    let expected = expected.cast_exact::<PyList>().expect("list");
                    let LiveOverloads::Present(actual) = inspect(py, &function) else {
                        panic!("expected overload declarations");
                    };
                    assert_eq!(actual.len(), 2);
                    for (index, declaration) in actual.iter().enumerate() {
                        assert!(declaration.is(expected.get_item(index).expect("expected item")));
                    }
                }
                ApiLookup::Unavailable => {
                    assert!(matches!(inspect(py, &function), LiveOverloads::Unavailable));
                    let first = fixture
                        .getattr("declaration_int")
                        .expect("first declaration");
                    let second = fixture
                        .getattr("declaration_str")
                        .expect("second declaration");
                    let controlled_values = PyList::new(py, [first, second]).expect("list");
                    let controlled_api = api_returning_values(py, controlled_values.as_any());
                    let LiveOverloads::Present(actual) =
                        inspect_with_api(&function, &controlled_api)
                    else {
                        panic!("expected controlled declarations");
                    };
                    assert_eq!(actual.len(), 2);
                    assert!(actual[0].is(controlled_values.get_item(0).expect("first item")));
                    assert!(actual[1].is(controlled_values.get_item(1).expect("second item")));
                }
                ApiLookup::Unreadable => panic!("expected available or unavailable API"),
            }
        });
    }

    #[test]
    fn preserves_class_and_static_method_descriptors_in_both_decorator_orders() {
        with_python_runtime(|py| {
            crate::runtime_sentinels::prime(py).expect("runtime sentinel priming");
            let fixture = module(
                py,
                "import typing\ntry:\n    import typing_extensions\nexcept ImportError:\n    typing_extensions = typing\n_overload = typing.overload if hasattr(typing, 'get_overloads') else typing_extensions.overload\nclass C:\n    @classmethod\n    @_overload\n    def class_wrapped(cls, value: int): raise AssertionError('body ran')\n    @classmethod\n    @_overload\n    def class_wrapped(cls, value: str): raise AssertionError('body ran')\n    @classmethod\n    def class_wrapped(cls, value): return value\n\n    @_overload\n    @classmethod\n    def class_outer(cls, value: int): raise AssertionError('body ran')\n    @_overload\n    @classmethod\n    def class_outer(cls, value: str): raise AssertionError('body ran')\n    @classmethod\n    def class_outer(cls, value): return value\n\n    @staticmethod\n    @_overload\n    def static_wrapped(value: int): raise AssertionError('body ran')\n    @staticmethod\n    @_overload\n    def static_wrapped(value: str): raise AssertionError('body ran')\n    @staticmethod\n    def static_wrapped(value): return value\n\n    @_overload\n    @staticmethod\n    def static_outer(value: int): raise AssertionError('body ran')\n    @_overload\n    @staticmethod\n    def static_outer(value: str): raise AssertionError('body ran')\n    @staticmethod\n    def static_outer(value): return value\n\ndef _class_wrapped_a(cls, value): raise AssertionError('body ran')\ndef _class_wrapped_b(cls, value): raise AssertionError('body ran')\ndef _class_outer_a(cls, value): raise AssertionError('body ran')\ndef _class_outer_b(cls, value): raise AssertionError('body ran')\ndef _static_wrapped_a(value): raise AssertionError('body ran')\ndef _static_wrapped_b(value): raise AssertionError('body ran')\ndef _static_outer_a(value): raise AssertionError('body ran')\ndef _static_outer_b(value): raise AssertionError('body ran')\n_descriptor_groups = [[classmethod(_class_wrapped_a), classmethod(_class_wrapped_b)], [classmethod(_class_outer_a), classmethod(_class_outer_b)], [staticmethod(_static_wrapped_a), staticmethod(_static_wrapped_b)], [staticmethod(_static_outer_a), staticmethod(_static_outer_b)]]\n",
                "live_overloads_descriptors",
            );
            let class = fixture.getattr("C").expect("class");
            let provider = get_overloads_api(py);
            let descriptor_groups = fixture
                .getattr("_descriptor_groups")
                .expect("controlled descriptor groups")
                .cast_into_exact::<PyList>()
                .expect("descriptor group list");
            for (index, name) in [
                "class_wrapped",
                "class_outer",
                "static_wrapped",
                "static_outer",
            ]
            .into_iter()
            .enumerate()
            {
                let implementation = class.getattr(name).expect("implementation");
                let (expected, actual) = match &provider {
                    ApiLookup::Available(api) => {
                        let expected_value =
                            api.call1((&implementation,)).expect("registered overloads");
                        let expected = expected_value
                            .cast_into_exact::<PyList>()
                            .expect("overload list");
                        let LiveOverloads::Present(actual) = inspect(py, &implementation) else {
                            panic!("expected declarations for {name}");
                        };
                        (expected, actual)
                    }
                    ApiLookup::Unavailable => {
                        assert!(matches!(
                            inspect(py, &implementation),
                            LiveOverloads::Unavailable
                        ));
                        let expected = descriptor_groups
                            .get_item(index)
                            .expect("descriptor group")
                            .cast_into_exact::<PyList>()
                            .expect("descriptor list");
                        let controlled_api = api_returning_values(py, expected.as_any());
                        let LiveOverloads::Present(actual) =
                            inspect_with_api(&implementation, &controlled_api)
                        else {
                            panic!("expected controlled descriptors for {name}");
                        };
                        (expected, actual)
                    }
                    ApiLookup::Unreadable => panic!("expected available or unavailable API"),
                };
                assert_eq!(actual.len(), 2);
                for (index, declaration) in actual.iter().enumerate() {
                    assert!(declaration.is(expected.get_item(index).expect("expected item")));
                }
            }
        });
    }

    #[test]
    fn distinguishes_empty_unreadable_and_over_cap_results() {
        with_python_runtime(|py| {
            let fixture = module(
                py,
                "def f(): pass\ndef not_callable(): pass",
                "live_overloads_states",
            );
            let function = fixture.getattr("f").expect("function");
            let empty = py
                .eval(c_str!("lambda f: []"), None, None)
                .expect("empty-overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &empty),
                LiveOverloads::Empty
            ));

            let non_list = py
                .eval(c_str!("lambda f: ()"), None, None)
                .expect("non-list overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &non_list),
                LiveOverloads::Unreadable
            ));

            let non_callable = py
                .eval(c_str!("lambda f: [object()]"), None, None)
                .expect("non-callable overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &non_callable),
                LiveOverloads::Unreadable
            ));

            let returns_impostor = py
                .eval(
                    c_str!("lambda f: [type('Impostor', (), {'__func__': staticmethod(lambda: None)})()]"),
                    None,
                    None,
                )
                .expect("impostor overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &returns_impostor),
                LiveOverloads::Unreadable
            ));

            let non_callable_descriptor = py
                .eval(c_str!("lambda f: [staticmethod(object())]"), None, None)
                .expect("non-callable descriptor API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &non_callable_descriptor),
                LiveOverloads::Unreadable
            ));

            let over_cap = py
                .eval(c_str!("lambda f: [lambda: None] * 65"), None, None)
                .expect("over-cap overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &over_cap),
                LiveOverloads::Unreadable
            ));
        });
    }

    #[test]
    fn api_call_failure_is_unreadable() {
        with_python_runtime(|py| {
            crate::runtime_sentinels::prime(py).expect("runtime sentinel priming");
            let fixture = module(py, "def f(): pass", "live_overloads_failure");
            let function = fixture.getattr("f").expect("function");
            let api_error = py
                .eval(
                    c_str!("lambda f: (_ for _ in ()).throw(RuntimeError())"),
                    None,
                    None,
                )
                .expect("failing overloads API fixture must compile");
            assert!(matches!(
                inspect_with_api(&function, &api_error),
                LiveOverloads::Unreadable
            ));
        });
    }

    #[test]
    fn optional_typing_extensions_suppresses_only_exact_absence() {
        with_python_runtime(|py| {
            let exact = PyModuleNotFoundError::new_err("typing_extensions is absent");
            exact
                .value(py)
                .setattr("name", "typing_extensions")
                .expect("set missing module name");
            assert!(crate::runtime_sentinels::is_exact_missing_module(
                py,
                &exact,
                "typing_extensions",
            ));

            let dependency = PyModuleNotFoundError::new_err("nested dependency is absent");
            dependency
                .value(py)
                .setattr("name", "missing_dependency")
                .expect("set nested missing module name");
            assert!(
                !crate::runtime_sentinels::is_exact_missing_module(
                    py,
                    &dependency,
                    "typing_extensions",
                ),
                "a missing nested dependency must remain unreadable",
            );

            let malformed = PyModuleNotFoundError::new_err("missing module name");
            malformed
                .value(py)
                .setattr("name", py.None())
                .expect("set malformed missing module name");
            assert!(
                !crate::runtime_sentinels::is_exact_missing_module(
                    py,
                    &malformed,
                    "typing_extensions",
                ),
                "a non-string module name must remain unreadable",
            );

            let fixture = module(
                py,
                "class BrokenMissingModule(ModuleNotFoundError):\n    @property\n    def name(self):\n        raise RuntimeError('module name lookup failed')\ndef raise_broken_missing_module():\n    raise BrokenMissingModule('broken missing module')\n",
                "live_overloads_broken_missing_module",
            );
            let name_raising = fixture
                .getattr("raise_broken_missing_module")
                .expect("name-raising exception factory")
                .call0()
                .expect_err("factory raises a name-raising missing-module error");
            assert!(
                !crate::runtime_sentinels::is_exact_missing_module(
                    py,
                    &name_raising,
                    "typing_extensions",
                ),
                "a failing module name lookup must remain unreadable",
            );

            let runtime = pyo3::exceptions::PyRuntimeError::new_err("broken import hook");
            assert!(
                !crate::runtime_sentinels::is_exact_missing_module(
                    py,
                    &runtime,
                    "typing_extensions",
                ),
                "unexpected import failures must remain unreadable",
            );
        });
    }
}
