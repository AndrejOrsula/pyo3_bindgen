//! Callable construction from external IR (`Function::from_ir`) and IR annotation
//! parsing with forced custom annotations.

use super::{Function, FunctionType, MethodType, Parameter, ParameterKind};
use crate::annotation::{
    AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
    ParameterObservation, ParseFacts,
};
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::syntax::{Ident, Path};
use crate::{Config, Result};

const IR_FORCED_CUSTOM_PREFIX: &str = "\0pyo3_bindgen.ir_custom\0";

impl FunctionType {
    /// Resolve a generic [`crate::schema::FunctionKindIr`] into a [`FunctionType`],
    /// supplying the owning class path for methods (ignored for free functions).
    #[must_use]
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

impl From<crate::schema::ParameterKindIr> for ParameterKind {
    fn from(kind: crate::schema::ParameterKindIr) -> Self {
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

impl Function {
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
        local_annotation_types: &crate::syntax::IrAnnotationTypes,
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
                let kind = param.kind.into();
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

    #[must_use]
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
                    Err(reason)
                        if crate::typing::literal_union::is_candidate_spelling(spelling) =>
                    {
                        (Some(spelling.to_owned()), Some(reason))
                    }
                    Ok(_) | Err(_) => (None, None),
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
    /// deterministic name map assembled by [`crate::syntax::Module::from_ir_in_schema`].
    #[must_use]
    pub(crate) fn forced_custom_ir_annotation(path: &str) -> String {
        format!("{IR_FORCED_CUSTOM_PREFIX}{path}")
    }

    #[must_use]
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
        local_annotation_types: &crate::syntax::IrAnnotationTypes,
    ) -> Result<Type> {
        Self::parse_ir_annotation_with_facts(
            annotation,
            local_annotation_types,
            &mut ParseFacts::default(),
        )
    }

    pub(crate) fn parse_ir_annotation_with_facts(
        annotation: &str,
        local_annotation_types: &crate::syntax::IrAnnotationTypes,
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
        // One entry per open bracket: whether it holds `Literal` arguments, whose quoted
        // values are data. Quoted text elsewhere is a forward reference and still resolves.
        let mut literal_brackets: Vec<bool> = Vec::new();
        while index < bytes.len() {
            let in_literal = literal_brackets.last() == Some(&true);
            if let Some(end) = in_literal
                .then(|| crate::lexical::quoted_span_end(annotation, index))
                .flatten()
            {
                rewritten.push_str(&annotation[index..end]);
                previous_character = annotation[index..end].chars().last();
                previous_non_whitespace = previous_character;
                index = end;
                continue;
            }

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
                    .expect("the index is a character boundary inside the annotation");
                if character == '[' {
                    let head = rewritten.trim_end();
                    let opens_literal = head.strip_suffix("Literal").is_some_and(|prefix| {
                        !prefix.chars().next_back().is_some_and(continues_identifier)
                    });
                    literal_brackets.push(opens_literal);
                } else if character == ']' {
                    literal_brackets.pop();
                }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(annotation: &str, mapped: bool) -> Type {
        let mut local_mapping = rustc_hash::FxHashMap::default();
        if mapped {
            local_mapping.insert("Color".to_owned(), "literal_color.Color".to_owned());
        }
        let local_types = crate::syntax::IrAnnotationTypes::new(local_mapping);
        Function::parse_ir_annotation_with_facts(
            annotation,
            &local_types,
            &mut ParseFacts::default(),
        )
        .expect("test annotation should parse")
    }

    #[test]
    fn literal_values_are_not_rewritten_as_local_type_paths() {
        for annotation in [
            "Literal[\"Color\"]",
            "typing.Literal['Color', \"it's\"]",
            "Optional[Literal[\"Color\"]]",
            r#"Literal["""a "Color" b"""]"#,
            "Literal['''it's Color''']",
        ] {
            assert_eq!(
                parse_with(annotation, true),
                parse_with(annotation, false),
                "{annotation}"
            );
        }
    }

    #[test]
    fn quoted_forward_references_still_resolve_to_local_types() {
        for annotation in ["Optional[\"Color\"]", "\"Color\"", "MyLiteral[\"Color\"]"] {
            assert_ne!(
                parse_with(annotation, true),
                parse_with(annotation, false),
                "{annotation}"
            );
        }
    }
}
