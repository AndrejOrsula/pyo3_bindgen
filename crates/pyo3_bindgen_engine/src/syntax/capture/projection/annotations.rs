use super::{
    AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, LossReason,
    ParseCause, Position, Projector, PropertyTypeOrigin, Result, Type, UninspectedReason,
    canonical_annotation_text,
};
use std::collections::BTreeMap;

impl Projector<'_> {
    pub(super) fn annotation(
        &mut self,
        typ: &Type,
        observation: Option<&AnnotationObservation>,
        module: &str,
        symbol: &str,
        position: Position,
    ) -> Result<String> {
        use AnnotationObservation as Observation;
        self.tick()?;
        if self.facts.literal_union_normalization() {
            if let Some(observation) = observation {
                if let Some(spelling) = AnnotationFacts::literal_union_spelling(observation) {
                    return Ok(spelling.to_owned());
                }
            }
        }
        if self.typed_numpy {
            if let Some(observation) = observation {
                if AnnotationFacts::is_parsed_declaration(observation) {
                    if let Some(spelling) = AnnotationFacts::typed_numpy_spelling(observation) {
                        return Ok(spelling.to_owned());
                    }
                }
            }
        }
        // The live runtime-value parser retains None as Unknown. Its explicit
        // observation distinguishes it from an absent or failed declaration.
        if matches!(
            observation,
            Some(Observation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            })
        ) {
            return Ok("None".to_owned());
        }
        let reason = match observation {
            Some(observation)
                if self.facts.literal_union_normalization()
                    && AnnotationFacts::literal_union_fallback(observation).is_some() =>
            {
                Some(LossReason::AnnotationNotRepresentable)
            }
            None => Some(LossReason::MissingObservation),
            Some(
                Observation::Unreadable
                | Observation::Declared {
                    outcome:
                        AnnotationOutcome::Unmapped
                        | AnnotationOutcome::ParseFailed
                        | AnnotationOutcome::UntrustedSource,
                    ..
                },
            ) => Some(LossReason::AnnotationUnavailable),
            Some(Observation::Uninspected(UninspectedReason::AsyncResult))
                if !self.async_metadata_sites.contains(&(
                    symbol.to_owned(),
                    match &position {
                        Position::Getter => crate::async_metadata::AsyncRole::Getter,
                        _ => crate::async_metadata::AsyncRole::Callable,
                    },
                )) =>
            {
                Some(LossReason::AsyncSemantics)
            }
            Some(Observation::Uninspected(UninspectedReason::AsyncSetter)) => {
                Some(LossReason::AsyncSemantics)
            }
            Some(Observation::Declared { parse_facts, .. })
                if [
                    ParseCause::Mapping,
                    ParseCause::Sequence,
                    ParseCause::Iterable,
                    ParseCause::Iterator,
                    ParseCause::Callable,
                    ParseCause::ForbiddenName,
                ]
                .into_iter()
                .any(|cause| parse_facts.contains(cause)) =>
            {
                Some(LossReason::AnnotationNotRepresentable)
            }
            _ => None,
        };
        if let Some(reason) = reason {
            self.loss(symbol, position.clone(), reason)?;
        }
        Ok(
            if let Some(annotation) = self.annotation_text(typ, module, symbol)? {
                annotation
            } else {
                self.loss(symbol, position, LossReason::AnnotationNotRepresentable)?;
                "typing.Any".to_owned()
            },
        )
    }

    pub(super) fn annotation_text(
        &mut self,
        typ: &Type,
        module: &str,
        symbol: &str,
    ) -> Result<Option<String>> {
        let (Some(scopes), Type::Other(name)) = (&self.nested_class_scopes, typ) else {
            return Ok(canonical_annotation_text(
                typ,
                module,
                &self.nominal_paths,
                &self.enum_alias_paths,
                0,
            ));
        };
        if self.nested_owners.is_some() {
            let (alias, suffix) = name.split_once('.').unwrap_or((name, ""));
            let alias_target = format!("{module}.{alias}");
            if let Some(Some(origin)) = self.annotation_imports.get(&alias_target) {
                let canonical = if suffix.is_empty() {
                    origin.clone()
                } else {
                    format!("{origin}.{suffix}")
                };
                if scopes.contains(&canonical)
                    && self.class_modules.get(&canonical).map(String::as_str) == Some(module)
                {
                    return Ok(Some(canonical));
                }
            }
        }
        if name.contains('.') {
            return Ok(canonical_annotation_text(
                typ,
                module,
                &self.nominal_paths,
                &self.enum_alias_paths,
                0,
            ));
        }
        let Some((owner, _)) = symbol.rsplit_once('.') else {
            return Ok(canonical_annotation_text(
                typ,
                module,
                &self.nominal_paths,
                &self.enum_alias_paths,
                0,
            ));
        };
        if self.class_modules.get(owner).map(String::as_str) != Some(module)
            || !scopes.contains(owner)
        {
            return Ok(canonical_annotation_text(
                typ,
                module,
                &self.nominal_paths,
                &self.enum_alias_paths,
                0,
            ));
        }
        let mut scope = owner;
        loop {
            self.tick()?;
            if scope
                .rsplit_once('.')
                .is_some_and(|(_, class_name)| class_name == name)
                && self.nominal_paths.contains(scope)
            {
                return Ok(Some(scope.to_owned()));
            }
            let candidate = format!("{scope}.{name}");
            if self.nominal_paths.contains(&candidate) {
                return Ok(Some(candidate));
            }
            let Some((parent, _)) = scope.rsplit_once('.') else {
                break;
            };
            scope = parent;
        }
        Ok(canonical_annotation_text(
            typ,
            module,
            &self.nominal_paths,
            &self.enum_alias_paths,
            0,
        ))
    }
}

pub(super) fn property_annotation_modules(
    facts: &AnnotationFacts,
    path: &str,
    runtime_module: &str,
    getter_origin: PropertyTypeOrigin,
    setter_origin: PropertyTypeOrigin,
) -> (String, String) {
    let declaration_module = facts
        .class_field_module(path)
        .map(|scope| scope.module_or_builtins().to_py());
    let accessor_module = |accessor| {
        facts.property_annotation_scope(path, accessor).map_or_else(
            || runtime_module.to_owned(),
            |scope| scope.module_or_builtins().to_py(),
        )
    };
    let getter_module = match getter_origin {
        PropertyTypeOrigin::ClassDeclaration => declaration_module
            .as_deref()
            .unwrap_or(runtime_module)
            .to_owned(),
        PropertyTypeOrigin::Annotation => {
            accessor_module(crate::annotation::PropertyAccessor::Getter)
        }
        _ => runtime_module.to_owned(),
    };
    let setter_module = match setter_origin {
        PropertyTypeOrigin::ClassDeclaration => declaration_module
            .as_deref()
            .unwrap_or(runtime_module)
            .to_owned(),
        PropertyTypeOrigin::Getter if getter_origin == PropertyTypeOrigin::ClassDeclaration => {
            declaration_module
                .as_deref()
                .unwrap_or(runtime_module)
                .to_owned()
        }
        PropertyTypeOrigin::Getter => getter_module.clone(),
        PropertyTypeOrigin::Annotation => {
            accessor_module(crate::annotation::PropertyAccessor::Setter)
        }
        _ => runtime_module.to_owned(),
    };
    (getter_module, setter_module)
}

pub(super) fn source_module(
    source_member: &str,
    class_member: bool,
    class_modules: &BTreeMap<String, String>,
    nested_enabled: bool,
) -> Option<String> {
    let (owner, _) = source_member.rsplit_once('.')?;
    if class_member {
        if nested_enabled {
            class_modules
                .get(owner)
                .cloned()
                .or_else(|| owner.rsplit_once('.').map(|(module, _)| module.to_owned()))
        } else {
            owner.rsplit_once('.').map(|(module, _)| module.to_owned())
        }
    } else {
        Some(owner.to_owned())
    }
}
