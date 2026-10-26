use super::annotations::rewrite_numpy_annotation_tokens;
use super::*;
use crate::Config;
use crate::annotation::{AnnotationFacts, AnnotationForm, AnnotationObservation, ParseFacts};
use crate::syntax::{FunctionImplementation, ImportMode, ImportModeView};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyType};

#[test]
fn overload_inspection_preserves_deferred_strings_without_extra_evaluator_calls() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        py.run(
            pyo3::ffi::c_str!(
                r#"from __future__ import annotations
import typing
try:
    provider = typing.get_overloads
    overload = typing.overload
except AttributeError:
    try:
        import typing_extensions as typing_provider
        provider = typing_provider.get_overloads
        overload = typing_provider.overload
    except ImportError:
        provider = None
        overload = typing.overload
evaluations = []
def evaluate():
    evaluations.append('called')
    return int
@overload
def choose(value: NeverDefined) -> AlsoNeverDefined: ...
@overload
def choose(value: evaluate()) -> str: ...
def choose(value):
    return value
def unresolved(value: NeverDefined) -> AlsoNeverDefined: ...
"#
            ),
            Some(&globals),
            Some(&globals),
        )
        .unwrap();

        let callable = globals.get_item("choose").unwrap().unwrap();
        let provider_available = !globals.get_item("provider").unwrap().unwrap().is_none();
        let unresolved = globals.get_item("unresolved").unwrap().unwrap();
        let inspect = crate::runtime_sentinels::inspect_module(py).unwrap();
        let unresolved_signature = Function::inspect_signature(&inspect, &unresolved).unwrap();
        let unresolved_parameters = unresolved_signature
            .getattr(pyo3::intern!(py, "parameters"))
            .unwrap();
        let unresolved_value = unresolved_parameters
            .get_item("value")
            .unwrap()
            .getattr(pyo3::intern!(py, "annotation"))
            .unwrap();
        assert!(
            unresolved_value
                .str()
                .unwrap()
                .to_string_lossy()
                .contains("NeverDefined")
        );
        assert!(
            unresolved_signature
                .getattr(pyo3::intern!(py, "return_annotation"))
                .unwrap()
                .str()
                .unwrap()
                .to_string_lossy()
                .contains("AlsoNeverDefined")
        );
        let mut facts = AnnotationFacts::default();
        facts.set_overload_normalization(true);
        let mut diagnostics = Vec::new();
        Function::parse(
            &Config::default(),
            &callable,
            Path::from_py("deferred_overload.choose"),
            FunctionType::Function,
            &mut diagnostics,
            &mut facts,
        )
        .unwrap();
        let evaluations = globals.get_item("evaluations").unwrap().unwrap();
        assert_eq!(
            evaluations.len().unwrap(),
            0,
            "future-annotation strings must not invoke this fixture's value expression"
        );
        if provider_available {
            let group = facts
                .overload_emission_groups()
                .first()
                .expect("provider-backed overload group is retained");
            let first = &group.signatures[0].observations;
            assert!(matches!(
                &first.parameters[0].annotation,
                AnnotationObservation::Declared {
                    form: AnnotationForm::Text,
                    spelling: Some(spelling),
                    ..
                } if spelling == "NeverDefined"
            ));
            assert!(matches!(
                &first.return_annotation,
                AnnotationObservation::Declared {
                    form: AnnotationForm::Text,
                    spelling: Some(spelling),
                    ..
                } if spelling == "AlsoNeverDefined"
            ));
        } else {
            assert!(
                facts.overload_emission_groups().is_empty(),
                "without a provider, no overload group is inferred"
            );
        }
    });
}

#[test]
fn overload_string_inspection_uses_only_the_public_string_format() {
    Python::initialize();
    Python::attach(|py| {
        if py.version_info() < (3, 14) {
            return;
        }
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        py.run(
            pyo3::ffi::c_str!(
                r#"import annotationlib
import typing
events = []
def annotate(format):
    events.append(format)
    if format is not annotationlib.Format.STRING:
        raise AssertionError('only STRING inspection is permitted')
    return {'value': 'NeverDefined', 'return': 'AlsoNeverDefined'}
from typing import overload
@overload
def choose(value): ...
def choose(value):
    return value
declaration = typing.get_overloads(choose)[0]
declaration.__annotate__ = annotate
"#
            ),
            Some(&globals),
            Some(&globals),
        )
        .unwrap();

        let callable = globals.get_item("choose").unwrap().unwrap();
        let declaration = globals.get_item("declaration").unwrap().unwrap();
        let events = globals.get_item("events").unwrap().unwrap();
        let inspect = crate::runtime_sentinels::inspect_module(py).unwrap();
        let baseline = Function::inspect_signature(&inspect, &declaration).unwrap();
        assert!(
            baseline
                .getattr(pyo3::intern!(py, "parameters"))
                .unwrap()
                .get_item("value")
                .unwrap()
                .getattr(pyo3::intern!(py, "annotation"))
                .unwrap()
                .str()
                .unwrap()
                .to_string_lossy()
                .contains("NeverDefined")
        );
        let string_format = Function::annotationlib_string_format(py).unwrap();
        assert_eq!(events.len().unwrap(), 1);
        assert!(events.get_item(0).unwrap().is(&string_format));
        events.call_method0(pyo3::intern!(py, "clear")).unwrap();

        let mut facts = AnnotationFacts::default();
        facts.set_overload_normalization(true);
        let mut diagnostics = Vec::new();
        Function::parse(
            &Config::default(),
            &callable,
            Path::from_py("deferred_overload.choose"),
            FunctionType::Function,
            &mut diagnostics,
            &mut facts,
        )
        .unwrap();
        assert_eq!(events.len().unwrap(), 1);
        assert!(events.get_item(0).unwrap().is(&string_format));
    });
}

#[test]
fn numpy_alias_rewrite_respects_identifier_boundaries_and_string_literals() {
    let aliases = vec!["np".to_owned()];
    let members = ["ndarray", "dtype", "float32"];
    assert_eq!(
        rewrite_numpy_annotation_tokens(
            "mynp.ndarray + np.ndarray[tuple[int, int], np.dtype[np.float32]] + Literal['np.ndarray']",
            &aliases,
            &members,
        ),
        Some(
            "mynp.ndarray + numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]] + Literal['np.ndarray']"
            .to_owned()
        )
    );
    assert_eq!(
        rewrite_numpy_annotation_tokens("Literal['\\é np.ndarray']", &aliases, &members),
        None
    );
}

#[test]
fn skipped_function_decisions_are_discarded() {
    let mut function = Function {
        name: Path::from_py("decision_skipped.Example.unknown"),
        typ: FunctionType::Method {
            class_path: Path::from_py("decision_skipped.Example"),
            typ: MethodType::Unknown,
        },
        parameters: Vec::new(),
        return_annotation: Type::PyAny,
        docstring: None,
    };
    let mode = ImportMode::Static(std::iter::once(Path::from_py("decision_skipped")).collect());
    let mode_view = ImportModeView::from(&mode);
    for name in [
        "decision_skipped.Example.unknown",
        "decision_skipped.Example.☃",
    ] {
        function.name = Path::from_py(name);
        let generated = function
            .generate(
                &Config::default(),
                &mut super::super::naming::NameAllocator::default(),
                &super::super::LocalTypes::default(),
                &mut Vec::new(),
                &mode_view,
                FunctionGenerationPolicy {
                    call_builders: false,
                    explicit_none: false,
                    observations: None,
                    signature_ordinal: None,
                    rust_name_override: None,
                    async_return_handle: false,
                },
            )
            .unwrap();
        match generated {
            FunctionImplementation::Function(tokens, signatures) => {
                assert!(tokens.is_empty());
                assert!(signatures.is_empty());
            }
            FunctionImplementation::Method(method) => {
                assert!(method.trait_fn.is_empty());
                assert!(method.impl_fn.is_empty());
                assert!(method.signatures.is_empty());
                assert!(method.forwarders.is_empty());
            }
        }
    }
}

/// Build a plain positional-or-keyword parameter from its Python spelling.
fn py_param(name: &str) -> Parameter {
    Parameter {
        name: Ident::from_py(name),
        kind: ParameterKind::PositionalOrKeyword,
        annotation: Type::Unknown,
        has_default: false,
    }
}

#[test]
fn partialmethod_source_supports_legacy_and_dunder_metadata() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        py.run(
            pyo3::ffi::c_str!(
                "import functools\n\
                     exec('async def target():\\n    pass')\n\
                     legacy_helper = lambda: None\n\
                     legacy_helper._partialmethod = functools.partialmethod(target)\n\
                     dunder_helper = lambda: None\n\
                     dunder_helper.__partialmethod__ = functools.partialmethod(target)\n\
                     partialmethod = type(\n\
                         'partialmethod', (), {'__module__': 'functools'}\n\
                     )\n\
                     spoof_metadata = partialmethod()\n\
                     spoof_metadata.func = target\n\
                     fallback_helper = lambda: None\n\
                     fallback_helper.__partialmethod__ = spoof_metadata\n\
                     fallback_helper._partialmethod = functools.partialmethod(target)\n\
                     spoof_helper = lambda: None\n\
                     spoof_helper.__partialmethod__ = spoof_metadata\n"
            ),
            Some(&globals),
            None,
        )
        .unwrap();

        let target = globals.get_item("target").unwrap().unwrap();
        let inspect = py.import(pyo3::intern!(py, "inspect")).unwrap();
        for helper_name in ["legacy_helper", "dunder_helper", "fallback_helper"] {
            let helper = globals.get_item(helper_name).unwrap().unwrap();
            let source = Function::partialmethod_source(&helper)
                .unwrap_or_else(|| panic!("{helper_name} source was not found"));
            assert!(source.is(&target), "{helper_name} chose the wrong source");

            let chain = Function::signature_annotation_chain(
                &inspect,
                &helper,
                CallableObjectProjection::Disabled,
            );
            assert!(
                chain
                    .as_deref()
                    .and_then(|chain| chain.last())
                    .is_some_and(|source| source.is(&target)),
                "{helper_name} annotation chain did not reach its source"
            );
            assert!(
                Function::signature_returns_async_handle(&inspect, &helper).unwrap(),
                "{helper_name} async traversal did not reach its source"
            );
        }

        let spoof_helper = globals.get_item("spoof_helper").unwrap().unwrap();
        assert!(
            Function::partialmethod_source(&spoof_helper).is_none(),
            "writable type name/module metadata must not impersonate functools.partialmethod",
        );
        assert!(
            !Function::signature_returns_async_handle(&inspect, &spoof_helper).unwrap(),
            "spoofed partialmethod metadata must not affect async classification",
        );
    });
}

#[test]
fn functools_partial_source_requires_exact_type_identity() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        py.run(
            pyo3::ffi::c_str!(
                "import functools\n\
                     target = lambda: None\n\
                     exact = functools.partial(target)\n\
                     partial = type('partial', (), {'__module__': 'functools'})\n\
                     spoof = partial()\n\
                     spoof.func = target\n"
            ),
            Some(&globals),
            None,
        )
        .unwrap();

        let target = globals.get_item("target").unwrap().unwrap();
        let exact = globals.get_item("exact").unwrap().unwrap();
        let spoof = globals.get_item("spoof").unwrap().unwrap();
        assert!(
            Function::functools_partial_source(&exact).is_some_and(|source| source.is(&target)),
            "an exact functools.partial must expose its callable source",
        );
        assert!(
            Function::functools_partial_source(&spoof).is_none(),
            "writable type name/module metadata must not impersonate functools.partial",
        );
    });
}

#[test]
fn bound_method_and_globals_metadata_require_exact_runtime_objects() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        let source = std::ffi::CString::new(indoc::indoc! {r#"
                async def async_target(*args):
                    return 1

                def sync_target(self=None):
                    return 1

                class Owner:
                    method = sync_target

                bound = Owner().method
                sync_target.__func__ = async_target
                sync_target.__self__ = Owner()

                class SpoofCallable:
                    __func__ = async_target
                    __self__ = Owner()
                    __globals__ = {"int": object()}

                    def __call__(self):
                        return 1

                spoof_callable = SpoofCallable()
            "#})
        .unwrap();
        py.run(&source, Some(&globals), None).unwrap();
        let inspect = py.import(pyo3::intern!(py, "inspect")).unwrap();
        let sync_target = globals.get_item("sync_target").unwrap().unwrap();
        let bound = globals.get_item("bound").unwrap().unwrap();
        let spoof_callable = globals.get_item("spoof_callable").unwrap().unwrap();

        assert!(
            Function::exact_bound_method_function(&bound)
                .is_some_and(|function| function.as_any().is(&sync_target)),
            "a genuine Python bound method must expose its exact function",
        );
        assert!(
            Function::exact_bound_method_function(&sync_target).is_none(),
            "writable __func__/__self__ attributes must not turn a plain function into a method",
        );
        assert!(
            !Function::signature_returns_async_handle(&inspect, &sync_target).unwrap(),
            "a spoofed async __func__ must not suppress a synchronous callable",
        );
        assert!(
            Function::callable_globals(&bound).is_some(),
            "a genuine bound method must retain its defining globals",
        );
        assert!(
            Function::callable_globals(&spoof_callable).is_none(),
            "writable __globals__/__func__ attributes on a callable object are untrusted",
        );
    });
}

#[test]
fn callable_projection_fixture_waits_for_runtime_restoration() {
    use std::sync::mpsc;
    use std::time::Duration;

    Python::initialize();
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let (worker, observation) = Python::attach(|py| {
        let permit = crate::io_utils::acquire_python_runtime(py)
            .expect("Python runtime permit should be available");
        let inspect = py
            .import(pyo3::intern!(py, "inspect"))
            .expect("inspect module should import");
        let original = inspect
            .getattr("iscoroutine")
            .expect("inspect.iscoroutine should exist before the fixture");
        inspect
            .delattr("iscoroutine")
            .expect("remove inspect.iscoroutine while the worker waits");
        let worker = std::thread::spawn(move || {
            started_tx
                .send(())
                .expect("fixture start receiver should remain available");
            callable_projection_binds_descriptors_like_runtime_special_lookup();
            // The timeout path may already have dropped the completion receiver.
            let _ = finished_tx.send(());
        });
        let observation = py.detach(move || {
            let started = started_rx.recv_timeout(Duration::from_secs(5));
            let finished = finished_rx.recv_timeout(Duration::from_millis(250));
            (started, finished)
        });
        // Restore the Python attribute and release the runtime permit before
        // joining, so a worker panic cannot leave shared state modified.
        inspect
            .setattr("iscoroutine", original)
            .expect("restore inspect.iscoroutine before releasing the runtime permit");
        drop(permit);
        (worker, observation)
    });
    worker
        .join()
        .expect("callable projection fixture worker must succeed after restoration");
    assert!(observation.0.is_ok(), "fixture worker must start");
    assert!(
        matches!(observation.1, Err(mpsc::RecvTimeoutError::Timeout)),
        "fixture must wait for the runtime permit before reading inspect"
    );
}

#[test]
fn callable_projection_binds_descriptors_like_runtime_special_lookup() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        let source = std::ffi::CString::new(indoc::indoc! {r#"
                import inspect

                async def async_target(self, *args):
                    return 1

                def sync_target(self, *args):
                    return 1

                class SwitchingDescriptor:
                    def __init__(self, class_target, instance_target, reported_get):
                        object.__setattr__(self, "class_target", class_target)
                        object.__setattr__(self, "instance_target", instance_target)
                        object.__setattr__(self, "reported_get", reported_get)

                    def __getattribute__(self, name):
                        if name == "__get__":
                            return object.__getattribute__(self, "reported_get")
                        return object.__getattribute__(self, name)

                    def __get__(self, instance, owner):
                        target = object.__getattribute__(
                            self,
                            "class_target" if instance is None else "instance_target",
                        )
                        if instance is None:
                            return target
                        return target.__get__(instance, owner)

                class RuntimeAsync:
                    __call__ = SwitchingDescriptor(sync_target, async_target, sync_target)

                class RuntimeSync:
                    __call__ = SwitchingDescriptor(async_target, sync_target, async_target)

                class RaisingDescriptor:
                    def __get__(self, instance, owner):
                        raise RuntimeError("hostile binding")

                class Broken:
                    __call__ = RaisingDescriptor()

                runtime_async = RuntimeAsync()
                runtime_sync = RuntimeSync()
                broken = Broken()
                async_result = runtime_async()
                runtime_async_is_coroutine = inspect.iscoroutine(async_result)
                async_result.close()
                runtime_sync_result = runtime_sync()
            "#})
        .unwrap();
        py.run(&source, Some(&globals), None).unwrap();
        let inspect = py.import(pyo3::intern!(py, "inspect")).unwrap();
        let runtime_async = globals.get_item("runtime_async").unwrap().unwrap();
        let runtime_sync = globals.get_item("runtime_sync").unwrap().unwrap();
        let broken = globals.get_item("broken").unwrap().unwrap();

        assert!(
            Function::property_accessor_returns_async_handle(&inspect, &runtime_async).unwrap(),
            "instance-bound async descriptor target must classify async",
        );
        assert!(
            !Function::property_accessor_returns_async_handle(&inspect, &runtime_sync).unwrap(),
            "class-view async descriptor target must not override the runtime sync target",
        );
        assert!(
            Function::property_accessor_returns_async_handle(&inspect, &broken).unwrap(),
            "raising descriptor binding must fail conservative instead of aborting generation",
        );
        assert!(
            globals
                .get_item("runtime_async_is_coroutine")
                .unwrap()
                .unwrap()
                .is_truthy()
                .unwrap(),
            "runtime descriptor control must actually return a coroutine",
        );
        assert_eq!(
            globals
                .get_item("runtime_sync_result")
                .unwrap()
                .unwrap()
                .extract::<i64>()
                .unwrap(),
            1,
        );
    });
}

#[test]
fn transparent_wrappers_project_async_callable_objects_and_cap_fresh_chains() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        let source = std::ffi::CString::new(indoc::indoc! {"
                import functools

                class AsyncCallable:
                    async def __call__(self, value: int = 1) -> int:
                        return value

                async_callable = AsyncCallable()
                exact_partial = functools.partial(async_callable, 2)

                def proxy(*args, **kwargs):
                    return async_callable(*args, **kwargs)

                proxy.__wrapped__ = async_callable

                class Holder:
                    method = functools.partialmethod(async_callable, 3)

                unbound_partialmethod = Holder.method
                bound_partialmethod = Holder().method

                class Endless:
                    @property
                    def __wrapped__(self):
                        return Endless()

                endless = Endless()
            "})
        .unwrap();
        py.run(&source, Some(&globals), None).unwrap();
        let inspect = py.import(pyo3::intern!(py, "inspect")).unwrap();

        for name in [
            "exact_partial",
            "proxy",
            "unbound_partialmethod",
            "bound_partialmethod",
        ] {
            let callable = globals.get_item(name).unwrap().unwrap();
            assert!(
                Function::signature_returns_async_handle(&inspect, &callable).unwrap(),
                "{name} did not project its transparent async callable-object source",
            );
        }
        let async_callable = globals.get_item("async_callable").unwrap().unwrap();
        assert!(
            !Function::signature_returns_async_handle(&inspect, &async_callable).unwrap(),
            "an arbitrary module-level callable object is not a transparent wrapper root",
        );

        let exact_partial = globals.get_item("exact_partial").unwrap().unwrap();
        let chain = Function::signature_annotation_chain(
            &inspect,
            &exact_partial,
            CallableObjectProjection::Disabled,
        )
        .unwrap();
        assert!(
            Function::signature_annotation_globals(&chain).is_some(),
            "partial callable-object annotations must reach the type-owned call globals",
        );

        let endless = globals.get_item("endless").unwrap().unwrap();
        assert!(
            Function::signature_annotation_chain(
                &inspect,
                &endless,
                CallableObjectProjection::Disabled,
            )
            .is_none(),
            "fresh dynamic wrapper chains must stop at the shared traversal cap",
        );
        let mut diagnostics = Vec::new();
        let annotation = PyString::new(py, "int").into_any();
        assert_eq!(
            Function::parse_signature_annotation_or_unknown(
                annotation,
                None,
                &mut diagnostics,
                &Path::from_py("mod.endless"),
                "Endless return annotation".to_owned(),
                &mut ParseFacts::default(),
                false,
            ),
            Type::Unknown,
        );
        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| {
                    diagnostic.code.as_str() == "signature_annotation_source_untrusted"
                })
                .count(),
            1,
        );
    });
}

/// Two parameters that differ only by Unicode normalization bind the same `p_`
/// identifier to rustc (which canonicalizes to NFC), so the later one must be
/// renamed -- while keeping its real Python keyword reachable via `as_py()`.
#[test]
fn nfc_parameter_binding_collision_is_renamed() {
    let mut parameters = vec![py_param("\u{e9}"), py_param("e\u{301}")];
    let mut typ = FunctionType::Function;
    let mut diagnostics = Vec::new();

    let first_rs = parameters[0].name.as_rs().to_owned();
    let second_rs = parameters[1].name.as_rs().to_owned();

    let _ = Function::finalize_parameters(
        &mut parameters,
        &mut typ,
        &Path::from_py("pkg.run"),
        &mut diagnostics,
    );

    // The FIRST occurrence always keeps its binding; only later members of a
    // collision are renamed. This pins the rename to signature order.
    assert_eq!(
        parameters[0].name.as_rs(),
        first_rs,
        "the first NFC-colliding parameter must keep its Rust binding",
    );
    assert_eq!(
        parameters[1].name.as_rs(),
        format!("{second_rs}_"),
        "only the later NFC-colliding parameter gets a renamed Rust binding",
    );
    // Only the Rust-side spelling changed: both keyword names are intact.
    assert_eq!(
        parameters[0].name.as_py(),
        "\u{e9}",
        "the first parameter must keep its Python keyword spelling",
    );
    assert_eq!(
        parameters[1].name.as_py(),
        "e\u{301}",
        "renaming the Rust binding must preserve the second Python keyword spelling",
    );
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].code.as_str(),
        "function_parameter_binding_collision"
    );
}

/// Byte-neutrality guard: `canonical_rust_name` is the identity on ASCII, so an
/// ASCII-only signature -- every real target -- must round-trip through
/// `finalize_parameters` with exactly the names (and the zero diagnostics) it
/// produced before the collision pass existed, including the `r#`-escaped keyword
/// spellings and the synthetic `_arg{N}` allocation the pass runs after.
#[test]
fn ascii_parameters_are_untouched_by_binding_collision_pass() {
    let mut parameters = ["value", "self", "type", "_", "_arg0"]
        .into_iter()
        .map(py_param)
        .collect::<Vec<_>>();
    // A static method keeps every parameter: no receiver strip, no `self` rewrite.
    let mut typ = FunctionType::Method {
        class_path: Path::from_py("pkg.Cls"),
        typ: MethodType::StaticMethod,
    };
    let mut diagnostics = Vec::new();

    let _ = Function::finalize_parameters(
        &mut parameters,
        &mut typ,
        &Path::from_py("pkg.Cls.run"),
        &mut diagnostics,
    );

    assert_eq!(
        parameters
            .iter()
            .map(|param| param.name.as_rs())
            .collect::<Vec<_>>(),
        ["value", "r#self", "r#type", "_arg3", "_arg0"]
    );
    assert_eq!(
        parameters
            .iter()
            .map(|param| param.name.as_py())
            .collect::<Vec<_>>(),
        ["value", "self", "type", "_", "_arg0"]
    );
    assert!(diagnostics.is_empty(), "unexpected: {diagnostics:?}");
}

#[test]
fn postponed_builtin_shadow_rewrite_uses_exact_globals_bindings() {
    Python::initialize();
    Python::attach(|py| {
        let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
        let globals = PyDict::new(py);
        globals.set_item("__name__", "fixture").unwrap();

        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "int", &globals).unwrap(),
            None,
            "an absent local binding must preserve the builtin annotation"
        );

        globals
            .set_item("int", PyType::new::<pyo3::types::PyInt>(py))
            .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "int", &globals).unwrap(),
            None,
            "an exact builtin binding must remain builtin"
        );

        // Any other class object bound under `int` shadows the builtin. The live
        // integration test below supplies a real module-defined `class int`.
        globals
            .set_item("int", PyType::new::<PyString>(py))
            .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(
                py,
                "dict[str, list[int]] | None",
                &globals,
            )
            .unwrap()
            .as_deref(),
            Some("dict[str, list[str]] | None"),
            "an alias to an exact builtin type must use that type's canonical spelling"
        );
        globals
            .set_item("List", PyType::new::<pyo3::types::PyList>(py))
            .unwrap();
        globals
            .set_item("int", PyType::new::<pyo3::types::PyInt>(py))
            .unwrap();
        globals
            .set_item("Sequence", PyType::new::<pyo3::types::PyList>(py))
            .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(
                py,
                "List[int] | Sequence[str]",
                &globals,
            )
            .unwrap()
            .as_deref(),
            Some("list[int] | list[str]"),
            "capitalized and protocol aliases to a builtin must retain builtin semantics"
        );

        py.run(
            pyo3::ffi::c_str!("class int:\n    pass"),
            Some(&globals),
            None,
        )
        .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "list[int]", &globals)
                .unwrap()
                .as_deref(),
            Some("list[fixture.int]"),
            "a genuine local class must use the module-qualified binding"
        );
        py.run(
            pyo3::ffi::c_str!("class Annotated:\n    pass\nAnnotated.__module__ = 'typing'"),
            Some(&globals),
            None,
        )
        .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(
                py,
                "Annotated[int, 'metadata']",
                &globals,
            )
            .unwrap()
            .as_deref(),
            Some("fixture.Annotated[fixture.int, 'metadata']"),
            "writable type metadata must not impersonate the genuine typing export"
        );
        if let Ok(typing) = py.import(pyo3::intern!(py, "typing")) {
            if let Ok(list) = typing.getattr(pyo3::intern!(py, "List")) {
                globals.set_item("List", list).unwrap();
                assert_eq!(
                    Function::rewrite_shadowed_builtin_annotation(py, "List[int]", &globals,)
                        .unwrap()
                        .as_deref(),
                    Some("typing.List[fixture.int]"),
                    "a genuine non-type typing export must retain typing semantics"
                );
            }
            if let Ok(annotated) = typing.getattr(pyo3::intern!(py, "Annotated")) {
                globals.set_item("Annotated", annotated).unwrap();
                assert_eq!(
                    Function::rewrite_shadowed_builtin_annotation(
                        py,
                        "Annotated[int, 'metadata']",
                        &globals,
                    )
                    .unwrap()
                    .as_deref(),
                    Some("typing.Annotated[fixture.int, 'metadata']"),
                    "the genuine typing export must retain Annotated metadata semantics"
                );
            }
        }
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "builtins.int", &globals).unwrap(),
            None,
            "an explicitly qualified builtin must not resolve through globals"
        );
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "'int'", &globals)
                .unwrap()
                .as_deref(),
            Some("'fixture.int'"),
            "an explicitly quoted forward reference must resolve too"
        );
        globals
            .set_item("ForwardRef", PyType::new::<PyString>(py))
            .unwrap();
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "ForwardRef(\"User\")", &globals,)
                .unwrap(),
            None,
            "typing wrapper syntax must not be mistaken for a shadowable type name"
        );
        assert_eq!(
            Function::rewrite_shadowed_builtin_annotation(py, "πint", &globals).unwrap(),
            None,
            "an ASCII builtin suffix inside a Unicode identifier is not a separate token"
        );
    });
}
