//! Live signature inspection and callable projection: `inspect.signature`, partial and
//! bound-method sources, annotation scopes, and async-handle detection.

use super::{
    CallableObjectProjection, Function, FunctionType, MethodType, Parameter, ParameterKind,
};
use crate::planning::Type;
use crate::syntax::{AttributeVariant, Ident, Path};
use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFunction, PyModule, PyTuple, PyType};

impl Function {
    /// Inspect a callable with Python 3.14+ deferred annotations in public STRING format.
    ///
    /// PEP 649 makes `inspect.signature`'s default VALUE format execute annotation
    /// expressions. STRING preserves the exact callable shape and gives our parser textual
    /// annotations without evaluating the captured strings. The public API may still execute
    /// annotation metadata while producing those strings, so STRING is not a no-evaluation
    /// guarantee.
    pub(crate) fn inspect_signature<'py>(
        _inspect: &Bound<'py, PyModule>,
        callable: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = callable.py();
        if py.version_info() >= (3, 14) {
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                pyo3::intern!(py, "annotation_format"),
                Self::annotationlib_string_format(py)?,
            )?;
            crate::runtime_sentinels::inspect_signature(py)?.call((callable,), Some(&kwargs))
        } else {
            crate::runtime_sentinels::inspect_signature(py)?.call1((callable,))
        }
    }

    pub(crate) fn annotationlib_string_format(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        crate::runtime_sentinels::attr(
            py,
            crate::runtime_sentinels::StdlibModule::Annotationlib,
            "Format",
        )?
        .getattr(pyo3::intern!(py, "STRING"))
    }

    /// Infer an unresolved live method from its raw class descriptor.
    ///
    /// This deliberately runs before `inspect.signature`: many portable C descriptors
    /// (`dict.update`, `str.maketrans`, ...) have no inspectable signature, but their
    /// descriptor kind remains authoritative.
    #[must_use]
    pub(super) fn infer_live_method_type(
        py: Python<'_>,
        _inspect: &Bound<'_, PyModule>,
        owner: &Bound<'_, PyType>,
        function: &Bound<'_, PyAny>,
        name: &Path,
        function_type: &mut FunctionType,
    ) -> bool {
        let class_path = match &*function_type {
            FunctionType::Method {
                class_path,
                typ: MethodType::Unknown,
            } => class_path.clone(),
            _ => return false,
        };

        // The class acquisition path already holds the exact Python class object. Inspect
        // its raw descriptor without resolving any class-path prefix as a module; this
        // works for nested classes, inherited descriptors, and C-level descriptors.
        let Some(raw) = crate::runtime_sentinels::inspect_getattr_static(py)
            .ok()
            .and_then(|getattr_static| getattr_static.call1((owner, name.name().as_py())).ok())
        else {
            return false;
        };

        // Infer from actual class-access binding rather than mutable descriptor spellings
        // or subclass checks. Ordinary instance descriptors are returned unchanged.
        let method_type = if raw.is(function) {
            MethodType::InstanceMethod
        } else if function
            .getattr(pyo3::intern!(py, "__self__"))
            .is_ok_and(|bound_self| bound_self.is(owner.as_any()))
        {
            MethodType::ClassMethod
        } else {
            MethodType::StaticMethod
        };
        let inferred_instance_method = method_type == MethodType::InstanceMethod;
        *function_type = FunctionType::Method {
            class_path,
            typ: method_type,
        };
        inferred_instance_method
    }

    #[must_use]
    pub(super) fn variadic_fallback_parameters() -> Vec<Parameter> {
        vec![
            Parameter {
                name: Ident::from_rs("args"),
                kind: ParameterKind::VarPositional,
                annotation: Type::PyTuple(vec![Type::Unknown]),
                has_default: false,
            },
            Parameter {
                name: Ident::from_rs("kwargs"),
                kind: ParameterKind::VarKeyword,
                annotation: Type::Optional(Box::new(Type::PyDict {
                    key_type: Box::new(Type::Unknown),
                    value_type: Box::new(Type::Unknown),
                })),
                has_default: false,
            },
        ]
    }

    #[must_use]
    pub(crate) fn exact_bound_method_function<'py>(
        callable: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyFunction>> {
        let py = callable.py();
        let function = callable
            .getattr(pyo3::intern!(py, "__func__"))
            .ok()?
            .cast_into::<PyFunction>()
            .ok()?;
        let bound_self = callable.getattr(pyo3::intern!(py, "__self__")).ok()?;
        let owner = bound_self
            .clone()
            .cast_into::<PyType>()
            .unwrap_or_else(|_| bound_self.get_type());
        let canonical_method = function
            .call_method1(pyo3::intern!(py, "__get__"), (&bound_self, &owner))
            .ok()?;
        callable
            .get_type()
            .as_any()
            .is(canonical_method.get_type().as_any())
            .then_some(function)
    }

    /// Obtain the exact globals dictionary for a Python function or bound method.
    ///
    /// Both `__globals__` and `__func__` are writable names on arbitrary callable
    /// objects. Only an exact Python function, or the exact Python function owned by
    /// a genuine bound method, may authorize a globals dictionary for postponed
    /// annotation resolution.
    #[must_use]
    pub(crate) fn callable_globals<'py>(
        function: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyDict>> {
        let py = function.py();
        let function = function
            .clone()
            .cast_into::<PyFunction>()
            .ok()
            .or_else(|| Self::exact_bound_method_function(function))?;
        function
            .getattr(pyo3::intern!(py, "__globals__"))
            .ok()
            .and_then(|globals| globals.cast_into::<PyDict>().ok())
    }

    /// Resolve the function wrapped by `CPython`'s unbound `partialmethod` helper.
    ///
    /// Python 3.14 exposes the descriptor as `__partialmethod__`; older supported
    /// versions use the private `_partialmethod` spelling. Both objects expose the
    /// annotation and async source through their `func` attribute.
    #[must_use]
    pub(super) fn partialmethod_source<'py>(
        callable: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyAny>> {
        let py = callable.py();
        let exact_source = |metadata_name: &str| {
            let metadata = callable.getattr(metadata_name).ok()?;
            if !AttributeVariant::is_exact_functools_partialmethod(py, &metadata).ok()? {
                return None;
            }
            metadata.getattr(pyo3::intern!(py, "func")).ok()
        };
        exact_source("__partialmethod__").or_else(|| exact_source("_partialmethod"))
    }

    /// Source callable of an exact `functools.partial`.
    ///
    /// Keep the type-identity check shared between signature-global and async-kind
    /// traversal. In particular, Python 3.8 recognizes a partial of a plain coroutine
    /// function but not a partial of a bound coroutine classmethod; following `.func`
    /// supplies the portable classification without treating arbitrary callable objects
    /// with a user-defined `func` attribute as transparent wrappers.
    #[must_use]
    pub(super) fn functools_partial_source<'py>(
        callable: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyAny>> {
        let py = callable.py();
        AttributeVariant::is_exact_functools_partial(py, callable)
            .ok()?
            .then(|| callable.getattr(pyo3::intern!(py, "func")).ok())
            .flatten()
    }

    #[must_use]
    fn is_exact_python_function(callable: &Bound<'_, PyAny>) -> bool {
        use pyo3::PyTypeInfo;

        callable
            .get_type()
            .as_any()
            .is(PyFunction::type_object(callable.py()).as_any())
    }

    /// Invoke immutable builtin `type.__getattribute__`, bypassing a custom
    /// metaclass hook and any mutable spelling of `builtins.type`.
    fn canonical_type_getattribute<'py>(
        class: &Bound<'py, PyType>,
        name: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        static TYPE_GETATTRIBUTE: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();

        let py = class.py();
        let type_getattribute = TYPE_GETATTRIBUTE
            .get_or_try_init(py, || {
                PyType::new::<PyType>(py)
                    .getattr(pyo3::intern!(py, "__getattribute__"))
                    .map(Bound::unbind)
            })?
            .bind(py);
        type_getattribute.call1((class, name))
    }

    /// Find an unbound attribute exactly where Python special-method lookup does:
    /// the first raw class dictionary in the real type MRO.
    fn raw_type_mro_attribute<'py>(
        class: &Bound<'py, PyType>,
        name: &str,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let mro = Self::canonical_type_getattribute(class, "__mro__")?.cast_into::<PyTuple>()?;
        for base in mro.iter() {
            let base = base.cast_into::<PyType>()?;
            let dictionary = Self::canonical_type_getattribute(&base, "__dict__")?;
            if dictionary.contains(name)? {
                return dictionary.get_item(name).map(Some);
            }
        }
        Ok(None)
    }

    /// Whether ordinary instance metadata reads are stable under the held GIL.
    ///
    /// A custom `__getattribute__` or `__getattr__` can return a different
    /// `__wrapped__`/`__signature__` object on each access, producing a signature
    /// and globals source from different callables.
    #[must_use]
    fn has_default_instance_attribute_lookup(callable: &Bound<'_, PyAny>) -> bool {
        let py = callable.py();
        let owner = callable.get_type();
        let object_type = PyType::new::<PyAny>(py);
        let actual = Self::raw_type_mro_attribute(&owner, "__getattribute__")
            .ok()
            .flatten();
        let canonical = Self::raw_type_mro_attribute(&object_type, "__getattribute__")
            .ok()
            .flatten();
        actual
            .zip(canonical)
            .is_some_and(|(actual, canonical)| actual.is(&canonical))
            && Self::raw_type_mro_attribute(&owner, "__getattr__")
                .is_ok_and(|value| value.is_none())
    }

    /// Callable-object target whose signature provenance is stable enough to
    /// authorize postponed-annotation globals.
    #[must_use]
    fn trusted_signature_call_target<'py>(
        callable: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyAny>> {
        let py = callable.py();
        let owner = callable.get_type();
        let raw_call = Self::raw_type_mro_attribute(&owner, "__call__")
            .ok()
            .flatten()?;
        if !Self::is_exact_python_function(&raw_call) {
            return None;
        }

        if py.version_info() >= (3, 11) {
            Self::type_owned_call(callable).ok().flatten()
        } else if owner
            .get_type()
            .as_any()
            .is(PyType::new::<PyType>(py).as_any())
        {
            owner.getattr(pyo3::intern!(py, "__call__")).ok()
        } else {
            None
        }
    }

    /// Canonical instance-bound `__call__` used by Python special-method dispatch.
    ///
    /// Class access binds a custom descriptor with `instance=None`, which can return
    /// a different callable from the one used at runtime. Find the raw descriptor in
    /// the real MRO, then invoke the descriptor type's exact `__get__` with the
    /// callable instance. Looking up `__get__` through builtin `type` also bypasses a
    /// descriptor object's custom `__getattribute__`.
    fn type_owned_call<'py>(callable: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let py = callable.py();
        let owner = callable.get_type();
        let Some(raw_call) = Self::raw_type_mro_attribute(&owner, "__call__")? else {
            return Ok(None);
        };
        let descriptor_get =
            match Self::canonical_type_getattribute(&raw_call.get_type(), "__get__") {
                Ok(descriptor_get) => descriptor_get,
                Err(error) if error.is_instance_of::<PyAttributeError>(py) => {
                    return Ok(Some(raw_call));
                }
                Err(error) => return Err(error),
            };
        descriptor_get
            .call1((&raw_call, callable, &owner))
            .map(Some)
    }

    /// Follow the ordinary `__wrapped__` chain used by `inspect.signature`, stopping
    /// at a callable with an explicit `__signature__`.
    ///
    /// `functools.wraps` can place a wrapper and its copied string annotations in a
    /// different module from the wrapped function. `inspect.signature` reports the
    /// wrapped signature, so postponed annotations must use that same function's
    /// globals rather than the outer wrapper's globals.
    #[must_use]
    pub(crate) fn signature_annotation_chain<'py>(
        _inspect: &Bound<'py, PyModule>,
        function: &Bound<'py, PyAny>,
        callable_object_projection: CallableObjectProjection,
    ) -> Option<Vec<Bound<'py, PyAny>>> {
        const MAX_WRAPPER_DEPTH: usize = 256;
        let py = function.py();
        let mut current = Self::exact_bound_method_function(function)
            .map_or_else(|| function.clone(), Bound::into_any);
        let mut may_project_call = callable_object_projection == CallableObjectProjection::Enabled;
        let mut seen = std::collections::HashSet::new();
        let mut chain = Vec::new();
        for _ in 0..MAX_WRAPPER_DEPTH {
            if let Some(function) = Self::exact_bound_method_function(&current) {
                current = function.into_any();
            }
            if !seen.insert((current.as_ptr(), may_project_call)) {
                return None;
            }
            chain.push(current.clone());

            let stable_wrapper_metadata = Self::is_exact_python_function(&current)
                || AttributeVariant::is_exact_functools_partial(py, &current).unwrap_or(false);
            if !stable_wrapper_metadata && !Self::has_default_instance_attribute_lookup(&current) {
                return None;
            }

            // A non-None explicit Signature has annotation objects but no
            // trustworthy globals provenance. Even a non-string ForwardRef (or
            // nested generic containing one) can resolve against the wrong module,
            // so all such annotations degrade. Explicit None disables only
            // `__wrapped__`; inspect then continues natural partial/callable
            // dispatch.
            let allow_wrapped = match current.getattr(pyo3::intern!(py, "__signature__")) {
                Ok(signature) if !signature.is_none() => return None,
                Ok(_) => false,
                Err(error) if error.is_instance_of::<PyAttributeError>(py) => true,
                Err(_) => return None,
            };
            if allow_wrapped {
                if let Ok(wrapped) = current.getattr(pyo3::intern!(py, "__wrapped__")) {
                    if !stable_wrapper_metadata {
                        return None;
                    }
                    current = wrapped;
                    may_project_call = true;
                    continue;
                }
            }

            // `inspect.signature` exposes the wrapped callable's annotations for an
            // unbound `functools.partialmethod` helper, but CPython stores that source
            // on partialmethod metadata rather than `__wrapped__`.
            if let Some(func) = Self::partialmethod_source(&current) {
                if !stable_wrapper_metadata {
                    return None;
                }
                current = func;
                may_project_call = true;
                continue;
            }

            // Exact `functools.partial` objects likewise expose their `.func`
            // signature. Match the same exact runtime metadata used by attribute
            // classification rather than following an arbitrary callable's `func`
            // attribute.
            if let Some(func) = Self::functools_partial_source(&current) {
                current = func;
                may_project_call = true;
                continue;
            }

            if may_project_call
                && !crate::runtime_sentinels::inspect_isroutine(py)
                    .and_then(|isroutine| isroutine.call1((&current,)))
                    .and_then(|result| result.is_truthy())
                    .unwrap_or(true)
            {
                if let Some(type_call) = Self::trusted_signature_call_target(&current) {
                    current = type_call;
                    may_project_call = true;
                    continue;
                }
                return None;
            }

            return Some(chain);
        }

        // A dynamic `__wrapped__` can manufacture a fresh object forever. With
        // no trustworthy terminal callable, expose no globals rather than resolve
        // annotations in an arbitrary intermediate namespace.
        None
    }

    /// Globals used by the terminal callable whose signature `inspect.signature` exposes.
    #[must_use]
    pub(crate) fn signature_annotation_globals<'py>(
        signature_chain: &[Bound<'py, PyAny>],
    ) -> Option<Bound<'py, PyDict>> {
        signature_chain.last().and_then(Self::callable_globals)
    }

    #[must_use]
    pub(crate) fn signature_annotation_scope(signature_chain: &[Bound<'_, PyAny>]) -> Option<Path> {
        let globals = Self::signature_annotation_globals(signature_chain)?;
        let module_name = globals
            .get_item(pyo3::intern!(globals.py(), "__name__"))
            .ok()??
            .extract::<String>()
            .ok()?;
        Path::from_live_module(&module_name).ok()
    }

    /// Class whose trusted terminal callable declares the annotation namespace.
    /// Module callables and local functions do not produce a class owner.
    #[must_use]
    pub(crate) fn signature_annotation_owner(signature_chain: &[Bound<'_, PyAny>]) -> Option<Path> {
        let callable = signature_chain.last()?;
        let qualname = callable
            .getattr(pyo3::intern!(callable.py(), "__qualname__"))
            .ok()?
            .extract::<String>()
            .ok()?;
        if qualname.contains("<locals>") {
            return None;
        }
        let (class_name, _) = qualname.rsplit_once('.')?;
        let globals = Self::signature_annotation_globals(signature_chain)?;
        let module_name = globals
            .get_item(pyo3::intern!(globals.py(), "__name__"))
            .ok()??
            .extract::<String>()
            .ok()?;
        let module = Path::from_live_module(&module_name).ok()?;
        let class_path = Path::from_live_module(class_name).ok()?;
        Some(module.concat(&class_path))
    }

    /// Whether calling the callable, or an ordinary wrapper in its `__wrapped__`
    /// chain, returns an async handle instead of the annotated awaited/yield value.
    ///
    /// This traversal is deliberately separate from
    /// [`Self::signature_annotation_chain`]. An explicit `__signature__` stops
    /// `inspect.signature` from unwrapping annotation metadata, but it does not change
    /// what a transparent wrapper returns. Continue through `__wrapped__` here so a
    /// synchronous `functools.wraps(async_fn)` proxy cannot advertise the async
    /// function's awaited annotation as its immediate Rust return type.
    pub(crate) fn signature_returns_async_handle(
        inspect: &Bound<'_, PyModule>,
        function: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        Self::callable_graph_returns_async_handle(
            inspect,
            function,
            CallableObjectProjection::Disabled,
        )
    }

    pub(crate) fn signature_is_coroutine(
        inspect: &Bound<'_, PyModule>,
        function: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        let callable = Self::exact_bound_method_function(function)
            .map_or_else(|| function.clone(), Bound::into_any);
        inspect
            .getattr(pyo3::intern!(function.py(), "iscoroutinefunction"))?
            .call1((callable,))?
            .is_truthy()
    }

    /// Property-accessor async classification, including callable objects.
    ///
    /// `inspect.iscoroutinefunction(instance)` is false even when the special method
    /// which calling that instance dispatches (`type(instance).__call__`) is async.
    /// Project that type-owned method only for non-routine nodes in the accessor's
    /// ordinary wrapper/partial graph. Type-owned call targets can themselves be
    /// callable objects, so projection remains enabled; pointer/mode cycle detection
    /// and the shared depth cap bound recursive callable-object chains.
    pub(crate) fn property_accessor_returns_async_handle(
        inspect: &Bound<'_, PyModule>,
        accessor: &Bound<'_, PyAny>,
    ) -> PyResult<bool> {
        Self::callable_graph_returns_async_handle(
            inspect,
            accessor,
            CallableObjectProjection::Enabled,
        )
    }

    fn callable_graph_returns_async_handle(
        _inspect: &Bound<'_, PyModule>,
        function: &Bound<'_, PyAny>,
        callable_object_projection: CallableObjectProjection,
    ) -> PyResult<bool> {
        const MAX_WRAPPER_DEPTH: usize = 256;
        let py = function.py();
        let is_async_callable = |callable: &Bound<'_, PyAny>| -> PyResult<bool> {
            Ok(crate::runtime_sentinels::inspect_iscoroutinefunction(py)?
                .call1((callable,))?
                .is_truthy()?
                || crate::runtime_sentinels::inspect_isasyncgenfunction(py)?
                    .call1((callable,))?
                    .is_truthy()?)
        };

        let current = Self::exact_bound_method_function(function)
            .map_or_else(|| function.clone(), Bound::into_any);
        let mut seen = std::collections::HashSet::new();
        // Retain visited nodes while pointer identity is used as the cycle key.
        // Dynamic wrapper properties may otherwise free a node and let CPython
        // recycle its address for a distinct later node.
        let mut retained = Vec::new();
        let mut pending = vec![(
            current,
            callable_object_projection == CallableObjectProjection::Enabled,
        )];
        for _ in 0..MAX_WRAPPER_DEPTH {
            let Some((current, may_project_call)) = pending.pop() else {
                return Ok(false);
            };
            if !seen.insert((current.as_ptr(), may_project_call)) {
                continue;
            }
            retained.push(current.clone());
            if is_async_callable(&current)? {
                return Ok(true);
            }

            if let Ok(wrapped) = current.getattr(pyo3::intern!(py, "__wrapped__")) {
                pending.push((wrapped, true));
            }

            // Looking up a `functools.partialmethod` on its class can produce a
            // synchronous helper function. Its version-specific partialmethod
            // metadata retains the actual async callable.
            if let Some(func) = Self::partialmethod_source(&current) {
                pending.push((func, true));
            }

            // Python 3.8's `inspect.iscoroutinefunction` recognizes partials of plain
            // coroutine functions, but not a partial whose source is a bound coroutine
            // classmethod. Exact `functools.partial` traversal closes that version gap.
            if let Some(func) = Self::functools_partial_source(&current) {
                pending.push((func, true));
            }

            if may_project_call
                && !crate::runtime_sentinels::inspect_isroutine(py)?
                    .call1((&current,))?
                    .is_truthy()?
            {
                // Python special-method dispatch is type-owned and ignores both an
                // instance's ordinary `__call__` attribute and custom metaclass
                // `__getattribute__` reports. Function/method targets are routines and
                // therefore stop projection naturally; nested callable objects remain
                // bounded by the shared cycle/depth guards.
                match Self::type_owned_call(&current) {
                    Ok(Some(type_call)) => pending.push((type_call, true)),
                    Ok(None) => {}
                    Err(_) => {
                        // A hostile descriptor can raise while binding `__call__`.
                        // Preserve the live Python result instead of aborting the
                        // entire module or trusting an awaited annotation.
                        return Ok(true);
                    }
                }
            }
        }

        // A dynamically-produced or pathologically deep wrapper graph cannot be
        // classified soundly. Preserve the live Python object rather than risk
        // extracting it as an annotated awaited value.
        Ok(true)
    }
}
