use super::{
    AttributeVariant, Forwarder, FunctionImplementation, Ident, ImportMode, Path, TraitMethod,
};
use crate::{
    Config, Result,
    annotation::{
        AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKey,
        CallableKind, CallableObservations, ParameterBinding, ParameterObservation, ParseFacts,
        UninspectedReason,
    },
    planning::Type,
    report::DomainDiagnostic,
};
use itertools::Itertools;
use proc_macro2::TokenStream;
use pyo3::{
    PyTypeInfo,
    exceptions::PyAttributeError,
    prelude::*,
    types::{
        PyDict, PyDictMethods, PyFunction, PyModule, PyModuleMethods, PyString, PyTuple, PyType,
    },
};

const IR_FORCED_CUSTOM_PREFIX: &str = "\0pyo3_bindgen.ir_custom\0";

type OverloadDeclaration<'py> = (
    pyo3::Bound<'py, pyo3::types::PyAny>,
    Option<pyo3::Bound<'py, pyo3::types::PyAny>>,
);

enum MaterializedAsyncReturn<'py> {
    Unavailable,
    Absent,
    Declared(Bound<'py, PyAny>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) struct Function {
    pub(crate) name: Path,
    pub(crate) typ: FunctionType,
    pub(super) parameters: Vec<Parameter>,
    pub(super) return_annotation: Type,
    pub(super) docstring: Option<String>,
}

#[derive(Clone)]
pub(crate) struct FunctionGenerationPolicy<'a> {
    pub(crate) call_builders: bool,
    pub(crate) explicit_none: bool,
    pub(crate) observations: Option<&'a crate::annotation::CallableObservations>,
    pub(crate) signature_ordinal: Option<usize>,
    pub(crate) rust_name_override: Option<syn::Ident>,
    /// Opt-in emission-only raw coroutine handle result for metadata-marked IR callables.
    pub(crate) async_return_handle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum FunctionType {
    Function,
    Method { class_path: Path, typ: MethodType },
    Closure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum MethodType {
    InstanceMethod,
    ClassMethod,
    StaticMethod,
    Constructor,
    Callable,
    Unknown,
}

/// The safe suffix for a parameter's `p_`-prefixed local Rust binding: the
/// parameter's Rust-side spelling (`Ident::as_rs`) with any `r#` keyword-escape
/// prefix stripped. Always derived from `as_rs()`, never `as_py()`, so a
/// diverging Python-name override (see `Ident::with_rs_override`, used for a
/// keyword-only parameter literally named `_`) cannot leak into -- or break the
/// collision-avoidance uniqueness of -- the generated local variable name.
fn param_binding_suffix(name: &Ident) -> &str {
    name.as_rs().strip_prefix("r#").unwrap_or(name.as_rs())
}

pub(crate) fn literal_spelling_has_local_shadow(
    spelling: &str,
    local_types: &super::LocalTypes,
) -> bool {
    let mut chars = spelling.char_indices().peekable();
    let mut quote = None;
    let mut escaped = false;
    let mut previous_non_whitespace = None;
    while let Some((index, character)) = chars.next() {
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == active_quote {
                quote = None;
            }
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            previous_non_whitespace = Some(character);
            continue;
        }
        if character == '_' || character.is_alphabetic() {
            let start = index;
            let mut end = index + character.len_utf8();
            while chars
                .peek()
                .is_some_and(|(_, next)| *next == '_' || next.is_alphanumeric())
            {
                let (next_index, next) = chars.next().unwrap();
                end = next_index + next.len_utf8();
            }
            let token = &spelling[start..end];
            let followed_by_dot =
                spelling[end..].chars().find(|next| !next.is_whitespace()) == Some('.');
            let unqualified = previous_non_whitespace != Some('.') && !followed_by_dot;
            if unqualified
                && matches!(
                    token,
                    "Literal" | "Union" | "Optional" | "int" | "bool" | "str"
                )
                && local_types
                    .get(&crate::planning::Path::from_py(token))
                    .is_some()
            {
                return true;
            }
            previous_non_whitespace = token.chars().last();
        } else if !character.is_whitespace() {
            previous_non_whitespace = Some(character);
        }
    }
    false
}

impl Function {
    pub(crate) fn annotation_kind(&self) -> crate::annotation::CallableKind {
        match self.typ {
            FunctionType::Function => crate::annotation::CallableKind::Function,
            FunctionType::Closure => crate::annotation::CallableKind::Closure,
            FunctionType::Method { .. } => crate::annotation::CallableKind::Method,
        }
    }

    pub(crate) fn resource_shape(&self) -> crate::resource::StructuralResources {
        let (return_nodes, return_depth) = self.return_annotation.resource_shape();
        let mut resources = crate::resource::StructuralResources {
            definitions: 1,
            recursion_depth: return_depth,
            model_nodes: 1 + return_nodes,
        };
        for parameter in &self.parameters {
            let (nodes, depth) = parameter.annotation.resource_shape();
            resources.model_nodes += 1 + nodes;
            resources.recursion_depth = resources.recursion_depth.max(depth);
        }
        resources
    }

    /// Python object path resolved when this callable is emitted.
    pub(crate) fn import_path(&self) -> Path {
        match &self.typ {
            FunctionType::Function | FunctionType::Closure => {
                self.name.parent().unwrap_or_else(|| unreachable!())
            }
            FunctionType::Method { class_path, .. } => class_path.clone(),
        }
    }

    /// Rough byte size this method contributes when re-emitted as a trait method under the
    /// flat model: a fixed base for the signature and body plus its docstring, which
    /// dominates the variance (a documented method is many times larger than a trivial
    /// one). The deduplication cost model sums this over the members a subclass would
    /// otherwise redeclare, so a hierarchy of heavily-documented methods correctly reads
    /// as a large saving while a handful of trivial accessors does not.
    pub(crate) fn estimated_flat_size(&self, cfg: &Config) -> i64 {
        // A method emits nothing under the flat model when class-method generation is
        // disabled, so deduplicating it saves nothing.
        if !cfg.generate_functions {
            return 0;
        }
        const BASE: i64 = 200;
        // Each parameter widens the signature and adds body preprocessing (tuple/dict
        // packing) -- material for wide APIs like `argparse`'s `add_argument`.
        const PER_PARAM: i64 = 90;
        BASE + PER_PARAM * self.parameters.len() as i64
            + crate::utils::text::emitted_docstring_len(cfg, self.docstring.as_deref())
    }

    fn unwrap_overload_declaration<'py>(
        py: pyo3::Python<'py>,
        declaration: &pyo3::Bound<'py, pyo3::types::PyAny>,
        typ: &FunctionType,
        original_callable: &pyo3::Bound<'py, pyo3::types::PyAny>,
    ) -> Result<Option<OverloadDeclaration<'py>>> {
        let expected_descriptor = match typ {
            FunctionType::Method {
                typ: MethodType::ClassMethod,
                ..
            } => Some("classmethod"),
            FunctionType::Method {
                typ: MethodType::StaticMethod,
                ..
            } => Some("staticmethod"),
            _ => None,
        };
        let classmethod_type = crate::runtime_sentinels::optional_attr(
            py,
            crate::runtime_sentinels::StdlibModule::Builtins,
            "classmethod",
        )?
        .ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err(
                "snapshotted builtins has no classmethod type",
            )
        })?;
        let staticmethod_type = crate::runtime_sentinels::optional_attr(
            py,
            crate::runtime_sentinels::StdlibModule::Builtins,
            "staticmethod",
        )?
        .ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err(
                "snapshotted builtins has no staticmethod type",
            )
        })?;
        let declaration_type = declaration.get_type();
        if declaration_type.is(&classmethod_type) || declaration_type.is(&staticmethod_type) {
            if expected_descriptor.is_none_or(|expected| {
                (expected == "classmethod" && !declaration_type.is(&classmethod_type))
                    || (expected == "staticmethod" && !declaration_type.is(&staticmethod_type))
            }) {
                return Ok(None);
            }
            let function = declaration.getattr("__func__")?;
            let annotation_source = function
                .is_exact_instance_of::<PyFunction>()
                .then(|| function.clone());
            return Ok(
                Self::bind_classmethod_overload(function, typ, original_callable)?
                    .map(|callable| (callable, annotation_source)),
            );
        }
        if !declaration.is_callable() {
            return Ok(None);
        }
        let annotation_source = declaration
            .is_exact_instance_of::<PyFunction>()
            .then(|| declaration.clone());
        Ok(
            Self::bind_classmethod_overload(declaration.clone(), typ, original_callable)?
                .map(|callable| (callable, annotation_source)),
        )
    }

    fn bind_classmethod_overload<'py>(
        function: pyo3::Bound<'py, pyo3::types::PyAny>,
        typ: &FunctionType,
        original_callable: &pyo3::Bound<'py, pyo3::types::PyAny>,
    ) -> Result<Option<pyo3::Bound<'py, pyo3::types::PyAny>>> {
        if !function.is_callable() {
            return Ok(None);
        }
        if !matches!(
            typ,
            FunctionType::Method {
                typ: MethodType::ClassMethod,
                ..
            }
        ) {
            return Ok(Some(function));
        }

        // The registry retains raw declarations. Bind each to the same class receiver as
        // the ordinary bound method so inspect.signature sees caller-visible parameters.
        let Ok(receiver) = original_callable.getattr("__self__") else {
            return Ok(None);
        };
        let descriptor = function.getattr("__get__")?;
        let bound = descriptor.call1((&receiver, &receiver))?;
        Ok(bound.is_callable().then_some(bound))
    }

    /// Read a function's cached annotations only when CPython confirms that no
    /// deferred evaluator can run. On Python 3.14+, `__annotations__` may otherwise
    /// invoke PEP 649/749 evaluation; recursive overload parsing must keep the normal
    /// STRING-format inspection path in that case.
    fn materialized_function_annotations<'py>(
        function: &pyo3::Bound<'py, pyo3::types::PyAny>,
    ) -> Option<pyo3::Bound<'py, PyDict>> {
        if !function.is_exact_instance_of::<PyFunction>() {
            return None;
        }
        let annotation_evaluator = function
            .getattr(pyo3::intern!(function.py(), "__annotate__"))
            .ok()?;
        if !annotation_evaluator.is_none() {
            return None;
        }
        function
            .getattr(pyo3::intern!(function.py(), "__annotations__"))
            .ok()?
            .cast_into::<PyDict>()
            .ok()
    }

    /// Preserve an assigned runtime return object without evaluating deferred annotations.
    fn materialized_async_return_annotation<'py>(
        callable: &Bound<'py, pyo3::types::PyAny>,
    ) -> MaterializedAsyncReturn<'py> {
        if callable.py().version_info() < (3, 14) {
            return MaterializedAsyncReturn::Unavailable;
        }
        let function = Self::exact_bound_method_function(callable)
            .map(Bound::into_any)
            .unwrap_or_else(|| callable.clone());
        let Some(annotations) = Self::materialized_function_annotations(&function) else {
            return MaterializedAsyncReturn::Unavailable;
        };
        match annotations.get_item("return") {
            Ok(Some(annotation)) => MaterializedAsyncReturn::Declared(annotation),
            Ok(None) => MaterializedAsyncReturn::Absent,
            Err(_) => MaterializedAsyncReturn::Unavailable,
        }
    }

    pub(crate) fn parse(
        cfg: &Config,
        function: &pyo3::Bound<pyo3::types::PyAny>,
        name: Path,
        typ: FunctionType,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        Self::parse_internal(cfg, function, name, typ, diagnostics, facts, None, true)
    }

    // Recursive overload parsing carries configuration, selected facts, and the
    // declaration's annotation source as one bounded parse operation.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::only_used_in_recursion)]
    fn parse_internal<'py>(
        cfg: &Config,
        function: &pyo3::Bound<'py, pyo3::types::PyAny>,
        name: Path,
        mut typ: FunctionType,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
        annotation_source: Option<&pyo3::Bound<'py, pyo3::types::PyAny>>,
        inspect_overloads: bool,
    ) -> Result<Self> {
        let py = function.py();
        let raw_overload_annotations = if !inspect_overloads && py.version_info() >= (3, 14) {
            annotation_source.and_then(|source| Self::materialized_function_annotations(source))
        } else {
            None
        };

        // Extract the docstring of the function
        let docstring = {
            let docstring = function.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        let inspect = crate::runtime_sentinels::inspect_module(py)?;
        let signature_chain = Self::signature_annotation_chain(&inspect, function, false);

        // Method kind is descriptor metadata, independent of whether Python can expose a
        // call signature. Resolve it first so a signature-less C descriptor still emits
        // the correct instance/static/class API instead of remaining `Unknown` and being
        // dropped during generation.
        let inferred_live_instance_method =
            Self::infer_live_method_type(py, &inspect, function, &name, &mut typ)?;

        // Calling an async function returns a coroutine/async-generator object, not the
        // function's annotated awaited/yield type. Keep that live object as `PyAny`; a
        // caller can hand it to an event loop or iterate it asynchronously.
        let returns_async_handle = Self::signature_returns_async_handle(&inspect, function)?;

        // Retain an inspection error through fallback construction. In edition 2024,
        // an `if let` scrutinee would be dropped before entering the fallback branch.
        let parsed: Result<Self> = match Self::inspect_signature(&inspect, function) {
            Ok(function_signature) => {
                let mut observations = Vec::new();
                // Extract the parameters of the function
                let mut parameters = function_signature
                    .getattr(pyo3::intern!(py, "parameters"))?
                    .call_method0(pyo3::intern!(py, "values"))?
                    .try_iter()?
                    .map(|param| {
                        let param = param?;

                        // The parameter name is taken verbatim, with no normalization and no
                        // duplicate check, because `inspect` is only NEARLY a guarantee of
                        // both: a source-defined parameter is NFKC by construction (CPython
                        // normalizes identifiers at compile time, PEP 3131), so two source
                        // parameters can never differ by normalization alone -- but a
                        // hand-assigned `__signature__` can carry such a pair, since
                        // `inspect.Parameter` validates its name with `str.isidentifier()`
                        // alone, which does not normalize. The canonical-binding pass at the
                        // end of `finalize_parameters` is the backstop for that case.
                        let parameter_name = Ident::try_from_py(
                            &param.getattr(pyo3::intern!(py, "name"))?.to_string(),
                            || format!("function '{name}' has a parameter with an empty name"),
                        )?;
                        let kind = ParameterKind::try_from(
                            param.getattr(pyo3::intern!(py, "kind"))?.extract::<u8>()?,
                        )?;
                        let (annotation, observation) = match kind {
                            ParameterKind::VarPositional => (
                                Type::PyTuple(vec![Type::Unknown]),
                                AnnotationObservation::Uninspected(UninspectedReason::Variadic),
                            ),
                            ParameterKind::VarKeyword => (
                                Type::Optional(Box::new(Type::PyDict {
                                    key_type: Box::new(Type::Unknown),
                                    value_type: Box::new(Type::Unknown),
                                })),
                                AnnotationObservation::Uninspected(UninspectedReason::Variadic),
                            ),
                            _ => {
                                let annotation = match raw_overload_annotations.as_ref() {
                                    Some(annotations) => {
                                        annotations.get_item(parameter_name.as_py())?
                                    }
                                    None => {
                                        let annotation =
                                            param.getattr(pyo3::intern!(py, "annotation"))?;
                                        (!annotation
                                            .is(&param.getattr(pyo3::intern!(py, "empty"))?))
                                        .then_some(annotation)
                                    }
                                };
                                match annotation {
                                    Some(annotation) => Self::parse_signature_annotation_observed(
                                        annotation,
                                        signature_chain.as_deref(),
                                        diagnostics,
                                        &name,
                                        format!(
                                            "Parameter '{}' annotation of function '{}'",
                                            parameter_name.as_py(),
                                            name
                                        ),
                                        facts.typed_numpy_normalization(),
                                        facts.literal_union_normalization(),
                                    ),
                                    None => (Type::Unknown, AnnotationObservation::Absent),
                                }
                            }
                        };

                        let has_default = {
                            let default = param.getattr(pyo3::intern!(py, "default"))?;
                            !default.is(&param.getattr(pyo3::intern!(py, "empty"))?)
                        };

                        observations.push(ParameterObservation {
                            python_name: parameter_name.as_py().to_owned(),
                            kind,
                            has_default,
                            annotation: observation,
                        });

                        Result::Ok(Parameter {
                            name: parameter_name,
                            kind,
                            annotation,
                            has_default,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;

                // Extract the return annotation of the function
                let (return_annotation, return_observation) = if returns_async_handle {
                    if facts.async_normalization()
                        && !matches!(
                            &typ,
                            FunctionType::Method {
                                typ: MethodType::Constructor,
                                ..
                            }
                        )
                        && Self::signature_is_coroutine(&inspect, function)?
                    {
                        let annotation = if py.version_info() >= (3, 14) {
                            match Self::materialized_async_return_annotation(function) {
                                MaterializedAsyncReturn::Unavailable => (|| {
                                    let annotation = function_signature
                                        .getattr(pyo3::intern!(py, "return_annotation"))
                                        .ok()?;
                                    if annotation.is(&function_signature
                                        .getattr(pyo3::intern!(py, "empty"))
                                        .ok()?)
                                    {
                                        Some(None)
                                    } else {
                                        Some(Some(annotation))
                                    }
                                })(
                                ),
                                MaterializedAsyncReturn::Absent => Some(None),
                                MaterializedAsyncReturn::Declared(annotation) => {
                                    Some(Some(annotation))
                                }
                            }
                        } else {
                            let annotation = function_signature
                                .getattr(pyo3::intern!(py, "return_annotation"))?;
                            if annotation
                                .is(&function_signature.getattr(pyo3::intern!(py, "empty"))?)
                            {
                                Some(None)
                            } else {
                                Some(Some(annotation))
                            }
                        };
                        let (awaited_type, observation, spelling) = match annotation {
                            Some(Some(annotation)) => {
                                let (awaited_type, observation) =
                                    Self::parse_signature_annotation_observed(
                                        annotation,
                                        signature_chain.as_deref(),
                                        diagnostics,
                                        &name,
                                        format!("Awaited return annotation of function '{name}'"),
                                        facts.typed_numpy_normalization(),
                                        facts.literal_union_normalization(),
                                    );
                                let spelling = AnnotationFacts::async_source_spelling(&observation);
                                (awaited_type, observation, spelling)
                            }
                            Some(None) => (Type::Unknown, AnnotationObservation::Absent, None),
                            None => (Type::Unknown, AnnotationObservation::Unreadable, None),
                        };
                        let source_path = name.to_py();
                        let annotation_module = signature_chain
                            .as_deref()
                            .and_then(Self::signature_annotation_globals);
                        let annotation_module = if let Some(globals) = annotation_module {
                            match globals.get_item(pyo3::intern!(py, "__name__"))? {
                                Some(module_name) => {
                                    let module_name = module_name.extract::<String>()?;
                                    Some(Path::from_live_module(&module_name)?.to_py())
                                }
                                None => None,
                            }
                        } else {
                            None
                        };
                        let source_module = annotation_module.unwrap_or_else(|| match &typ {
                            FunctionType::Method { class_path, .. } => {
                                class_path.to_py().rsplit_once('.').map_or_else(
                                    || class_path.to_py(),
                                    |(module, _)| module.to_owned(),
                                )
                            }
                            FunctionType::Function | FunctionType::Closure => {
                                source_path.rsplit_once('.').map_or_else(
                                    || source_path.clone(),
                                    |(module, _)| module.to_owned(),
                                )
                            }
                        });
                        facts.record_async_callable(crate::annotation::AsyncCallableFact {
                            source_path,
                            source_module,
                            role: crate::annotation::AsyncRole::Callable,
                            awaited_type,
                            observation,
                            source_spelling: spelling,
                        });
                    }
                    (
                        Type::PyAny,
                        AnnotationObservation::Uninspected(UninspectedReason::AsyncResult),
                    )
                } else {
                    let return_annotation = match raw_overload_annotations.as_ref() {
                        Some(annotations) => annotations.get_item("return")?,
                        None => {
                            let annotation = function_signature
                                .getattr(pyo3::intern!(py, "return_annotation"))?;
                            (!annotation
                                .is(&function_signature.getattr(pyo3::intern!(py, "empty"))?))
                            .then_some(annotation)
                        }
                    };
                    match return_annotation {
                        Some(return_annotation) => Self::parse_signature_annotation_observed(
                            return_annotation,
                            signature_chain.as_deref(),
                            diagnostics,
                            &name,
                            format!("Return annotation of function '{name}'"),
                            facts.typed_numpy_normalization(),
                            facts.literal_union_normalization(),
                        ),
                        None => (Type::Unknown, AnnotationObservation::Absent),
                    }
                };

                // A raw ordinary-function descriptor normally proves an instance method, but a
                // non-positional first parameter cannot be stripped as its receiver: `*self`
                // and `**self` are caller-visible variadics. Fall back to the same static shape
                // used by unresolved external IR so finalization preserves the whole parameter.
                if inferred_live_instance_method
                    && parameters.first().is_some_and(|parameter| {
                        !matches!(
                            parameter.kind,
                            ParameterKind::PositionalOnly | ParameterKind::PositionalOrKeyword
                        )
                    })
                {
                    let class_path = match &typ {
                        FunctionType::Method { class_path, .. } => class_path.clone(),
                        _ => unreachable!("live instance inference always produces a method"),
                    };
                    typ = FunctionType::Method {
                        class_path,
                        typ: MethodType::StaticMethod,
                    };
                }

                // Run the shared post-extraction parameter finalize/validate logic
                // (self/cls stripping, '_' filtering, non-first-'self' handling). This is
                // factored so the IR path (`from_ir`) produces byte-identical output.
                let origins =
                    Self::finalize_parameters(&mut parameters, &mut typ, &name, diagnostics);

                let function = Self {
                    name,
                    typ,
                    parameters,
                    return_annotation,
                    docstring,
                };
                function.record_annotations(facts, true, observations, return_observation, origins);
                Ok(function)
            }
            Err(_) => {
                let function = Self {
                    name,
                    typ,
                    // The generated fallback invokes a receiver/class-bound dispatcher.
                    // These synthetic wildcards therefore model only caller-visible
                    // arguments, after any implicit `self`/`cls`; do not run
                    // receiver-stripping finalization over them.
                    parameters: Self::variadic_fallback_parameters(),
                    return_annotation: Type::Unknown,
                    docstring,
                };
                function.record_annotations(
                    facts,
                    false,
                    Vec::new(),
                    AnnotationObservation::Unreadable,
                    vec![None; function.parameters.len()],
                );
                Ok(function)
            }
        };
        let parsed = parsed?;
        let capture_has_stdlib_overload_api =
            if inspect_overloads && facts.overload_normalization() && facts.capture().is_some() {
                Some(
                    crate::runtime_sentinels::optional_attr(
                        py,
                        crate::runtime_sentinels::StdlibModule::Typing,
                        "get_overloads",
                    )?
                    .is_some(),
                )
            } else {
                None
            };
        let observed_overloads = if inspect_overloads && facts.overload_normalization() {
            Some(crate::live_overloads::inspect(py, function)?)
        } else {
            None
        };
        if let Some(crate::live_overloads::LiveOverloads::Present(declarations)) =
            observed_overloads.as_ref()
        {
            let kind = match &parsed.typ {
                FunctionType::Function => Some(crate::schema::FunctionKindIr::Function),
                FunctionType::Closure => Some(crate::schema::FunctionKindIr::Closure),
                FunctionType::Method { typ, .. } => {
                    use crate::schema::MethodKindIr;
                    let method_type = match typ {
                        MethodType::InstanceMethod => MethodKindIr::Instance,
                        MethodType::ClassMethod => MethodKindIr::Class,
                        MethodType::StaticMethod => MethodKindIr::Static,
                        MethodType::Constructor => MethodKindIr::Constructor,
                        MethodType::Callable => MethodKindIr::Callable,
                        MethodType::Unknown => MethodKindIr::Unknown,
                    };
                    (method_type != MethodKindIr::Unknown)
                        .then_some(crate::schema::FunctionKindIr::Method { method_type })
                }
            };
            let owner = match &parsed.typ {
                FunctionType::Method { class_path, .. } => {
                    crate::overload::CallableOwner::Class(class_path.to_py())
                }
                FunctionType::Function | FunctionType::Closure => {
                    let owner = parsed.name.parent().unwrap_or_default().to_py();
                    crate::overload::CallableOwner::Module(owner)
                }
            };
            let callable_kind = parsed.annotation_kind();
            let method_kind = kind.as_ref().and_then(|kind| match kind {
                crate::schema::FunctionKindIr::Method { method_type } => Some(*method_type),
                crate::schema::FunctionKindIr::Function
                | crate::schema::FunctionKindIr::Closure => None,
            });
            let mut signatures = Vec::with_capacity(declarations.len());
            let mut source_signatures = Vec::with_capacity(declarations.len());
            let mut identity_observations = Vec::with_capacity(declarations.len());
            let mut capture_representable = true;
            for (index, declaration) in declarations.iter().enumerate() {
                let Some((declaration_callable, annotation_source)) =
                    Self::unwrap_overload_declaration(py, declaration, &parsed.typ, function)?
                else {
                    crate::report::warn(
                        diagnostics,
                        "overload_unconsumed",
                        parsed.name.to_py(),
                        "overload declaration descriptor does not match the established callable kind",
                    );
                    signatures.clear();
                    source_signatures.clear();
                    identity_observations.clear();
                    break;
                };
                let mut signature_facts = facts.new_scope();
                let signature = Self::parse_internal(
                    cfg,
                    &declaration_callable,
                    parsed.name.clone(),
                    parsed.typ.clone(),
                    diagnostics,
                    &mut signature_facts,
                    annotation_source.as_ref(),
                    false,
                )?;
                let observations = signature_facts
                    .get_selected_callable(&parsed.name.to_py(), callable_kind)
                    .cloned()
                    .ok_or_else(|| {
                        crate::PyBindgenError::CodegenError(format!(
                            "live overload observations missing for '{}' ordinal {}",
                            parsed.name,
                            index + 1
                        ))
                    })?;
                if !observations.signature_readable {
                    crate::report::warn(
                        diagnostics,
                        "overload_unconsumed",
                        parsed.name.to_py(),
                        format!(
                            "overload declaration {} has an unreadable signature and was not emitted",
                            index + 1
                        ),
                    );
                    signatures.clear();
                    source_signatures.clear();
                    identity_observations.clear();
                    break;
                }
                identity_observations.push((index + 1, observations.clone()));
                let parameters = observations
                    .parameters
                    .iter()
                    .enumerate()
                    .map(|(parameter_index, parameter)| {
                        let parsed_annotation = signature
                            .parameters
                            .get(parameter_index)
                            .map(|parameter| &parameter.annotation)
                            .unwrap_or(&Type::Unknown);
                        let annotation =
                            crate::annotation::AnnotationFacts::overload_source_spelling(
                                parsed_annotation,
                                &parameter.annotation,
                            );
                        crate::schema::ParameterIr {
                            name: parameter.python_name.clone(),
                            kind: match parameter.kind {
                                ParameterKind::PositionalOnly => {
                                    crate::schema::ParameterKindIr::PositionalOnly
                                }
                                ParameterKind::PositionalOrKeyword => {
                                    crate::schema::ParameterKindIr::PositionalOrKeyword
                                }
                                ParameterKind::VarPositional => {
                                    crate::schema::ParameterKindIr::VarPositional
                                }
                                ParameterKind::KeywordOnly => {
                                    crate::schema::ParameterKindIr::KeywordOnly
                                }
                                ParameterKind::VarKeyword => {
                                    crate::schema::ParameterKindIr::VarKeyword
                                }
                            },
                            annotation: match annotation {
                                Some(annotation) => annotation,
                                None => {
                                    capture_representable = false;
                                    String::new()
                                }
                            },
                            has_default: parameter.has_default,
                        }
                    })
                    .collect();
                let return_type = crate::annotation::AnnotationFacts::overload_source_spelling(
                    &signature.return_annotation,
                    &observations.return_annotation,
                );
                source_signatures.push(crate::overload::OverloadSignature {
                    parameters,
                    return_type: match return_type {
                        Some(return_type) => return_type,
                        None => {
                            capture_representable = false;
                            String::new()
                        }
                    },
                });
                signatures.push(crate::overload::OverloadEmissionSignature {
                    ordinal: index + 1,
                    source: None,
                    function: signature,
                    observations,
                });
            }
            if signatures.len() == declarations.len() {
                for (ordinal, observations) in identity_observations {
                    facts.record_overload_callable(
                        &parsed.name.to_py(),
                        callable_kind,
                        ordinal,
                        method_kind,
                        observations,
                    );
                }
                facts.record_selection_overload_group(crate::overload::ResolvedOverloadGroup {
                    path: parsed.name.to_py(),
                    owner,
                    kind: kind.clone(),
                    signatures: source_signatures,
                    capture_representable,
                });
            }
            if signatures.len() == declarations.len() {
                if let Some(kind) = kind {
                    facts.record_overload_emission_group(crate::overload::OverloadEmissionGroup {
                        path: parsed.name.to_py(),
                        owner: match &parsed.typ {
                            FunctionType::Method { class_path, .. } => {
                                crate::overload::CallableOwner::Class(class_path.to_py())
                            }
                            FunctionType::Function | FunctionType::Closure => {
                                crate::overload::CallableOwner::Module(
                                    parsed.name.parent().unwrap_or_default().to_py(),
                                )
                            }
                        },
                        kind,
                        signatures,
                    });
                }
            }
        }
        if inspect_overloads {
            let capture_overloads = observed_overloads.as_ref().map(|observed| {
                if capture_has_stdlib_overload_api == Some(false) {
                    return crate::annotation::OverloadObservation::Unavailable;
                }
                match observed {
                    crate::live_overloads::LiveOverloads::Unavailable => {
                        crate::annotation::OverloadObservation::Unavailable
                    }
                    crate::live_overloads::LiveOverloads::Empty => {
                        crate::annotation::OverloadObservation::Empty
                    }
                    crate::live_overloads::LiveOverloads::Unreadable => {
                        crate::annotation::OverloadObservation::Unreadable
                    }
                    crate::live_overloads::LiveOverloads::Present(_) => {
                        crate::annotation::OverloadObservation::Present
                    }
                }
            });
            crate::live_operation::observe_capture_callable_with_overloads(
                function,
                &parsed.name,
                matches!(parsed.typ, FunctionType::Method { .. }),
                crate::annotation::CaptureMember::Callable,
                capture_overloads,
                facts,
            )?;
        }
        Ok(parsed)
    }

    fn record_annotations(
        &self,
        facts: &mut AnnotationFacts,
        signature_readable: bool,
        parameters: Vec<ParameterObservation>,
        return_annotation: AnnotationObservation,
        origins: Vec<Option<usize>>,
    ) {
        debug_assert_eq!(origins.len(), self.parameters.len());
        let path = self.name.to_py();
        facts.insert(
            CallableKey {
                path: path.clone(),
                kind: match self.typ {
                    FunctionType::Function => CallableKind::Function,
                    FunctionType::Method { .. } => CallableKind::Method,
                    FunctionType::Closure => CallableKind::Closure,
                },
            },
            CallableObservations {
                source_member: path,
                signature_readable,
                parameters,
                return_annotation,
                bindings: self
                    .parameters
                    .iter()
                    .zip(origins)
                    .map(|(parameter, original)| ParameterBinding {
                        original,
                        python_name: parameter.name.as_py().to_owned(),
                        rust_name: parameter.name.as_rs().to_owned(),
                    })
                    .collect(),
            },
        );
    }

    /// Observe an already-fetched annotation using concrete C-level value checks only.
    /// Never request its repr, str, name, module, or any additional descriptor metadata.
    pub(crate) fn annotation_form(
        annotation: &Bound<'_, PyAny>,
    ) -> (AnnotationForm, Option<String>) {
        if annotation.is_none() {
            (AnnotationForm::NoneValue, None)
        } else if let Ok(text) = annotation.cast::<PyString>() {
            (AnnotationForm::Text, text.to_str().ok().map(str::to_owned))
        } else {
            (AnnotationForm::RuntimeObject, None)
        }
    }

    pub(crate) fn parse_signature_annotation_observed(
        annotation: Bound<'_, PyAny>,
        signature_chain: Option<&[Bound<'_, PyAny>]>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        typed_numpy: bool,
        literal_unions: bool,
    ) -> (Type, AnnotationObservation) {
        let (form, spelling) = Self::annotation_form(&annotation);
        let globals = signature_chain.and_then(Self::signature_annotation_globals);
        let typed_numpy_spelling =
            Self::typed_numpy_annotation_spelling(&annotation, globals.as_ref(), typed_numpy);
        let (literal_union_spelling, literal_union_fallback) =
            Self::literal_union_annotation_spelling(&annotation, globals.as_ref(), literal_unions);
        let first_diagnostic = diagnostics.len();
        let mut parse_facts = ParseFacts::default();
        let parsed = Self::parse_signature_annotation_or_unknown(
            annotation,
            signature_chain,
            diagnostics,
            diagnostic_path,
            subject,
            &mut parse_facts,
            typed_numpy,
        );
        let outcome = if diagnostics[first_diagnostic..]
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "signature_annotation_source_untrusted")
        {
            AnnotationOutcome::UntrustedSource
        } else if diagnostics[first_diagnostic..]
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "live_annotation_parse_fallback")
        {
            AnnotationOutcome::ParseFailed
        } else if matches!(parsed, Type::Unknown) {
            AnnotationOutcome::Unmapped
        } else {
            AnnotationOutcome::Parsed
        };
        (
            parsed,
            AnnotationObservation::Declared {
                form,
                spelling,
                typed_numpy_spelling,
                literal_union_spelling,
                literal_union_fallback,
                outcome,
                parse_facts,
            },
        )
    }

    pub(crate) fn typed_numpy_annotation_spelling(
        annotation: &Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        enabled: bool,
    ) -> Option<String> {
        if !enabled {
            return None;
        }
        if let Ok(text) = annotation.cast::<PyString>() {
            let Ok(source) = text.to_str() else {
                return None;
            };
            return Some(
                globals
                    .and_then(|globals| {
                        Self::rewrite_numpy_module_aliases(source, globals)
                            .ok()
                            .flatten()
                    })
                    .unwrap_or_else(|| source.to_owned()),
            );
        }
        Type::static_numpy_spelling(annotation, true)
    }

    pub(crate) fn literal_union_annotation_spelling(
        annotation: &Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        enabled: bool,
    ) -> (
        Option<String>,
        Option<crate::typing::literal_union::FallbackReason>,
    ) {
        if !enabled {
            return (None, None);
        }
        let spelling = if let Ok(text) = annotation.cast::<PyString>() {
            let Ok(source) = text.to_str() else {
                return (None, None);
            };
            globals
                .and_then(|globals| {
                    Self::rewrite_shadowed_builtin_annotation(annotation.py(), source, globals)
                        .ok()
                        .flatten()
                })
                .unwrap_or_else(|| source.to_owned())
        } else {
            return Type::static_literal_union_observation(annotation, true);
        };
        match crate::typing::literal_union::parse_static(&spelling) {
            Ok(plan) if plan.uses_helper() => (Some(spelling), None),
            Ok(_) => (None, None),
            Err(reason) if crate::typing::literal_union::is_candidate_spelling(&spelling) => {
                (Some(spelling), Some(reason))
            }
            Err(_) => (None, None),
        }
    }

    /// Inspect a callable with Python 3.14+ deferred annotations in public STRING format.
    ///
    /// PEP 649 makes `inspect.signature`'s default VALUE format execute annotation
    /// expressions. STRING preserves the exact callable shape and gives our parser textual
    /// annotations without evaluating the captured strings. The public API may still execute
    /// annotation metadata while producing those strings, so STRING is not a no-evaluation
    /// guarantee.
    pub(crate) fn inspect_signature<'py>(
        _inspect: &pyo3::Bound<'py, pyo3::types::PyModule>,
        callable: &pyo3::Bound<'py, pyo3::types::PyAny>,
    ) -> PyResult<pyo3::Bound<'py, pyo3::types::PyAny>> {
        let py = callable.py();
        if py.version_info() >= (3, 14) {
            let kwargs = pyo3::types::PyDict::new(py);
            kwargs.set_item(
                pyo3::intern!(py, "annotation_format"),
                Self::annotationlib_string_format(py)?,
            )?;
            crate::runtime_sentinels::inspect_signature(py)?.call((callable,), Some(&kwargs))
        } else {
            crate::runtime_sentinels::inspect_signature(py)?.call1((callable,))
        }
    }

    pub(crate) fn annotationlib_string_format(
        py: Python<'_>,
    ) -> PyResult<pyo3::Bound<'_, pyo3::types::PyAny>> {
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
    fn infer_live_method_type(
        py: Python<'_>,
        _inspect: &Bound<'_, pyo3::types::PyModule>,
        function: &Bound<'_, PyAny>,
        name: &Path,
        typ: &mut FunctionType,
    ) -> Result<bool> {
        let class_path = match &*typ {
            FunctionType::Method {
                class_path,
                typ: MethodType::Unknown,
            } => class_path.clone(),
            _ => return Ok(false),
        };

        // Resolve the owning class, then inspect its raw descriptor without invoking
        // `__get__`. Importing only the path root gives the module, not the class, and
        // loses static/class method evidence.
        let owner_and_raw = class_path
            .parent()
            .and_then(|module_path| py.import(module_path.to_py().as_str()).ok())
            .and_then(|module| module.getattr(class_path.name().as_py()).ok())
            .and_then(|class| {
                crate::runtime_sentinels::inspect_getattr_static(py)
                    .ok()?
                    .call1((&class, name.name().as_py()))
                    .ok()
                    .map(|raw| (class, raw))
            });

        let mut inferred_instance_method = false;
        if let Some((owner, raw)) = owner_and_raw {
            // Infer from actual class-access binding rather than mutable
            // `builtins.classmethod`/`staticmethod` spellings or subclass checks.
            // Ordinary instance descriptors are returned unchanged. Class-bound
            // descriptors expose the exact owner as `__self__`; remaining changed
            // values are static results.
            let method_type = if raw.is(function) {
                MethodType::InstanceMethod
            } else if function
                .getattr(pyo3::intern!(py, "__self__"))
                .is_ok_and(|bound_self| bound_self.is(&owner))
            {
                MethodType::ClassMethod
            } else {
                MethodType::StaticMethod
            };
            inferred_instance_method = method_type == MethodType::InstanceMethod;
            *typ = FunctionType::Method {
                class_path,
                typ: method_type,
            };
        }

        Ok(inferred_instance_method)
    }

    fn variadic_fallback_parameters() -> Vec<Parameter> {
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

    pub(crate) fn exact_bound_method_function<'py>(
        callable: &Bound<'py, pyo3::types::PyAny>,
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
    pub(crate) fn callable_globals<'py>(
        function: &Bound<'py, pyo3::types::PyAny>,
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

    /// Resolve the function wrapped by CPython's unbound `partialmethod` helper.
    ///
    /// Python 3.14 exposes the descriptor as `__partialmethod__`; older supported
    /// versions use the private `_partialmethod` spelling. Both objects expose the
    /// annotation and async source through their `func` attribute.
    fn partialmethod_source<'py>(
        callable: &Bound<'py, pyo3::types::PyAny>,
    ) -> Option<Bound<'py, pyo3::types::PyAny>> {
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
    fn functools_partial_source<'py>(
        callable: &Bound<'py, pyo3::types::PyAny>,
    ) -> Option<Bound<'py, pyo3::types::PyAny>> {
        let py = callable.py();
        AttributeVariant::is_exact_functools_partial(py, callable)
            .ok()?
            .then(|| callable.getattr(pyo3::intern!(py, "func")).ok())
            .flatten()
    }

    fn is_exact_python_function(callable: &Bound<'_, PyAny>) -> bool {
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
    fn type_owned_call<'py>(
        callable: &Bound<'py, pyo3::types::PyAny>,
    ) -> PyResult<Option<Bound<'py, pyo3::types::PyAny>>> {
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
    pub(crate) fn signature_annotation_chain<'py>(
        _inspect: &Bound<'py, PyModule>,
        function: &Bound<'py, pyo3::types::PyAny>,
        project_callable_object: bool,
    ) -> Option<Vec<Bound<'py, pyo3::types::PyAny>>> {
        let py = function.py();
        let mut current = Self::exact_bound_method_function(function)
            .map(Bound::into_any)
            .unwrap_or_else(|| function.clone());
        let mut may_project_call = project_callable_object;
        let mut seen = std::collections::HashSet::new();
        let mut chain = Vec::new();
        const MAX_WRAPPER_DEPTH: usize = 256;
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
    pub(crate) fn signature_annotation_globals<'py>(
        signature_chain: &[Bound<'py, pyo3::types::PyAny>],
    ) -> Option<Bound<'py, PyDict>> {
        signature_chain.last().and_then(Self::callable_globals)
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
        function: &Bound<'_, pyo3::types::PyAny>,
    ) -> PyResult<bool> {
        Self::callable_graph_returns_async_handle(inspect, function, false)
    }

    pub(crate) fn signature_is_coroutine(
        inspect: &Bound<'_, PyModule>,
        function: &Bound<'_, pyo3::types::PyAny>,
    ) -> PyResult<bool> {
        let callable = Self::exact_bound_method_function(function)
            .map(Bound::into_any)
            .unwrap_or_else(|| function.clone());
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
        accessor: &Bound<'_, pyo3::types::PyAny>,
    ) -> PyResult<bool> {
        Self::callable_graph_returns_async_handle(inspect, accessor, true)
    }

    fn callable_graph_returns_async_handle(
        _inspect: &Bound<'_, PyModule>,
        function: &Bound<'_, pyo3::types::PyAny>,
        project_callable_object: bool,
    ) -> PyResult<bool> {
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
            .map(Bound::into_any)
            .unwrap_or_else(|| function.clone());
        let mut seen = std::collections::HashSet::new();
        // Retain visited nodes while pointer identity is used as the cycle key.
        // Dynamic wrapper properties may otherwise free a node and let CPython
        // recycle its address for a distinct later node.
        let mut retained = Vec::new();
        let mut pending = vec![(current, project_callable_object)];
        const MAX_WRAPPER_DEPTH: usize = 256;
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

    /// Parse a live annotation, honoring module-local classes that shadow textual
    /// builtin/typing spellings under `from __future__ import annotations`.
    pub(crate) fn parse_signature_annotation_or_unknown(
        annotation: Bound<'_, pyo3::types::PyAny>,
        signature_chain: Option<&[Bound<'_, pyo3::types::PyAny>]>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        parse_facts: &mut ParseFacts,
        typed_numpy: bool,
    ) -> Type {
        let Some(signature_chain) = signature_chain else {
            crate::report::warn(
                diagnostics,
                "signature_annotation_source_untrusted",
                diagnostic_path.to_py(),
                format!(
                    "{subject} has no trustworthy terminal callable after dynamic, cyclic, or \
                     excessive wrapper traversal. Falling back to an untyped Python object."
                ),
            );
            return Type::Unknown;
        };
        let globals = Self::signature_annotation_globals(signature_chain);
        if annotation.is_instance_of::<PyString>() && globals.is_none() {
            crate::report::warn(
                diagnostics,
                "signature_annotation_source_untrusted",
                diagnostic_path.to_py(),
                format!(
                    "{subject} is a string annotation without exact Python-function globals. \
                     Falling back to an untyped Python object."
                ),
            );
            return Type::Unknown;
        }
        Self::parse_live_annotation_or_unknown(
            annotation,
            globals.as_ref(),
            diagnostics,
            diagnostic_path,
            subject,
            parse_facts,
            typed_numpy,
        )
    }

    /// Parse a live annotation, honoring module-local classes that shadow textual
    /// builtin/typing spellings under `from __future__ import annotations`.
    pub(crate) fn parse_live_annotation_or_unknown(
        annotation: Bound<'_, pyo3::types::PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        parse_facts: &mut ParseFacts,
        typed_numpy: bool,
    ) -> Type {
        match Self::parse_live_annotation_with_typed_numpy(
            annotation,
            globals,
            parse_facts,
            typed_numpy,
        ) {
            Ok(annotation) => annotation,
            Err(error) => {
                *parse_facts = ParseFacts::default();
                crate::report::warn(
                    diagnostics,
                    "live_annotation_parse_fallback",
                    diagnostic_path.to_py(),
                    format!(
                        "{subject} could not be parsed: {error}. Falling back to an untyped \
                         Python object."
                    ),
                );
                Type::Unknown
            }
        }
    }

    /// Strict annotation parser shared with external-IR lowering. Live callers should
    /// normally use [`Self::parse_live_annotation_or_unknown`] so hostile runtime
    /// metadata cannot abort an otherwise inspectable module.
    pub(crate) fn parse_live_annotation_with_typed_numpy(
        annotation: Bound<'_, pyo3::types::PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        parse_facts: &mut ParseFacts,
        _typed_numpy: bool,
    ) -> Result<Type> {
        if let Some(globals) = globals {
            if let Ok(annotation_string) = annotation.cast::<PyString>() {
                let mut source = annotation_string.to_str()?.to_owned();
                let mut changed = false;
                if let Some(rewritten) =
                    Self::rewrite_shadowed_builtin_annotation(annotation.py(), &source, globals)?
                {
                    source = rewritten;
                    changed = true;
                }
                if changed {
                    return Type::parse_str(&source, parse_facts);
                }
            }
        }
        Type::from_python(annotation, parse_facts)
    }

    fn rewrite_numpy_module_aliases(
        annotation: &str,
        globals: &Bound<'_, PyDict>,
    ) -> Result<Option<String>> {
        let py = globals.py();
        let mut aliases = Vec::new();
        for (key, value) in globals.iter() {
            let Ok(key) = key.cast::<PyString>() else {
                continue;
            };
            let Ok(alias) = key.to_str() else {
                continue;
            };
            if !value.is_exact_instance_of::<pyo3::types::PyModule>() {
                continue;
            }
            if value
                .getattr(pyo3::intern!(py, "__name__"))
                .and_then(|name| name.extract::<String>())
                .is_ok_and(|name| name == "numpy")
            {
                aliases.push(alias.to_owned());
            }
        }
        if aliases.is_empty() {
            return Ok(None);
        }
        const MEMBERS: &[&str] = &[
            "ndarray", "dtype", "bool_", "int8", "int16", "int32", "int64", "uint8", "uint16",
            "uint32", "uint64", "float32", "float64",
        ];
        Ok(rewrite_numpy_annotation_tokens(
            annotation, &aliases, MEMBERS,
        ))
    }

    /// Resolve parser-reserved identifier tokens whose globals-dict binding is a class.
    ///
    /// This is deliberately a lexical rewrite over the already-produced annotation
    /// string. Resolution performs exact `dict` lookups and type-identity checks; typing
    /// classes additionally use their stable module/name metadata. No `eval` or
    /// `get_type_hints` is involved. A token following `.` is qualified
    /// (`builtins.int`, `pkg.int`) and is left intact. Rewriting tokens recursively also
    /// covers simple generic forms such as `list[int]`, `Optional[int]`, and
    /// `dict[str, int]`.
    fn rewrite_shadowed_builtin_annotation(
        py: Python<'_>,
        annotation: &str,
        globals: &Bound<'_, PyDict>,
    ) -> Result<Option<String>> {
        let Some(module_name) = globals
            .get_item(pyo3::intern!(py, "__name__"))?
            .and_then(|name| name.extract::<String>().ok())
        else {
            return Ok(None);
        };

        // A string which is the entire annotation is a forward reference, so its
        // contents use the same exact globals lookup as an unquoted annotation.
        // Do not recurse into quoted substrings inside a larger expression: those
        // can be Literal values or Annotated metadata rather than type names.
        if let Some(delimiter @ ('\'' | '"')) = annotation.chars().next() {
            if annotation.ends_with(delimiter) && annotation.len() > delimiter.len_utf8() * 2 {
                let inner =
                    &annotation[delimiter.len_utf8()..annotation.len() - delimiter.len_utf8()];
                if !inner.contains(['\\', '\'', '"']) {
                    if let Some(rewritten) =
                        Self::rewrite_shadowed_builtin_annotation(py, inner, globals)?
                    {
                        return Ok(Some(format!("{delimiter}{rewritten}{delimiter}")));
                    }
                }
            }
        }

        let bytes = annotation.as_bytes();
        let mut rewritten = String::with_capacity(annotation.len() + module_name.len());
        let mut index = 0;
        let mut previous_character = None;
        let mut previous_non_whitespace = None;
        let mut changed = false;
        let mut quote = None;
        let mut escaped = false;
        let continues_identifier = |character: char| {
            character == '_' || character.is_alphanumeric() || !character.is_ascii()
        };
        while index < bytes.len() {
            if let Some(active_quote) = quote {
                let character = annotation[index..]
                    .chars()
                    .next()
                    .unwrap_or_else(|| unreachable!());
                rewritten.push(character);
                index += character.len_utf8();
                if escaped {
                    escaped = false;
                } else if character == '\\' {
                    escaped = true;
                } else if character == active_quote {
                    quote = None;
                }
                previous_character = Some(character);
                if !character.is_whitespace() {
                    previous_non_whitespace = Some(character);
                }
                continue;
            }
            if bytes[index] == b'\'' || bytes[index] == b'"' {
                let character = annotation[index..]
                    .chars()
                    .next()
                    .unwrap_or_else(|| unreachable!());
                quote = Some(character);
                rewritten.push(character);
                index += character.len_utf8();
                previous_character = Some(character);
                previous_non_whitespace = Some(character);
                continue;
            }
            if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let token = &annotation[start..index];
                let joined_to_left_identifier =
                    previous_character.is_some_and(continues_identifier);
                let joined_to_right_identifier = annotation[index..]
                    .chars()
                    .next()
                    .is_some_and(continues_identifier);
                let followed_by_qualification = annotation[index..]
                    .chars()
                    .find(|character| !character.is_whitespace())
                    == Some('.');
                let is_unqualified_token = previous_non_whitespace != Some('.')
                    && !followed_by_qualification
                    && !joined_to_left_identifier
                    && !joined_to_right_identifier;
                // Rewrite only spellings which the string parser would otherwise consume
                // as builtins or typing forms. An ordinary class name such as `User`
                // already parses as a custom type and must stay untouched; importantly,
                // this also preserves wrapper syntax such as `ForwardRef("User")` when
                // `ForwardRef` is the imported typing class.
                let replacement = if is_unqualified_token
                    && Self::is_shadowable_annotation_name(token)
                {
                    globals.get_item(token)?.and_then(|binding| {
                        if let Some(path) = Self::exact_typing_annotation_path(token, &binding) {
                            return Some(path);
                        }
                        if !binding.is_instance_of::<PyType>() {
                            return None;
                        }
                        Some(
                            Self::exact_builtin_annotation_name(&binding)
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("{module_name}.{token}")),
                        )
                    })
                } else {
                    None
                };
                if let Some(replacement) = replacement.filter(|replacement| replacement != token) {
                    rewritten.push_str(&replacement);
                    changed = true;
                } else {
                    rewritten.push_str(token);
                }
                previous_character = token.chars().last();
                previous_non_whitespace = token.chars().last();
            } else {
                let character = annotation[index..]
                    .chars()
                    .next()
                    .unwrap_or_else(|| unreachable!());
                rewritten.push(character);
                index += character.len_utf8();
                previous_character = Some(character);
                if !character.is_whitespace() {
                    previous_non_whitespace = Some(character);
                }
            }
        }

        Ok(changed.then_some(rewritten))
    }

    /// Names with special meaning to [`Type::parse_str`] when unqualified.
    ///
    /// Capitalized builtin aliases are included only in their subscripted form by that
    /// parser, but rewriting the bare token here is harmless and lets the same lexical
    /// pass handle both `List` and `List[T]`.
    fn is_shadowable_annotation_name(name: &str) -> bool {
        matches!(
            name,
            "Any"
                | "Annotated"
                | "Array"
                | "Callable"
                | "Collection"
                | "Dict"
                | "Ellipsis"
                | "FrozenSet"
                | "Iterable"
                | "Iterator"
                | "List"
                | "Mapping"
                | "NoneType"
                | "Optional"
                | "Sequence"
                | "Set"
                | "Tuple"
                | "Type"
                | "Union"
                | "bool"
                | "bytearray"
                | "bytes"
                | "callable"
                | "capsule"
                | "cfunction"
                | "code"
                | "complex"
                | "dict"
                | "float"
                | "frame"
                | "frozenset"
                | "function"
                | "int"
                | "list"
                | "module"
                | "set"
                | "slice"
                | "str"
                | "super"
                | "timedelta"
                | "traceback"
                | "tuple"
                | "type"
        ) || crate::config::FORBIDDEN_TYPE_NAMES.contains(&name)
    }

    /// Return the parser's canonical spelling for a known exact Python type.
    ///
    /// The spelling is derived from object identity rather than the global's name, so
    /// aliases such as `List = list` and `Sequence = list` retain the actual `list[T]`
    /// semantics instead of being mistaken for either a typing alias or a local class.
    fn exact_builtin_annotation_name(
        value: &Bound<'_, pyo3::types::PyAny>,
    ) -> Option<&'static str> {
        let value = value.cast::<PyType>().ok()?;
        let py = value.py();
        macro_rules! exact {
            ($typ:ty, $name:literal) => {
                if value.is(PyType::new::<$typ>(py)) {
                    return Some($name);
                }
            };
        }
        exact!(pyo3::types::PyBool, "bool");
        exact!(pyo3::types::PyByteArray, "bytearray");
        exact!(pyo3::types::PyBytes, "bytes");
        exact!(pyo3::types::PyComplex, "complex");
        exact!(pyo3::types::PyDict, "dict");
        exact!(pyo3::types::PyEllipsis, "Ellipsis");
        exact!(pyo3::types::PyFloat, "float");
        exact!(pyo3::types::PyFrozenSet, "frozenset");
        exact!(pyo3::types::PyInt, "int");
        exact!(pyo3::types::PyList, "list");
        exact!(pyo3::types::PyNone, "NoneType");
        exact!(pyo3::types::PySet, "set");
        exact!(pyo3::types::PySlice, "slice");
        exact!(pyo3::types::PyString, "str");
        exact!(pyo3::types::PyTuple, "tuple");
        exact!(pyo3::types::PyType, "type");
        exact!(pyo3::types::PyCapsule, "capsule");
        exact!(pyo3::types::PyCFunction, "cfunction");
        #[cfg(not(Py_LIMITED_API))]
        exact!(pyo3::types::PyCode, "code");
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        exact!(pyo3::types::PyFrame, "frame");
        #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
        exact!(pyo3::types::PyFunction, "function");
        exact!(pyo3::types::PyModule, "module");
        #[cfg(not(PyPy))]
        exact!(pyo3::types::PySuper, "super");
        exact!(pyo3::types::PyTraceback, "traceback");
        #[cfg(not(Py_LIMITED_API))]
        exact!(pyo3::types::PyDelta, "timedelta");
        None
    }

    /// Return the stable qualified spelling for a genuine same-named typing export.
    fn exact_typing_annotation_path(
        name: &str,
        value: &Bound<'_, pyo3::types::PyAny>,
    ) -> Option<String> {
        let module = value
            .getattr(pyo3::intern!(value.py(), "__module__"))
            .ok()?
            .extract::<String>()
            .ok()?;
        let qualname = value
            .getattr(pyo3::intern!(value.py(), "__qualname__"))
            .ok()
            .and_then(|qualname| qualname.extract::<String>().ok());
        // Python 3.8's canonical typing aliases expose `__module__` but not
        // `__qualname__`. When a qualified name is present, it must still agree with
        // the globals-dict spelling before the identity check below can succeed.
        if !matches!(module.as_str(), "typing" | "typing_extensions")
            || qualname.as_deref().is_some_and(|qualname| qualname != name)
        {
            return None;
        }

        // Metadata alone is writable on arbitrary Python objects. Require identity with
        // the same-named export in the already-loaded canonical module too. Combining
        // both checks rejects a local object merely installed into `typing` as well as a
        // local object that only spoofs `__module__`/`__qualname__`.
        let py = value.py();
        // SAFETY: `PyImport_GetModuleDict` returns the interpreter-owned, non-null
        // borrowed modules dictionary while `py` is attached. `Bound` acquires its own
        // reference, and the checked casts protect both concrete wrappers.
        let modules = unsafe { Bound::from_borrowed_ptr(py, pyo3::ffi::PyImport_GetModuleDict()) };
        let modules = modules.cast_into::<PyDict>().ok()?;
        let canonical_module = modules.get_item(&module).ok().flatten()?;
        let canonical_module = canonical_module.cast_into::<PyModule>().ok()?;
        canonical_module
            .dict()
            .get_item(name)
            .ok()
            .flatten()
            .filter(|canonical| value.is(canonical))
            .map(|_| format!("{module}.{name}"))
    }

    /// Construct a [`Function`] from the generic IR with zero `pyo3` usage.
    ///
    /// `typ` is the already-resolved [`FunctionType`] (the caller knows the owning
    /// class, if any). Parameters are converted purely from strings and then run
    /// through the exact same [`Self::finalize_parameters`] logic as [`Self::parse`],
    /// so the output is byte-identical to the live path for an equivalent signature.
    pub(crate) fn from_ir(
        _cfg: &Config,
        ir: &crate::schema::FunctionIr,
        mut typ: FunctionType,
        diagnostics: &mut Vec<DomainDiagnostic>,
        local_annotation_types: &super::IrAnnotationTypes,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let docstring = ir.docstring.clone();

        // Reject malformed method IR before shared finalization can strip an ordinary
        // argument. Instance methods, constructors, and callables carry one explicit
        // positional `self`/`cls` receiver in IR. Class methods instead mirror Python's
        // bound signature, where the implicit class receiver is already absent.
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
            ..
        } = &typ
        {
            match ir.params.first() {
                None => {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver but declares no parameters; its leading \
                         'self'/'cls' parameter is missing from the IR",
                        ir.name
                    )));
                }
                Some(receiver) if !matches!(receiver.name.as_str(), "self" | "cls") => {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver and requires a leading receiver named \
                         'self' or 'cls', found '{}'",
                        ir.name, receiver.name
                    )));
                }
                Some(receiver)
                    if !matches!(
                        receiver.kind,
                        crate::schema::ParameterKindIr::PositionalOnly
                            | crate::schema::ParameterKindIr::PositionalOrKeyword
                    ) =>
                {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver; receiver must be positional-only or \
                         positional-or-keyword, found {:?}",
                        ir.name, receiver.kind
                    )));
                }
                Some(_) => {}
            }
        }
        let mut observations = Vec::new();
        let mut parameters = ir
            .params
            .iter()
            .map(|param| {
                let kind = ParameterKind::from_ir(param.kind);
                let mut parse_facts = ParseFacts::default();
                // Variadic parameters carry a kind-fixed synthetic annotation in
                // `Self::parse`; force the same here so the IR path stays byte-identical
                // (an omitted `*args`/`**kwargs` annotation must not fall through to the
                // string parser, which would yield a non-`PyTuple`/`PyDict` type).
                let annotation = match kind {
                    ParameterKind::VarPositional => Type::PyTuple(vec![Type::Unknown]),
                    ParameterKind::VarKeyword => Type::Optional(Box::new(Type::PyDict {
                        key_type: Box::new(Type::Unknown),
                        value_type: Box::new(Type::Unknown),
                    })),
                    _ => Self::parse_ir_annotation_with_facts(
                        &param.annotation,
                        local_annotation_types,
                        &mut parse_facts,
                    )?,
                };
                observations.push(ParameterObservation {
                    python_name: param.name.clone(),
                    kind,
                    has_default: param.has_default,
                    annotation: Self::ir_annotation_observation(
                        &param.annotation,
                        &annotation,
                        matches!(
                            kind,
                            ParameterKind::VarPositional | ParameterKind::VarKeyword
                        ),
                        parse_facts,
                        facts.literal_union_normalization(),
                    ),
                });
                Result::Ok(Parameter {
                    name: Ident::from_py(&param.name),
                    kind,
                    annotation,
                    has_default: param.has_default,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let mut parse_facts = ParseFacts::default();
        let return_annotation = Self::parse_ir_annotation_with_facts(
            &ir.return_type,
            local_annotation_types,
            &mut parse_facts,
        )?;
        let return_observation = Self::ir_annotation_observation(
            &ir.return_type,
            &return_annotation,
            false,
            parse_facts,
            facts.literal_union_normalization(),
        );
        let async_constructor = matches!(
            &typ,
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            }
        );
        if async_constructor
            && facts
                .get_async_callable(&name.to_py(), crate::annotation::AsyncRole::Callable)
                .is_some()
        {
            facts.remove_async_callable(&name.to_py(), crate::annotation::AsyncRole::Callable);
            crate::report::warn(
                diagnostics,
                "async_constructor_unsupported",
                name.to_py(),
                "async task adapters are unavailable for constructors because their Rust ABI returns the constructed wrapper, not a coroutine handle",
            );
        } else if let Some(mut async_fact) = facts
            .get_async_callable(&name.to_py(), crate::annotation::AsyncRole::Callable)
            .cloned()
        {
            if let Some(spelling) = async_fact.source_spelling.as_deref() {
                let mut awaited_parse_facts = ParseFacts::default();
                let awaited_type = Self::parse_ir_annotation_with_facts(
                    spelling,
                    local_annotation_types,
                    &mut awaited_parse_facts,
                )?;
                async_fact.observation = Self::ir_annotation_observation(
                    spelling,
                    &awaited_type,
                    false,
                    awaited_parse_facts,
                    facts.literal_union_normalization(),
                );
                if facts.typed_numpy_normalization() {
                    if let AnnotationObservation::Declared {
                        typed_numpy_spelling,
                        ..
                    } = &mut async_fact.observation
                    {
                        *typed_numpy_spelling = Some(spelling.to_owned());
                    }
                }
                async_fact.awaited_type = awaited_type;
            }
            facts.record_async_callable(async_fact);
        }

        // Run the SAME post-extraction parameter finalize/validate logic as `parse` and
        // retain its diagnostics in the owning module's generation report.
        let origins = Self::finalize_parameters(&mut parameters, &mut typ, &name, diagnostics);

        let function = Self {
            name,
            typ,
            parameters,
            return_annotation,
            docstring,
        };
        function.record_annotations(facts, true, observations, return_observation, origins);
        Ok(function)
    }

    /// Preserve each selected IR owner even when its authored callable spelling is short.
    pub(crate) fn retain_selected_ir_observation(&self, owner: &Path, facts: &mut AnnotationFacts) {
        if !facts.retain_ir_selection {
            return;
        }
        let path = self.name.to_py();
        let qualified = if path.contains('.') {
            path.clone()
        } else {
            owner.concat(&self.name).to_py()
        };
        let kind = match self.typ {
            FunctionType::Function => CallableKind::Function,
            FunctionType::Method { .. } => CallableKind::Method,
            FunctionType::Closure => CallableKind::Closure,
        };
        facts.qualify_ir_callable(&path, qualified, kind);
    }

    pub(crate) fn ir_annotation_observation(
        spelling: &str,
        parsed: &Type,
        not_lowered: bool,
        parse_facts: ParseFacts,
        literal_unions: bool,
    ) -> AnnotationObservation {
        if spelling.is_empty() {
            AnnotationObservation::Absent
        } else {
            let (literal_union_spelling, literal_union_fallback) = if literal_unions {
                match crate::typing::literal_union::parse_static(spelling) {
                    Ok(plan) if plan.uses_helper() => (Some(spelling.to_owned()), None),
                    Ok(_) => (None, None),
                    Err(reason)
                        if crate::typing::literal_union::is_candidate_spelling(spelling) =>
                    {
                        (Some(spelling.to_owned()), Some(reason))
                    }
                    Err(_) => (None, None),
                }
            } else {
                (None, None)
            };
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some(spelling.to_owned()),
                typed_numpy_spelling: None,
                literal_union_spelling,
                literal_union_fallback,
                outcome: if not_lowered {
                    AnnotationOutcome::NotLowered
                } else if matches!(parsed, Type::Unknown) {
                    AnnotationOutcome::Unmapped
                } else {
                    AnnotationOutcome::Parsed
                },
                parse_facts,
            }
        }
    }

    /// Parse an external-IR annotation after qualifying direct local types that collide
    /// with parser-reserved builtin/typing spellings.
    ///
    /// A schema module can define `pkg.Type` and annotate `Type[int, str]`; that is a
    /// parameterized local class, not malformed `typing.Type`. The live path resolves
    /// the same ambiguity from the function's globals. External IR instead provides a
    /// deterministic name map assembled by [`super::Module::from_ir_in_schema`].
    pub(crate) fn forced_custom_ir_annotation(path: &str) -> String {
        format!("{IR_FORCED_CUSTOM_PREFIX}{path}")
    }

    fn restore_forced_custom_ir_annotations(annotation: Type) -> Type {
        match annotation {
            Type::Other(name) => Type::Other(
                name.strip_prefix(IR_FORCED_CUSTOM_PREFIX)
                    .unwrap_or(&name)
                    .to_owned(),
            ),
            Type::Optional(inner) => {
                Type::Optional(Box::new(Self::restore_forced_custom_ir_annotations(*inner)))
            }
            Type::Union(types) => Type::Union(
                types
                    .into_iter()
                    .map(Self::restore_forced_custom_ir_annotations)
                    .collect(),
            ),
            Type::Collection(inner) => {
                Type::Collection(Box::new(Self::restore_forced_custom_ir_annotations(*inner)))
            }
            Type::FixedArray(inner, dimensions) => Type::FixedArray(
                Box::new(Self::restore_forced_custom_ir_annotations(*inner)),
                dimensions,
            ),
            Type::PyDict {
                key_type,
                value_type,
            } => Type::PyDict {
                key_type: Box::new(Self::restore_forced_custom_ir_annotations(*key_type)),
                value_type: Box::new(Self::restore_forced_custom_ir_annotations(*value_type)),
            },
            Type::PyFrozenSet(inner) => {
                Type::PyFrozenSet(Box::new(Self::restore_forced_custom_ir_annotations(*inner)))
            }
            Type::PyList(inner) => {
                Type::PyList(Box::new(Self::restore_forced_custom_ir_annotations(*inner)))
            }
            Type::PySet(inner) => {
                Type::PySet(Box::new(Self::restore_forced_custom_ir_annotations(*inner)))
            }
            Type::PyTuple(types) => Type::PyTuple(
                types
                    .into_iter()
                    .map(Self::restore_forced_custom_ir_annotations)
                    .collect(),
            ),
            Type::PyFunction {
                param_types,
                return_annotation,
            } => Type::PyFunction {
                param_types: param_types
                    .into_iter()
                    .map(Self::restore_forced_custom_ir_annotations)
                    .collect(),
                return_annotation: Box::new(Self::restore_forced_custom_ir_annotations(
                    *return_annotation,
                )),
            },
            annotation => annotation,
        }
    }

    pub(crate) fn parse_ir_annotation(
        annotation: &str,
        local_annotation_types: &super::IrAnnotationTypes,
    ) -> Result<Type> {
        Self::parse_ir_annotation_with_facts(
            annotation,
            local_annotation_types,
            &mut ParseFacts::default(),
        )
    }

    pub(crate) fn parse_ir_annotation_with_facts(
        annotation: &str,
        local_annotation_types: &super::IrAnnotationTypes,
        parse_facts: &mut ParseFacts,
    ) -> Result<Type> {
        let bytes = annotation.as_bytes();
        let mut rewritten = String::with_capacity(annotation.len());
        let mut index = 0;
        let mut previous_character = None;
        let mut previous_non_whitespace = None;
        let mut changed = false;
        let continues_identifier = |character: char| {
            character == '_' || character.is_alphanumeric() || !character.is_ascii()
        };
        let continues_qualified_path =
            |character: char| character == '.' || continues_identifier(character);
        while index < bytes.len() {
            // Only candidates whose own first byte matches can apply here, so the
            // prepared table hands back exactly that bucket, still longest-first.
            let mapped = local_annotation_types
                .candidates_starting_with(bytes[index])
                .iter()
                .find(|(path, _)| {
                    if !annotation[index..].starts_with(path.as_str())
                        || previous_character.is_some_and(continues_qualified_path)
                    {
                        return false;
                    }
                    let remaining = &annotation[index + path.len()..];
                    if path.ends_with('.') {
                        remaining.chars().next().is_some_and(continues_identifier)
                    } else {
                        !remaining
                            .chars()
                            .next()
                            .is_some_and(continues_qualified_path)
                    }
                });
            if let Some((path, replacement)) = mapped {
                rewritten.push_str(replacement);
                changed = true;
                index += path.len();
                previous_character = path.chars().last();
                previous_non_whitespace = path.chars().last();
                continue;
            }

            if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let token = &annotation[start..index];
                let joined_to_left_identifier =
                    previous_character.is_some_and(continues_identifier);
                let joined_to_right_identifier = annotation[index..]
                    .chars()
                    .next()
                    .is_some_and(continues_identifier);
                let followed_by_qualification = annotation[index..]
                    .chars()
                    .find(|character| !character.is_whitespace())
                    == Some('.');
                let is_unqualified_token = previous_non_whitespace != Some('.')
                    && !followed_by_qualification
                    && !joined_to_left_identifier
                    && !joined_to_right_identifier;
                let replacement = is_unqualified_token
                    .then(|| local_annotation_types.get(token))
                    .flatten();
                if let Some(replacement) = replacement {
                    rewritten.push_str(replacement);
                    changed = true;
                } else {
                    rewritten.push_str(token);
                }
                previous_character = token.chars().last();
                previous_non_whitespace = token.chars().last();
            } else {
                let character = annotation[index..]
                    .chars()
                    .next()
                    .unwrap_or_else(|| unreachable!());
                rewritten.push(character);
                index += character.len_utf8();
                previous_character = Some(character);
                if !character.is_whitespace() {
                    previous_non_whitespace = Some(character);
                }
            }
        }

        Type::parse_str(if changed { &rewritten } else { annotation }, parse_facts)
            .map(Self::restore_forced_custom_ir_annotations)
            .map_err(|error| {
                if !changed {
                    return error;
                }
                let detail = match error {
                    crate::PyBindgenError::CodegenError(detail) => detail,
                    other => other.to_string(),
                }
                .replace(IR_FORCED_CUSTOM_PREFIX, "")
                .replace('\0', "\\0");
                crate::PyBindgenError::CodegenError(format!(
                    "Invalid external-IR annotation {annotation:?}: {detail}"
                ))
            })
    }

    /// Shared post-extraction parameter finalize/validate logic used by both
    /// [`Self::parse`] (live introspection) and [`Self::from_ir`] (external IR).
    ///
    /// This is pure string/struct logic with zero `pyo3` usage; the live-only
    /// method-type *inference* (which probes Python) stays in [`Self::parse`].
    fn finalize_parameters(
        parameters: &mut Vec<Parameter>,
        typ: &mut FunctionType,
        name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
    ) -> Vec<Option<usize>> {
        let mut origins = (0..parameters.len()).map(Some).collect::<Vec<_>>();
        // A parameter literally named `_` must be RETAINED, not dropped: dropping
        // it before the receiver strip and positional emission shifts every subsequent
        // parameter's index, breaking positional call arity. Give each a distinct
        // synthetic name (`_arg{N}`) so it occupies its real position while remaining a
        // valid, non-clashing Rust identifier. Renaming (rather than stripping) here also
        // keeps the leading-receiver logic below correct, since the receiver is never a
        // `_` parameter.
        // Names already used by real (non-`_`) parameters, so a synthetic name can
        // never collide with one — e.g. a signature mixing `_` with a real parameter
        // literally named `_arg1` (both would otherwise become `_arg1` → E0415).
        let mut taken: rustc_hash::FxHashSet<String> = parameters
            .iter()
            .filter(|p| p.name.as_rs() != "r#_")
            .map(|p| p.name.as_rs().to_string())
            .collect();
        for (index, param) in parameters.iter_mut().enumerate() {
            if param.name.as_rs() == "r#_" {
                let mut candidate = format!("_arg{index}");
                while !taken.insert(candidate.clone()) {
                    candidate.push('_');
                }
                // Keep the real Python name (`_`) reachable via `as_py()` -- it is the
                // actual keyword Python expects at the call site for a keyword-only
                // parameter -- while only the Rust-side binding identifier becomes the
                // synthetic, collision-free name. `Ident::from_rs` would clobber both
                // spellings with the synthetic name, so a keyword-only `_` parameter
                // would be sent to Python under the wrong keyword (raising
                // `TypeError: unexpected keyword argument`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }

        // Infer only genuinely unresolved methods. Explicit static/class methods may
        // legally name their first ordinary parameter `self`; descriptor inspection or
        // external IR already proved their method kind, so the spelling must not
        // override that stronger evidence.
        match &*typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
                ..
            } => {}
            FunctionType::Method {
                class_path,
                typ: MethodType::Unknown,
            } => {
                let class_path = class_path.clone();
                let first_parameter_is_positional = parameters.first().is_some_and(|parameter| {
                    matches!(
                        parameter.kind,
                        ParameterKind::PositionalOnly | ParameterKind::PositionalOrKeyword
                    )
                });
                match parameters.first().map(|p| p.name.as_rs()) {
                    // A leading `self` receiver -> instance method; the shared
                    // receiver-strip below removes it.
                    Some("r#self") if first_parameter_is_positional => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::InstanceMethod,
                        };
                    }
                    // A leading class/metaclass receiver -> class method by convention.
                    // `cls` is the ordinary spelling; `mcs`/`mcls`/`metacls` are the
                    // conventional metaclass-method receivers (e.g. stdlib
                    // `enum.EnumMeta`). Unlike a genuine `ClassMethod` (whose bound
                    // signature already omits the implicit class receiver), this one
                    // carries an explicit receiver parameter that must be stripped here.
                    // Classifying it as a static method instead -- the previous behavior
                    // -- would forward the receiver to Python as an ordinary positional
                    // argument, so every call would raise `TypeError` from the duplicated
                    // class receiver.
                    Some("cls" | "mcs" | "mcls" | "metacls") if first_parameter_is_positional => {
                        parameters.remove(0);
                        origins.remove(0);
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::ClassMethod,
                        };
                    }
                    _ => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::StaticMethod,
                        };
                    }
                }
            }
            FunctionType::Method { .. } => {}
            FunctionType::Function | FunctionType::Closure => {
                if parameters.first().map(|p| p.name.as_rs()) == Some("r#self") {
                    if [
                        ParameterKind::PositionalOnly,
                        ParameterKind::PositionalOrKeyword,
                    ]
                    .contains(&parameters[0].kind)
                    {
                        crate::report::warn(
                            diagnostics,
                            "function_self_parameter_renamed",
                            name.to_py(),
                            format!(
                                "Function '{name}' has the first parameter named 'self', but is not marked as a method. The parameter is renamed to '__unknown_self__'."
                            ),
                        );
                        // Route the rename through the same collision-avoiding
                        // allocation as the `_` -> `_arg{N}` branch above. A parameter
                        // literally named `__unknown_self__` alongside this renamed
                        // receiver would otherwise share the binding `p___unknown_self__`
                        // (E0415: identifier bound more than once). `taken` already holds
                        // every other parameter's Rust name; the un-collided common case
                        // keeps the name `__unknown_self__` verbatim.
                        let mut candidate = String::from("__unknown_self__");
                        while !taken.insert(candidate.clone()) {
                            candidate.push('_');
                        }
                        parameters[0].name = Ident::from_rs(&candidate);
                        parameters[0].annotation = Type::Unknown;
                    } else {
                        crate::report::warn(
                            diagnostics,
                            "function_self_parameters_replaced",
                            name.to_py(),
                            format!(
                                "Function '{name}' has the first parameter named 'self', but is not marked as a method. All parameters are replaced with '*args' and '**kwargs'."
                            ),
                        );
                        *parameters = vec![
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
                        ];
                        origins = vec![None; parameters.len()];
                    }
                }
            }
        }

        // Hack: Reassign InstanceMethod with no parameter to StaticMethod
        // This should not be necessary as every InstanceMethod should have at least one parameter (self), but it does for certain complex Python modules
        if let FunctionType::Method {
            class_path,
            typ: MethodType::InstanceMethod,
        } = &*typ
        {
            if parameters.is_empty() {
                let class_path = class_path.clone();
                crate::report::warn(
                    diagnostics,
                    "method_static_fallback",
                    name.to_py(),
                    format!(
                        "Method '{name}' is marked as an instance method, but has no parameters. Changed to static method.",
                    ),
                );
                *typ = FunctionType::Method {
                    class_path,
                    typ: MethodType::StaticMethod,
                };
            }
        }

        // Skip the first parameter if it's an instance method (or `__init__`/`__call__`)
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
            ..
        } = &*typ
        {
            // Guard against malformed IR: a constructor/callable declared with no
            // parameters (the live path always includes the receiver) must not panic on
            // `Vec::remove(0)`.
            if !parameters.is_empty() {
                parameters.remove(0);
                origins.remove(0);
            }
        }

        // A remaining `self` is ambiguous only after stripping a receiver. Static and
        // class methods may legally use that spelling for an ordinary argument; their
        // generated Rust argument is prefixed with `p_` and remains valid.
        if matches!(
            &*typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
                ..
            }
        ) && parameters
            .iter()
            .any(|param| param.name.as_rs() == "r#self")
        {
            crate::report::warn(
                diagnostics,
                "method_self_parameters_replaced",
                name.to_py(),
                format!(
                    "Method '{name}' has a non-first parameter named 'self'. All parameters are replaced with '*args' and '**kwargs'.",
                ),
            );
            *parameters = vec![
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
            ];
            origins = vec![None; parameters.len()];
        }

        // Final pass, deliberately last: it must observe the parameter list exactly as
        // emitted, i.e. after the `_` -> `_arg{N}` renames, the `__unknown_self__`
        // rename, the leading-receiver strip and both wholesale `*args`/`**kwargs`
        // replacements above.
        //
        // rustc canonicalizes identifiers to NFC, so two parameters whose Rust spellings
        // differ only by Unicode normalization (`é` U+00E9 vs `e` + U+0301) bind the one
        // identifier `p_é` twice -> E0415 "identifier bound more than once". Real Python
        // source cannot produce such a pair (CPython NFKC-normalizes identifiers at
        // compile time, PEP 3131) and the external-IR path already rejects it in
        // `schema_validation::validate_function_parameters`, but a hand-assigned
        // `__signature__` can: `inspect.Parameter` validates its name with
        // `str.isidentifier()` alone, which does not normalize. Rename the later member
        // of each canonical collision so every binding stays unique.
        //
        // `canonical_rust_name` is the identity on ASCII, so an ASCII-only signature --
        // every real target -- allocates the same names it always did and the emitted
        // bytes are unchanged. The set is kept SEPARATE from `taken` above on purpose:
        // `canonical_rust_name` also strips `r#`, which would merge `r#self` into `self`
        // and perturb the existing `_arg{N}`/`__unknown_self__` allocation.
        let mut canonical_bindings: rustc_hash::FxHashSet<String> =
            rustc_hash::FxHashSet::default();
        for param in parameters.iter_mut() {
            let mut candidate = param_binding_suffix(&param.name).to_owned();
            let mut renamed = false;
            // Append to the `r#`-STRIPPED suffix, never to `as_rs()`: `r#self` + `_`
            // would yield `r#self_`, a raw spelling of a non-keyword, which is a
            // different identifier again and merely relocates the collision.
            while !canonical_bindings.insert(super::naming::canonical_rust_name(&format!(
                "p_{candidate}"
            ))) {
                candidate.push('_');
                renamed = true;
            }
            if renamed {
                crate::report::warn(
                    diagnostics,
                    "function_parameter_binding_collision",
                    name.to_py(),
                    format!(
                        "Function '{name}' has parameters whose Rust bindings collide after Unicode normalization; parameter '{}' is bound as 'p_{candidate}'.",
                        param.name.as_py(),
                    ),
                );
                // Only the Rust-side spelling changes: `as_py()` must keep the exact
                // Python name, which is the keyword actually sent at the call site for a
                // keyword-only parameter (the same reason the `_` -> `_arg{N}` rename
                // above uses `with_rs_override` rather than `Ident::from_rs`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }
        origins
    }

    /// Whether this function's signature (parameters or return) references a
    /// collection-protocol type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_collection(&self) -> bool {
        self.return_annotation.mentions_collection()
            || self
                .parameters
                .iter()
                .any(|param| param.annotation.mentions_collection())
    }

    /// Allocate the ordinary callable name without lowering its annotations.
    /// Builder planning and real emission share this exact routine.
    pub(crate) fn allocate_names(
        &self,
        name_allocator: &mut super::naming::NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportMode,
    ) -> Result<Option<(syn::Ident, syn::Ident)>> {
        self.allocate_names_with_override(name_allocator, diagnostics, import_mode, None)
    }

    pub(crate) fn allocate_names_with_override(
        &self,
        name_allocator: &mut super::naming::NameAllocator,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportMode,
        rust_name_override: Option<&syn::Ident>,
    ) -> Result<Option<(syn::Ident, syn::Ident)>> {
        if let Some(ident) = rust_name_override {
            name_allocator.reserve_ident(ident);
            return Ok(Some((ident.clone(), ident.clone())));
        }
        let function_ident: syn::Ident = {
            let name = self.name.name();
            if let Some(ident) =
                super::naming::rust_ident(name, super::naming::SymbolKind::Function)
            {
                if matches!(self.typ, FunctionType::Function | FunctionType::Closure)
                    && name_allocator.is_generated(name)
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "function_generated_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Function '{}' conflicts with generated module support. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else if matches!(self.typ, FunctionType::Method { .. })
                    && (super::naming::conflicts_with_inherent_class_method(name)
                        || (import_mode.uses_dedup_model()
                            && super::naming::conflicts_with_root_trait_method(name)))
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "method_inherent_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Method '{}' conflicts with the generated inherent class API. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else {
                    if TryInto::<syn::Ident>::try_into(name).is_err() {
                        crate::report::warn(
                            diagnostics,
                            "function_invalid_ident_renamed",
                            self.name.to_py(),
                            format!(
                                "Function '{}' is an invalid Rust ident for a function name. Renamed to '{}'.",
                                self.name,
                                self.name
                                    .parent()
                                    .unwrap_or_default()
                                    .join(&Ident::from_rs(&ident.to_string()).into())
                            ),
                        );
                    }
                    ident
                }
            } else {
                crate::report::warn(
                    diagnostics,
                    "function_invalid_ident_skipped",
                    self.name.to_py(),
                    format!(
                        "Function '{}' is an invalid Rust ident for a function name. Renaming failed. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(None);
            }
        };
        let method_ident = match self.typ {
            FunctionType::Method {
                typ: MethodType::Callable,
                ..
            } => name_allocator.allocate("call"),
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            } => name_allocator.allocate("new"),
            _ => function_ident.clone(),
        };
        if !matches!(
            self.typ,
            FunctionType::Method {
                typ: MethodType::Unknown,
                ..
            }
        ) {
            name_allocator.record_resolution(self.name.name(), &method_ident);
        }
        Ok(Some((function_ident, method_ident)))
    }

    pub(crate) fn generate(
        &self,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &super::LocalTypes,
        diagnostics: &mut Vec<DomainDiagnostic>,
        import_mode: &ImportMode,
        policy: FunctionGenerationPolicy<'_>,
    ) -> Result<FunctionImplementation> {
        let FunctionGenerationPolicy {
            call_builders,
            explicit_none,
            observations,
            signature_ordinal,
            rust_name_override,
            async_return_handle,
        } = policy;
        let mut impl_fn = proc_macro2::TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function signature
        let Some((function_ident, method_ident)) = self.allocate_names_with_override(
            name_allocator,
            diagnostics,
            import_mode,
            rust_name_override.as_ref(),
        )?
        else {
            return Ok(FunctionImplementation::empty_function());
        };
        let param_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        // Lower each parameter once, then derive preprocessing from that finalized
        // decision. Re-resolving the original annotation here can cross a selected
        // alias/namespace boundary and leave the body conversion inconsistent with
        // the emitted signature.
        let param_types: Vec<_> = self
            .parameters
            .iter()
            .map(|param| {
                let observation = observations.and_then(|observed| {
                    observed
                        .bindings
                        .iter()
                        .find(|binding| binding.rust_name == param.name.as_rs())
                        .and_then(|binding| binding.original)
                        .and_then(|index| observed.parameters.get(index))
                        .map(|parameter| &parameter.annotation)
                });
                let none_value = observation
                    .is_some_and(crate::annotation::AnnotationFacts::is_none_value_declaration);
                let declared = explicit_none
                    && (none_value
                        || (matches!(&param.annotation, Type::PyNone)
                            && observation.is_some_and(
                                crate::annotation::AnnotationFacts::is_parsed_declaration,
                            )));
                let typed_numpy_spelling =
                    observation.and_then(crate::annotation::AnnotationFacts::typed_numpy_spelling);
                let literal_union_spelling = observation
                    .and_then(crate::annotation::AnnotationFacts::literal_union_spelling);
                let literal_union_fallback = observation
                    .and_then(crate::annotation::AnnotationFacts::literal_union_fallback);
                let annotation = if none_value {
                    Type::PyNone
                } else if local_types.typed_numpy() {
                    typed_numpy_spelling.map_or_else(
                        || param.annotation.clone(),
                        |spelling| {
                            Type::from_typed_numpy_spelling(spelling)
                                .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                        },
                    )
                } else {
                    param.annotation.clone()
                };
                if let Some(spelling) = literal_union_spelling.filter(|spelling| {
                    local_types.literal_unions_enabled()
                        && !literal_spelling_has_local_shadow(spelling, local_types)
                }) {
                    match crate::typing::literal_union::parse_static(spelling) {
                        Ok(plan) if plan.uses_helper() => {
                            let ident = local_types
                                .literal_union_helper(plan.clone())
                                .expect("enabled literal unions allocate a module helper");
                            annotation.into_rs_literal_union_observed(
                                local_types,
                                &ident,
                                &plan,
                                true,
                            )
                        }
                        Err(reason) => {
                            let lowered = if declared {
                                annotation
                                    .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                            } else {
                                annotation.into_rs_borrowed_observed(local_types)
                            };
                            Type::mark_literal_union_fallback(lowered, reason)
                        }
                        Ok(_) => {
                            if declared {
                                annotation
                                    .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                            } else {
                                annotation.into_rs_borrowed_observed(local_types)
                            }
                        }
                    }
                } else if local_types.literal_unions_enabled() {
                    if let Some(reason) = literal_union_fallback {
                        let lowered = if declared {
                            annotation
                                .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                        } else {
                            annotation.into_rs_borrowed_observed(local_types)
                        };
                        Type::mark_literal_union_fallback(lowered, reason)
                    } else if declared {
                        annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
                    } else {
                        annotation.into_rs_borrowed_observed(local_types)
                    }
                } else if declared {
                    annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
                } else {
                    annotation.into_rs_borrowed_observed(local_types)
                }
            })
            .collect();
        let param_preprocessing: Vec<proc_macro2::TokenStream> = self
            .parameters
            .iter()
            .zip(param_idents.iter())
            .zip(param_types.iter())
            .map(|((param, param_ident), lowered)| {
                lowered
                    .decision
                    .preprocess_borrowed(param_ident, param.kind == ParameterKind::VarKeyword)
            })
            .collect();
        let return_none_value = observations.is_some_and(|observed| {
            crate::annotation::AnnotationFacts::is_none_value_declaration(
                &observed.return_annotation,
            )
        });
        let return_observed = observations.map(|observed| &observed.return_annotation);
        let return_declared = explicit_none
            && (return_none_value
                || (matches!(&self.return_annotation, Type::PyNone)
                    && return_observed
                        .is_some_and(crate::annotation::AnnotationFacts::is_parsed_declaration)));
        let typed_numpy_spelling =
            return_observed.and_then(crate::annotation::AnnotationFacts::typed_numpy_spelling);
        let literal_union_spelling =
            return_observed.and_then(crate::annotation::AnnotationFacts::literal_union_spelling);
        let literal_union_fallback =
            return_observed.and_then(crate::annotation::AnnotationFacts::literal_union_fallback);
        let return_annotation = if async_return_handle {
            Type::PyAny
        } else if return_none_value {
            Type::PyNone
        } else if local_types.typed_numpy() {
            typed_numpy_spelling.map_or_else(
                || self.return_annotation.clone(),
                |spelling| {
                    Type::from_typed_numpy_spelling(spelling)
                        .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                },
            )
        } else {
            self.return_annotation.clone()
        };
        let return_is_none = matches!(&return_annotation, Type::PyNone);
        let return_type = if let Some(spelling) = literal_union_spelling.filter(|spelling| {
            local_types.literal_unions_enabled()
                && !literal_spelling_has_local_shadow(spelling, local_types)
        }) {
            match crate::typing::literal_union::parse_static(spelling) {
                Ok(plan) if plan.uses_helper() => {
                    let ident = local_types
                        .literal_union_helper(plan.clone())
                        .expect("enabled literal unions allocate a module helper");
                    return_annotation.into_rs_literal_union_observed(
                        local_types,
                        &ident,
                        &plan,
                        false,
                    )
                }
                Err(reason) => {
                    let lowered = if return_declared {
                        return_annotation
                            .into_rs_owned_observed_with_explicit_none(local_types, true)
                    } else {
                        return_annotation.into_rs_owned_observed(local_types)
                    };
                    Type::mark_literal_union_fallback(lowered, reason)
                }
                Ok(_) => {
                    if return_declared {
                        return_annotation
                            .into_rs_owned_observed_with_explicit_none(local_types, true)
                    } else {
                        return_annotation.into_rs_owned_observed(local_types)
                    }
                }
            }
        } else if local_types.literal_unions_enabled() {
            if let Some(reason) = literal_union_fallback {
                let lowered = if return_declared {
                    return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
                } else {
                    return_annotation.into_rs_owned_observed(local_types)
                };
                Type::mark_literal_union_fallback(lowered, reason)
            } else if return_declared {
                return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
            } else {
                return_annotation.into_rs_owned_observed(local_types)
            }
        } else if return_declared {
            return_annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
        } else {
            return_annotation.into_rs_owned_observed(local_types)
        };
        let fn_contract = match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod,
                ..
            } => {
                quote::quote! {
                    fn #function_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
            FunctionType::Method {
                typ: MethodType::Callable,
                ..
            } => {
                let call_fn_ident = &method_ident;
                quote::quote! {
                    fn #call_fn_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            } => {
                let new_fn_ident = &method_ident;
                quote::quote! {
                    pub fn #new_fn_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<Self>
                }
            }
            _ => {
                quote::quote! {
                    pub fn #function_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
        };
        impl_fn.extend(fn_contract.clone());

        // If the function is a method with `self` as a parameter, extract the Python marker from `self`
        let maybe_extract_py = TokenStream::new();

        // Function body (function dispatcher)
        let function_dispatcher = match &self.typ {
            FunctionType::Function | FunctionType::Closure => {
                import_mode.resolve(&self.name.parent().unwrap_or_else(|| unreachable!()))?
            }
            FunctionType::Method {
                class_path,
                typ: MethodType::ClassMethod | MethodType::StaticMethod | MethodType::Constructor,
            } => import_mode.resolve(class_path)?,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                // External-IR path: the body becomes a trait *default* method, where
                // `Self` is generic, so reach the handle via the synthetic root trait
                // accessor instead of the concrete inherent `self.bind(py)`.
                if import_mode.uses_dedup_model() {
                    quote::quote! {
                        self.__pyo3_obj().bind(py)
                    }
                } else {
                    quote::quote! {
                        self.bind(py)
                    }
                }
            }
            FunctionType::Method {
                typ: MethodType::Unknown,
                ..
            } => {
                crate::report::warn(
                    diagnostics,
                    "method_unknown_type_skipped",
                    self.name.to_py(),
                    format!(
                        "Method '{}' has an unknown type. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(FunctionImplementation::empty_method());
            }
        };
        // The instance/callable dispatcher already evaluates to `&Bound<PyAny>`
        // (`self.bind(py)` / `self.__pyo3_obj().bind(py)`), so the `.as_any()` the call sites
        // would otherwise append is an identity no-op. Only the module/class/static
        // dispatchers -- an imported module or type handle -- need the widening, so apply it
        // once here rather than emitting a redundant `.as_any()` on every instance call.
        let function_dispatcher = if matches!(
            &self.typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            }
        ) {
            function_dispatcher
        } else {
            quote::quote! { #function_dispatcher.as_any() }
        };

        // Function body: positional args
        let positional_args_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .filter(|param| {
                [
                    ParameterKind::PositionalOnly,
                    ParameterKind::PositionalOrKeyword,
                ]
                .contains(&param.kind)
            })
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_positional_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarPositional)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_positional_args =
            !positional_args_idents.is_empty() || var_positional_args_ident.is_some();
        let positional_args = if let Some(var_positional_args_ident) = var_positional_args_ident {
            if positional_args_idents.is_empty() {
                quote::quote! {
                    #var_positional_args_ident
                }
            } else {
                let n_args_fixed = positional_args_idents.len();
                quote::quote! {
                    {
                        let mut __internal__args = Vec::with_capacity(#n_args_fixed + ::pyo3::types::PyTupleMethods::len(#var_positional_args_ident));
                        __internal__args.extend([#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*]);
                        __internal__args.extend(::pyo3::types::PyTupleMethods::iter(#var_positional_args_ident).map(|__internal__arg| __internal__arg.into_any()));
                        ::pyo3::types::PyTuple::new(
                            py,
                            __internal__args,
                        )?
                    }
                }
            }
        } else if positional_args_idents.is_empty() {
            quote::quote! {
                ()
            }
        } else {
            quote::quote! {
                ::pyo3::types::PyTuple::new(
                    py,
                    [#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*],
                )?
            }
        };
        // Function body: keyword args
        let keyword_args: Vec<&Parameter> = self
            .parameters
            .iter()
            .filter(|param| [ParameterKind::KeywordOnly].contains(&param.kind))
            .collect_vec();
        let keyword_args_names: Vec<&str> = keyword_args
            .iter()
            .map(|param| param.name.as_py())
            .collect();
        let keyword_args_idents: Vec<syn::Ident> = keyword_args
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_keyword_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarKeyword)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_keyword_args = !keyword_args_idents.is_empty() || var_keyword_args_ident.is_some();
        let keyword_args = if let Some(var_keyword_args_ident) = var_keyword_args_ident {
            if keyword_args_idents.is_empty() {
                quote::quote! {
                    #var_keyword_args_ident
                }
            } else {
                quote::quote! {
                    {
                        let __internal__kwargs =
                            ::pyo3::types::PyDictMethods::copy(&#var_keyword_args_ident)?;
                        #(
                            if ::pyo3::types::PyDictMethods::contains(
                                &__internal__kwargs,
                                ::pyo3::intern!(py, #keyword_args_names),
                            )? {
                                return ::std::result::Result::Err(
                                    ::pyo3::exceptions::PyTypeError::new_err(
                                        ::std::format!(
                                            "got multiple values for keyword argument '{}'",
                                            #keyword_args_names,
                                        ),
                                    ),
                                );
                            }
                            ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                        )*
                        __internal__kwargs
                    }
                }
            }
        } else if keyword_args_idents.is_empty() {
            quote::quote! {
                ::pyo3::types::PyDict::new(py)
            }
        } else {
            quote::quote! {
                {
                    let __internal__kwargs = ::pyo3::types::PyDict::new(py);
                    #(
                        ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                    )*
                    __internal__kwargs
                }
            }
        };
        // Function body: call
        let call = if let FunctionType::Method {
            typ: MethodType::Constructor | MethodType::Callable,
            ..
        } = &self.typ
        {
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call(#function_dispatcher, #positional_args, Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call1(#function_dispatcher, #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call0(#function_dispatcher)
                }
            }
        } else {
            let method_name = self.name.name().as_py();
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args, Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method1(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method0(#function_dispatcher, ::pyo3::intern!(py, #method_name))
                }
            }
        };

        // PyO3 deliberately has no FromPyObject implementation for unit. Check the
        // Python result directly so only the singleton None is accepted.
        let return_conversion = if return_declared
            && return_is_none
            && !matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::Constructor,
                    ..
                }
            ) {
            quote::quote! {
                let __pyo3_bindgen_result = #call?;
                if ::pyo3::types::PyAnyMethods::is_none(&__pyo3_bindgen_result) {
                    ::std::result::Result::Ok(())
                } else {
                    ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                        "expected Python None for an explicitly declared None return",
                    ))
                }
            }
        } else {
            quote::quote! {
                ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                    &#call?
                )?)
            }
        };
        // Function body
        impl_fn.extend(quote::quote! {
            {
                #maybe_extract_py
                #(#param_preprocessing)*
                #return_conversion
            }
        });

        let forwarder_params = quote::quote! { #(#param_idents: #param_types),* };
        let forwarder_args = quote::quote! { #(#param_idents),* };
        let forwarder_return = return_type.tokens.clone();
        use super::common::function_definition::{MemberKind, Signature, SignatureResult};
        let signature = std::rc::Rc::new(Signature {
            call_builder: call_builders.then(|| super::call_builder::CallShape {
                parameters: self
                    .parameters
                    .iter()
                    .zip(param_preprocessing)
                    .map(
                        |(parameter, preprocessing)| super::call_builder::CallParameter {
                            python_name: parameter.name.as_py().to_owned(),
                            kind: parameter.kind,
                            has_default: parameter.has_default,
                            preprocessing,
                        },
                    )
                    .collect(),
                dispatcher: function_dispatcher,
                method: self.name.name().as_py().to_owned(),
                receiver: matches!(
                    self.typ,
                    FunctionType::Method {
                        typ: MethodType::InstanceMethod | MethodType::Callable,
                        ..
                    }
                ),
                direct: matches!(
                    self.typ,
                    FunctionType::Method {
                        typ: MethodType::Constructor | MethodType::Callable,
                        ..
                    }
                ),
            }),
            member: self.name.clone(),
            kind: MemberKind::Callable(match &self.typ {
                FunctionType::Function => crate::annotation::CallableKind::Function,
                FunctionType::Closure => crate::annotation::CallableKind::Closure,
                FunctionType::Method { .. } => crate::annotation::CallableKind::Method,
            }),
            ident: method_ident.clone(),
            receiver: matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::InstanceMethod | MethodType::Callable,
                    ..
                }
            ),
            signature_ordinal,
            parameters: param_idents.into_iter().zip(param_types).collect(),
            result: if matches!(
                self.typ,
                FunctionType::Method {
                    typ: MethodType::Constructor,
                    ..
                }
            ) {
                SignatureResult::Constructor
            } else {
                SignatureResult::Lowered(return_type)
            },
        });

        Ok(match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                if import_mode.uses_dedup_model() {
                    // External-IR path: the full method (with body) becomes a
                    // default-bodied trait method; the per-type impl stays empty.
                    // The newtype also gets an inherent forwarder to this trait
                    // method, so a call resolves unambiguously regardless of which
                    // ancestor `*Methods` traits the caller has in scope.
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: impl_fn,
                        impl_fn: TokenStream::new(),
                        forwarders: vec![Forwarder {
                            ident: method_ident,
                            params: forwarder_params,
                            args: forwarder_args,
                            ret: forwarder_return,
                            signature: signature.clone(),
                        }],
                        signatures: vec![signature],
                    })
                } else {
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: quote::quote! { #fn_contract ; },
                        impl_fn,
                        forwarders: Vec::new(),
                        signatures: vec![signature],
                    })
                }
            }
            _ => FunctionImplementation::Function(impl_fn, vec![signature]),
        })
    }
}

fn rewrite_numpy_annotation_tokens(
    annotation: &str,
    aliases: &[String],
    members: &[&str],
) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let bytes = annotation.as_bytes();
    let mut output = String::with_capacity(annotation.len());
    let mut index = 0;
    let mut quote = None;
    let mut triple_quote = false;
    let mut changed = false;
    while index < bytes.len() {
        if let Some(delimiter) = quote {
            if bytes[index] == b'\\' {
                let escaped = index + 1;
                let width = annotation[escaped..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                let end = escaped + width;
                output.push_str(&annotation[index..end]);
                index = end;
                continue;
            }
            if bytes[index] == delimiter
                && (!triple_quote || bytes.get(index..index + 3) == Some(&[delimiter; 3]))
            {
                let width = if triple_quote { 3 } else { 1 };
                output.push_str(&annotation[index..index + width]);
                index += width;
                quote = None;
                triple_quote = false;
                continue;
            }
            let width = annotation[index..].chars().next().map_or(1, char::len_utf8);
            output.push_str(&annotation[index..index + width]);
            index += width;
            continue;
        }

        if bytes[index] == b'\'' || bytes[index] == b'"' {
            let delimiter = bytes[index];
            triple_quote = bytes.get(index..index + 3) == Some(&[delimiter; 3]);
            let width = if triple_quote { 3 } else { 1 };
            output.push_str(&annotation[index..index + width]);
            index += width;
            quote = Some(delimiter);
            continue;
        }

        if is_annotation_identifier_start(bytes[index]) {
            let token_start = index;
            index += 1;
            while index < bytes.len() && is_annotation_identifier_continue(bytes[index]) {
                index += 1;
            }
            let token = &annotation[token_start..index];
            let mut member_start = index;
            while bytes.get(member_start).is_some_and(u8::is_ascii_whitespace) {
                member_start += 1;
            }
            if bytes.get(member_start) == Some(&b'.') {
                member_start += 1;
                while bytes.get(member_start).is_some_and(u8::is_ascii_whitespace) {
                    member_start += 1;
                }
                let member_end = (member_start..bytes.len())
                    .find(|&at| !is_annotation_identifier_continue(bytes[at]))
                    .unwrap_or(bytes.len());
                let member = &annotation[member_start..member_end];
                if aliases.iter().any(|alias| alias == token) && members.contains(&member) {
                    output.push_str("numpy.");
                    output.push_str(member);
                    index = member_end;
                    changed = true;
                    continue;
                }
            }
            output.push_str(token);
            continue;
        }

        let width = annotation[index..].chars().next().map_or(1, char::len_utf8);
        output.push_str(&annotation[index..index + width]);
        index += width;
    }
    changed.then_some(output)
}

fn is_annotation_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_annotation_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct Parameter {
    pub(super) name: Ident,
    pub(super) kind: ParameterKind,
    pub(super) annotation: Type,
    pub(super) has_default: bool,
}

impl PartialEq for Parameter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kind == other.kind
            && self.annotation == other.annotation
            && self.has_default == other.has_default
    }
}

impl Eq for Parameter {}

impl std::hash::Hash for Parameter {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.kind.hash(state);
        self.annotation.hash(state);
        self.has_default.hash(state);
    }
}

impl FunctionType {
    /// Resolve a generic [`crate::schema::FunctionKindIr`] into a [`FunctionType`],
    /// supplying the owning class path for methods (ignored for free functions).
    pub(crate) fn from_ir_kind(
        kind: &crate::schema::FunctionKindIr,
        class_path: Option<&Path>,
    ) -> Self {
        use crate::schema::{FunctionKindIr, MethodKindIr};
        match kind {
            FunctionKindIr::Function => Self::Function,
            FunctionKindIr::Closure => Self::Closure,
            FunctionKindIr::Method { method_type } => Self::Method {
                class_path: class_path.cloned().unwrap_or_default(),
                typ: match method_type {
                    MethodKindIr::Instance => MethodType::InstanceMethod,
                    MethodKindIr::Class => MethodType::ClassMethod,
                    MethodKindIr::Static => MethodType::StaticMethod,
                    MethodKindIr::Constructor => MethodType::Constructor,
                    MethodKindIr::Callable => MethodType::Callable,
                    MethodKindIr::Unknown => MethodType::Unknown,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum ParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    VarPositional,
    KeywordOnly,
    VarKeyword,
}

impl TryFrom<u8> for ParameterKind {
    type Error = crate::PyBindgenError;

    fn try_from(kind: u8) -> std::result::Result<Self, Self::Error> {
        match kind {
            0 => Ok(Self::PositionalOnly),
            1 => Ok(Self::PositionalOrKeyword),
            2 => Ok(Self::VarPositional),
            3 => Ok(Self::KeywordOnly),
            4 => Ok(Self::VarKeyword),
            other => Err(crate::PyBindgenError::CodegenError(format!(
                "unsupported Python parameter kind {other} reported by `inspect.Parameter.kind`; \
                 expected 0-4 (positional-only, positional-or-keyword, var-positional, \
                 keyword-only, var-keyword). This can happen with a custom `__signature__`."
            ))),
        }
    }
}

impl ParameterKind {
    /// Map a generic [`crate::schema::ParameterKindIr`] to the internal kind.
    fn from_ir(kind: crate::schema::ParameterKindIr) -> Self {
        use crate::schema::ParameterKindIr;
        match kind {
            ParameterKindIr::PositionalOnly => Self::PositionalOnly,
            ParameterKindIr::PositionalOrKeyword => Self::PositionalOrKeyword,
            ParameterKindIr::VarPositional => Self::VarPositional,
            ParameterKindIr::KeywordOnly => Self::KeywordOnly,
            ParameterKindIr::VarKeyword => Self::VarKeyword,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overload_inspection_preserves_deferred_strings_without_extra_evaluator_calls() {
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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
        let mode = ImportMode::Static([Path::from_py("decision_skipped")].into_iter().collect());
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
                    &mode,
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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

                let chain = Function::signature_annotation_chain(&inspect, &helper, false);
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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

        pyo3::Python::initialize();
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let (worker, observation) = pyo3::Python::attach(|py| {
            let permit = crate::io_utils::acquire_python_runtime(py).unwrap();
            let inspect = py.import(pyo3::intern!(py, "inspect")).unwrap();
            let original = inspect.getattr("iscoroutine").unwrap();
            inspect.delattr("iscoroutine").unwrap();
            let worker = std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                let result = std::panic::catch_unwind(
                    callable_projection_binds_descriptors_like_runtime_special_lookup,
                );
                let _ = finished_tx.send(result.is_ok());
                result
            });
            let observation = py.detach(move || {
                let started = started_rx.recv_timeout(Duration::from_secs(5));
                let finished = finished_rx.recv_timeout(Duration::from_millis(250));
                (started, finished)
            });
            // Restore and release before inspecting the worker's result, including
            // the intentionally failing pre-fix path. No poisoned stdlib escapes.
            inspect.setattr("iscoroutine", original).unwrap();
            drop(permit);
            (worker, observation)
        });
        let result = worker.join().unwrap();
        assert!(observation.0.is_ok(), "fixture worker must start");
        assert!(
            matches!(observation.1, Err(mpsc::RecvTimeoutError::Timeout)),
            "fixture must wait for the runtime permit before reading inspect"
        );
        assert!(result.is_ok(), "fixture must succeed after restoration");
    }

    #[test]
    fn callable_projection_binds_descriptors_like_runtime_special_lookup() {
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
            let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
            let globals = PyDict::new(py);
            let source = std::ffi::CString::new(indoc::indoc! {r#"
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
            "#})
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
            let chain =
                Function::signature_annotation_chain(&inspect, &exact_partial, false).unwrap();
            assert!(
                Function::signature_annotation_globals(&chain).is_some(),
                "partial callable-object annotations must reach the type-owned call globals",
            );

            let endless = globals.get_item("endless").unwrap().unwrap();
            assert!(
                Function::signature_annotation_chain(&inspect, &endless, false).is_none(),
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

        Function::finalize_parameters(
            &mut parameters,
            &mut typ,
            &Path::from_py("pkg.run"),
            &mut diagnostics,
        );

        // The FIRST occurrence always keeps its binding; only later members of a
        // collision are renamed. This pins the rename to signature order.
        assert_eq!(parameters[0].name.as_rs(), first_rs);
        assert_eq!(parameters[1].name.as_rs(), format!("{second_rs}_"));
        // Only the Rust-side spelling changed: both keyword names are intact.
        assert_eq!(parameters[0].name.as_py(), "\u{e9}");
        assert_eq!(parameters[1].name.as_py(), "e\u{301}");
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

        Function::finalize_parameters(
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
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
            let _runtime_permit = crate::io_utils::acquire_python_runtime(py).unwrap();
            let globals = PyDict::new(py);
            globals.set_item("__name__", "fixture").unwrap();

            assert_eq!(
                Function::rewrite_shadowed_builtin_annotation(py, "int", &globals).unwrap(),
                None,
                "an absent local binding must preserve the builtin annotation"
            );

            globals
                .set_item("int", pyo3::types::PyType::new::<pyo3::types::PyInt>(py))
                .unwrap();
            assert_eq!(
                Function::rewrite_shadowed_builtin_annotation(py, "int", &globals).unwrap(),
                None,
                "an exact builtin binding must remain builtin"
            );

            // Any other class object bound under `int` shadows the builtin. The live
            // integration test below supplies a real module-defined `class int`.
            globals
                .set_item("int", pyo3::types::PyType::new::<pyo3::types::PyString>(py))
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
                .set_item("List", pyo3::types::PyType::new::<pyo3::types::PyList>(py))
                .unwrap();
            globals
                .set_item("int", pyo3::types::PyType::new::<pyo3::types::PyInt>(py))
                .unwrap();
            globals
                .set_item(
                    "Sequence",
                    pyo3::types::PyType::new::<pyo3::types::PyList>(py),
                )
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
                Function::rewrite_shadowed_builtin_annotation(py, "builtins.int", &globals)
                    .unwrap(),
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
                .set_item(
                    "ForwardRef",
                    pyo3::types::PyType::new::<pyo3::types::PyString>(py),
                )
                .unwrap();
            assert_eq!(
                Function::rewrite_shadowed_builtin_annotation(
                    py,
                    "ForwardRef(\"User\")",
                    &globals,
                )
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
}
