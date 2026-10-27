//! Live callable acquisition: overload declarations, materialized annotations, and
//! `Function::parse`.

use super::{
    CallableObjectProjection, Function, FunctionType, MethodType, Parameter, ParameterKind,
};
use crate::annotation::{
    AnnotationFacts, AnnotationObservation, CallableKey, CallableKind, CallableObservations,
    ParameterBinding, ParameterObservation, UninspectedReason,
};
use crate::live_operation::DefinitionOwner;
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::syntax::{Ident, Path};
use crate::{Config, Result};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFunction, PyType};

#[must_use]
pub(crate) fn literal_spelling_has_local_shadow(
    spelling: &str,
    local_types: &super::super::LocalTypes,
) -> bool {
    let mut chars = spelling.char_indices().peekable();
    let mut previous_non_whitespace = None;
    while let Some((index, character)) = chars.next() {
        if let Some(end) = crate::lexical::quoted_span_end(spelling, index) {
            while chars.next_if(|(next_index, _)| *next_index < end).is_some() {}
            previous_non_whitespace = Some(character);
            continue;
        }
        if character == '_' || character.is_alphabetic() {
            let start = index;
            let mut end = index + character.len_utf8();
            while let Some((next_index, next)) =
                chars.next_if(|(_, next)| *next == '_' || next.is_alphanumeric())
            {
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
                && local_types.get(&Path::from_py(token)).is_some()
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

type OverloadDeclaration<'py> = (Bound<'py, PyAny>, Option<Bound<'py, PyAny>>);

enum MaterializedAsyncReturn<'py> {
    Unavailable,
    Absent,
    Declared(Bound<'py, PyAny>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverloadInspection {
    Collect,
    ParseDeclaration,
}

impl Function {
    fn unwrap_overload_declaration<'py>(
        py: Python<'py>,
        declaration: &Bound<'py, PyAny>,
        function_type: &FunctionType,
        original_callable: &Bound<'py, PyAny>,
    ) -> Result<Option<OverloadDeclaration<'py>>> {
        let expected_descriptor = match function_type {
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
            return Ok(Self::bind_classmethod_overload(
                function,
                function_type,
                original_callable,
            )?
            .map(|callable| (callable, annotation_source)));
        }
        if !declaration.is_callable() {
            return Ok(None);
        }
        let annotation_source = declaration
            .is_exact_instance_of::<PyFunction>()
            .then(|| declaration.clone());
        Ok(
            Self::bind_classmethod_overload(declaration.clone(), function_type, original_callable)?
                .map(|callable| (callable, annotation_source)),
        )
    }

    fn bind_classmethod_overload<'py>(
        function: Bound<'py, PyAny>,
        function_type: &FunctionType,
        original_callable: &Bound<'py, PyAny>,
    ) -> Result<Option<Bound<'py, PyAny>>> {
        if !function.is_callable() {
            return Ok(None);
        }
        if !matches!(
            function_type,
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

    /// Read a function's cached annotations only when `CPython` confirms that no
    /// deferred evaluator can run. On Python 3.14+, `__annotations__` may otherwise
    /// invoke PEP 649/749 evaluation; recursive overload parsing must keep the normal
    /// STRING-format inspection path in that case.
    #[must_use]
    fn materialized_function_annotations<'py>(
        function: &Bound<'py, PyAny>,
    ) -> Option<Bound<'py, PyDict>> {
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
    #[must_use]
    fn materialized_async_return_annotation<'py>(
        callable: &Bound<'py, PyAny>,
    ) -> MaterializedAsyncReturn<'py> {
        if callable.py().version_info() < (3, 14) {
            return MaterializedAsyncReturn::Unavailable;
        }
        let function = Self::exact_bound_method_function(callable)
            .map_or_else(|| callable.clone(), Bound::into_any);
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
        function: &Bound<'_, PyAny>,
        name: Path,
        function_type: FunctionType,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        Self::parse_internal(
            cfg,
            function,
            name,
            function_type,
            diagnostics,
            facts,
            None,
            None,
            OverloadInspection::Collect,
        )
    }

    pub(crate) fn parse_with_owner<'py>(
        cfg: &Config,
        function: &Bound<'py, PyAny>,
        name: Path,
        function_type: FunctionType,
        class_owner: &Bound<'py, PyType>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        Self::parse_internal(
            cfg,
            function,
            name,
            function_type,
            diagnostics,
            facts,
            Some(class_owner),
            None,
            OverloadInspection::Collect,
        )
    }

    // Recursive overload parsing carries configuration, selected facts, and the
    // declaration's annotation source as one bounded parse operation.
    #[expect(clippy::too_many_arguments)]
    #[expect(clippy::only_used_in_recursion)]
    fn parse_internal<'py>(
        cfg: &Config,
        function: &Bound<'py, PyAny>,
        name: Path,
        mut function_type: FunctionType,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
        class_owner: Option<&Bound<'py, PyType>>,
        annotation_source: Option<&Bound<'py, PyAny>>,
        overload_inspection: OverloadInspection,
    ) -> Result<Self> {
        let py = function.py();
        let raw_overload_annotations = if overload_inspection
            == OverloadInspection::ParseDeclaration
            && py.version_info() >= (3, 14)
        {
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
        let signature_chain = Self::signature_annotation_chain(
            &inspect,
            function,
            CallableObjectProjection::Disabled,
        );
        facts.record_callable_annotation_scope(
            name.to_py(),
            signature_chain
                .as_deref()
                .and_then(Self::signature_annotation_scope),
            facts
                .nested_classes_enabled()
                .then(|| {
                    signature_chain
                        .as_deref()
                        .and_then(Self::signature_annotation_owner)
                })
                .flatten(),
        );

        // Method kind is descriptor metadata, independent of whether Python can expose a
        // call signature. Resolve it first so a signature-less C descriptor still emits
        // the correct instance/static/class API instead of remaining `Unknown` and being
        // dropped during generation.
        let inferred_live_instance_method = class_owner.is_some_and(|class_owner| {
            Self::infer_live_method_type(
                py,
                &inspect,
                class_owner,
                function,
                &name,
                &mut function_type,
            )
        });

        // Calling an async function returns a coroutine/async-generator object, not the
        // function's annotated awaited/yield type. Keep that live object as `PyAny`; a
        // caller can hand it to an event loop or iterate it asynchronously.
        let returns_async_handle = Self::signature_returns_async_handle(&inspect, function)?;

        // Retain an inspection error through fallback construction. In edition 2024,
        // an `if let` scrutinee would be dropped before entering the fallback branch.
        #[expect(clippy::single_match_else, reason = "retain the inspection error")]
        let parsed: Result<Self> = match Self::inspect_signature(&inspect, function) {
            Ok(function_signature) => {
                let mut observations = Vec::new();
                // Extract the parameters of the function
                let mut parameters = Vec::new();
                for param in function_signature
                    .getattr(pyo3::intern!(py, "parameters"))?
                    .call_method0(pyo3::intern!(py, "values"))?
                    .try_iter()?
                {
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
                            let annotation = if let Some(annotations) =
                                raw_overload_annotations.as_ref()
                            {
                                annotations.get_item(parameter_name.as_py())?
                            } else {
                                let annotation = param.getattr(pyo3::intern!(py, "annotation"))?;
                                (!annotation.is(&param.getattr(pyo3::intern!(py, "empty"))?))
                                    .then_some(annotation)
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

                    parameters.push(Parameter {
                        name: parameter_name,
                        kind,
                        annotation,
                        has_default,
                    });
                }

                // Extract the return annotation of the function
                let (return_annotation, return_observation) = if returns_async_handle {
                    if facts.async_normalization()
                        && !matches!(
                            &function_type,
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
                            .and_then(Self::signature_annotation_scope)
                            .map(|module| module.to_py());
                        let source_module =
                            annotation_module.unwrap_or_else(|| match &function_type {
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
                    let return_annotation = if let Some(annotations) =
                        raw_overload_annotations.as_ref()
                    {
                        annotations.get_item("return")?
                    } else {
                        let annotation =
                            function_signature.getattr(pyo3::intern!(py, "return_annotation"))?;
                        (!annotation.is(&function_signature.getattr(pyo3::intern!(py, "empty"))?))
                            .then_some(annotation)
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
                    // Live instance inference always produces a method.
                    if let FunctionType::Method {
                        typ: method_type, ..
                    } = &mut function_type
                    {
                        *method_type = MethodType::StaticMethod;
                    }
                }

                // Run the shared post-extraction parameter finalize/validate logic
                // (self/cls stripping, '_' filtering, non-first-'self' handling). This is
                // factored so the IR path (`from_ir`) produces byte-identical output.
                let origins = Self::finalize_parameters(
                    &mut parameters,
                    &mut function_type,
                    &name,
                    diagnostics,
                );

                let function = Self {
                    name,
                    typ: function_type,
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
                    typ: function_type,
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
        let capture_has_stdlib_overload_api = (overload_inspection == OverloadInspection::Collect
            && facts.overload_normalization()
            && facts.capture().is_some())
        .then(|| {
            crate::runtime_sentinels::optional_attr(
                py,
                crate::runtime_sentinels::StdlibModule::Typing,
                "get_overloads",
            )
            .map(|attribute| attribute.is_some())
        })
        .transpose()?;
        let observed_overloads = (overload_inspection == OverloadInspection::Collect
            && facts.overload_normalization())
        .then(|| crate::live_overloads::inspect(py, function));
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
                    class_owner,
                    annotation_source.as_ref(),
                    OverloadInspection::ParseDeclaration,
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
                // The observations retain the declaration's source order, while parsing
                // finalizes the callable parameters (including receiver removal and `_`
                // normalization). Project parsed types back through the recorded origins
                // instead of assuming those two parameter vectors still share indices.
                let parsed_annotations_by_origin = observations
                    .bindings
                    .iter()
                    .zip(&signature.parameters)
                    .filter_map(|(binding, parameter)| {
                        binding
                            .original
                            .map(|origin| (origin, &parameter.annotation))
                    })
                    .collect::<rustc_hash::FxHashMap<_, _>>();
                let parameters = observations
                    .parameters
                    .iter()
                    .enumerate()
                    .map(|(parameter_index, parameter)| {
                        let parsed_annotation = parsed_annotations_by_origin
                            .get(&parameter_index)
                            .copied()
                            .unwrap_or(&Type::Unknown);
                        let annotation = AnnotationFacts::overload_source_spelling(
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
                            annotation: if let Some(annotation) = annotation {
                                annotation
                            } else {
                                capture_representable = false;
                                String::new()
                            },
                            has_default: parameter.has_default,
                        }
                    })
                    .collect();
                let return_type = AnnotationFacts::overload_source_spelling(
                    &signature.return_annotation,
                    &observations.return_annotation,
                );
                source_signatures.push(crate::overload::OverloadSignature {
                    parameters,
                    return_type: if let Some(return_type) = return_type {
                        return_type
                    } else {
                        capture_representable = false;
                        String::new()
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
        if overload_inspection == OverloadInspection::Collect {
            let capture_overloads = observed_overloads.as_ref().map(|observed| match observed {
                crate::live_overloads::LiveOverloads::Unreadable => {
                    crate::annotation::OverloadObservation::Unreadable
                }
                _ if capture_has_stdlib_overload_api == Some(false) => {
                    crate::annotation::OverloadObservation::Unavailable
                }
                crate::live_overloads::LiveOverloads::Unavailable => {
                    crate::annotation::OverloadObservation::Unavailable
                }
                crate::live_overloads::LiveOverloads::Empty => {
                    crate::annotation::OverloadObservation::Empty
                }
                crate::live_overloads::LiveOverloads::Present(_) => {
                    crate::annotation::OverloadObservation::Present
                }
            });
            crate::live_operation::observe_capture_callable_with_overloads(
                function,
                &parsed.name,
                match &parsed.typ {
                    FunctionType::Method { .. } => DefinitionOwner::ClassMember,
                    FunctionType::Function | FunctionType::Closure => {
                        DefinitionOwner::ClassDefinition
                    }
                },
                crate::annotation::CaptureMember::Callable,
                capture_overloads,
                facts,
            )?;
        }
        Ok(parsed)
    }

    pub(super) fn record_annotations(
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
}
