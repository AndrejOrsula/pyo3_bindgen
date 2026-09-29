//! One bounded, Python-free projection of the selected emitter's observations.

use super::{
    AnnotationCause, AnnotationInfo, AnnotationOutcome, AnnotationStatus, Direction, Export,
    ExportKind, GenerationAnalysis, PositionIdentity, PositionKind, PositionMapping,
    PrecisionPolicy, ProjectedAnalysis, Reason, RustLocation, RustScope, SymbolKind,
    SymbolSelection, TypeComponent, TypeOrigin, TypePosition, UninspectedReason,
    effective_features,
};
use crate::{
    Result,
    annotation::{self as acquired, AnnotationFacts, AnnotationObservation},
    emission::EmissionDecisions,
    resource::{BudgetTracker, ResourceKind, ResourcePhase},
    syntax::common::function_definition::{
        EmittedSignature, MemberKind, MemberLocation, SignatureResult,
    },
    typing::{
        Type,
        into_rs::{LoweredType, Mapping, Resolution},
    },
};
use std::collections::BTreeMap;

impl GenerationAnalysis {
    pub(crate) fn from_selected(
        decisions: &EmissionDecisions,
        operation_id: &str,
        selected_model: &'static str,
        declared_source: bool,
        precision: Option<&PrecisionPolicy>,
        budget: &BudgetTracker,
    ) -> Result<ProjectedAnalysis> {
        let mut builder = Builder {
            facts: &decisions.annotations,
            declared_source,
            meter: Meter { budget, nodes: 0 },
            positions: BTreeMap::new(),
            exports: Vec::new(),
            selection: SymbolSelection::new(precision, budget)?,
        };
        builder.meter.checkpoint()?;
        for module in &decisions.modules {
            let rust_module = module.module.to_rs();
            for member in &module.signatures {
                builder.signature(&rust_module, member)?;
            }
            for alias in &module.type_aliases {
                let bound_symbol = alias.member.to_py();
                let declaration = builder.facts.get_type_declaration(&bound_symbol);
                let source =
                    declaration.map_or(bound_symbol.as_str(), |value| value.source_member.as_str());
                if !builder.selection.matches(source)? {
                    continue;
                }
                builder.meter.add()?; // contextual mapping
                let reason = declaration
                    .map_or(Reason::TypeVariable, |value| declaration_reason(value.kind));
                let annotation = AnnotationInfo::uninspected(UninspectedReason::TypeAlias);
                let components = builder.meter.structural_component(reason)?;
                builder.meter.add()?; // emitted alias location
                let mapping = PositionMapping {
                    bound_symbol: bound_symbol.clone(),
                    declaring_member: declaration.map(|_| source.to_owned()),
                    rust_module: rust_module.clone(),
                    python_parameter: None,
                    owned_type: alias.rust_type.to_string(),
                    parameter_type: alias.rust_type.to_string(),
                    emitted_type: alias.rust_type.to_string(),
                    direction: Direction::Owned,
                    annotation: annotation.clone(),
                    effective_annotation: annotation,
                    annotation_source: Some(source.to_owned()),
                    origin: TypeOrigin::Unknown,
                    components,
                    locations: vec![RustLocation {
                        scope: RustScope::TypeAlias,
                        member: alias.ident.to_string(),
                        parameter: None,
                    }],
                };
                builder.insert(
                    PositionIdentity {
                        symbol: source.to_owned(),
                        symbol_kind: SymbolKind::TypeAlias,
                        kind: PositionKind::TypeAlias,
                    },
                    mapping,
                )?;
            }
            for export in &module.exports {
                builder.meter.add()?;
                builder.exports.push(Export {
                    origin: export.origin.to_rs(),
                    target: export.target.to_rs(),
                    kind: match export.kind {
                        crate::syntax::common::function_definition::ExportKind::Import => {
                            ExportKind::Import
                        }
                        crate::syntax::common::function_definition::ExportKind::Prelude => {
                            ExportKind::Prelude
                        }
                    },
                });
            }
        }
        let mut positions = Vec::new();
        for (identity, mut mappings) in builder.positions {
            mappings.sort();
            positions.push(TypePosition { identity, mappings });
        }
        builder.exports.sort();
        let unmatched_symbols = builder.selection.finish()?;
        builder.meter.checkpoint()?;
        Ok(ProjectedAnalysis {
            analysis: Self {
                operation_id: operation_id.to_owned(),
                selected_model,
                effective_features: effective_features(),
                positions,
                exports: builder.exports,
                model_nodes: builder.meter.nodes,
            },
            unmatched_symbols,
        })
    }
}

struct Meter<'a> {
    budget: &'a BudgetTracker,
    nodes: usize,
}

impl Meter<'_> {
    fn add(&mut self) -> Result<()> {
        let next = self.nodes.saturating_add(1);
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Emission,
            next as u128,
        )?;
        self.nodes = next;
        if self.nodes % 128 == 0 {
            self.checkpoint()?;
        }
        Ok(())
    }

    fn checkpoint(&self) -> Result<()> {
        self.budget.checkpoint_wall(ResourcePhase::Emission)?;
        self.budget
            .checkpoint_peak_rss_delta(ResourcePhase::Emission)
    }

    fn structural_component(&mut self, reason: Reason) -> Result<Vec<TypeComponent>> {
        self.add()?;
        Ok(vec![TypeComponent {
            path: Vec::new(),
            owned_reasons: vec![reason],
            parameter_reasons: vec![reason],
        }])
    }
}

struct Builder<'a> {
    facts: &'a AnnotationFacts,
    declared_source: bool,
    meter: Meter<'a>,
    positions: BTreeMap<PositionIdentity, Vec<PositionMapping>>,
    exports: Vec<Export>,
    selection: SymbolSelection<'a>,
}

struct Context<'a> {
    rust_module: &'a str,
    member: &'a EmittedSignature,
    bound: &'a str,
    source: &'a str,
    declaring_member: Option<&'a str>,
    symbol_kind: SymbolKind,
}

struct Observation {
    direct: AnnotationInfo,
    effective: AnnotationInfo,
    source: Option<String>,
    origin: TypeOrigin,
}

impl Observation {
    fn callable(value: &AnnotationObservation, source: &str) -> Self {
        let direct = AnnotationInfo::from(value);
        let origin = match value {
            AnnotationObservation::Declared { .. } => TypeOrigin::Annotation,
            AnnotationObservation::Inferred => TypeOrigin::RuntimeValue,
            AnnotationObservation::Uninspected(acquired::UninspectedReason::AsyncResult) => {
                TypeOrigin::AsyncHandle
            }
            _ => TypeOrigin::Unknown,
        };
        Self {
            effective: direct.clone(),
            direct,
            source: Some(source.to_owned()),
            origin,
        }
    }

    fn synthetic() -> Self {
        let direct = AnnotationInfo::uninspected(UninspectedReason::SyntheticParameter);
        Self {
            effective: direct.clone(),
            direct,
            source: None,
            origin: TypeOrigin::Unknown,
        }
    }

    fn structural(mut self) -> Self {
        self.effective = AnnotationInfo::uninspected(UninspectedReason::Structural);
        self.origin = TypeOrigin::Structural;
        self
    }
}

enum SlotType<'a> {
    Lowered(&'a LoweredType),
    Structural(&'static str, Reason),
}

struct Slot<'a> {
    kind: PositionKind,
    direction: Direction,
    parameter: Option<String>,
    python_parameter: Option<String>,
    observation: Observation,
    typ: SlotType<'a>,
}

fn invariant(detail: &str) -> crate::PyBindgenError {
    crate::PyBindgenError::CodegenError(format!(
        "selected analysis observation is inconsistent: {detail}"
    ))
}

impl Builder<'_> {
    fn insert(&mut self, identity: PositionIdentity, mapping: PositionMapping) -> Result<()> {
        if !self.positions.contains_key(&identity) {
            self.meter.add()?;
        }
        self.positions.entry(identity).or_default().push(mapping);
        Ok(())
    }

    fn signature(&mut self, rust_module: &str, member: &EmittedSignature) -> Result<()> {
        let bound = member.bound_member.to_py();
        let signature = &member.signature;
        match signature.kind {
            MemberKind::Callable(kind) => {
                let observed = self
                    .facts
                    .get_emitted_callable(member, kind)
                    .ok_or_else(|| invariant("missing callable"))?;
                if observed.bindings.len() != signature.parameters.len() {
                    return Err(invariant("parameter association count"));
                }
                let (source, owner) = canonical_member(self.facts, member, &observed.source_member);
                if !self.selection.matches(&source)? {
                    return Ok(());
                }
                let context = Context {
                    rust_module,
                    member,
                    bound: &bound,
                    source: &source,
                    declaring_member: if self.declared_source {
                        Some(source.as_str())
                    } else {
                        owner.as_deref()
                    },
                    symbol_kind: match kind {
                        acquired::CallableKind::Function => SymbolKind::Function,
                        acquired::CallableKind::Method => SymbolKind::Method,
                        acquired::CallableKind::Closure => SymbolKind::Closure,
                    },
                };
                for (ordinal, ((name, typ), binding)) in signature
                    .parameters
                    .iter()
                    .zip(&observed.bindings)
                    .enumerate()
                {
                    let (kind, observation) = if let Some(original) = binding.original {
                        let parameter = observed
                            .parameters
                            .get(original)
                            .ok_or_else(|| invariant("original parameter ordinal"))?;
                        (
                            PositionKind::Parameter { ordinal: original },
                            Observation::callable(&parameter.annotation, &source),
                        )
                    } else {
                        (
                            PositionKind::SyntheticParameter { ordinal },
                            Observation::synthetic(),
                        )
                    };
                    self.mapping(
                        &context,
                        Slot {
                            kind,
                            direction: Direction::Parameter,
                            parameter: Some(name.to_string()),
                            python_parameter: Some(binding.python_name.clone()),
                            observation,
                            typ: SlotType::Lowered(typ),
                        },
                    )?;
                }
                let mut observation = Observation::callable(&observed.return_annotation, &source);
                let typ = match &signature.result {
                    SignatureResult::Lowered(typ) => SlotType::Lowered(typ),
                    SignatureResult::Constructor => {
                        observation = observation.structural();
                        SlotType::Structural("Self", Reason::ConstructorSelf)
                    }
                    SignatureResult::Setter => return Err(invariant("callable has setter result")),
                };
                self.mapping(
                    &context,
                    Slot {
                        kind: PositionKind::Return,
                        direction: Direction::Owned,
                        parameter: None,
                        python_parameter: None,
                        observation,
                        typ,
                    },
                )?;
            }
            MemberKind::Getter | MemberKind::Setter => {
                let property = self
                    .facts
                    .get_emitted_property(member)
                    .ok_or_else(|| invariant("missing property"))?;
                let (source, owner) = canonical_member(self.facts, member, &property.source_member);
                if !self.selection.matches(&source)? {
                    return Ok(());
                }
                let context = Context {
                    rust_module,
                    member,
                    bound: &bound,
                    source: &source,
                    declaring_member: if self.declared_source {
                        Some(source.as_str())
                    } else {
                        owner.as_deref()
                    },
                    symbol_kind: SymbolKind::Property,
                };
                let setter = signature.kind == MemberKind::Setter;
                let observation = property_observation(self.facts, property, &bound, setter)?;
                if setter {
                    let [(name, typ)] = signature.parameters.as_slice() else {
                        return Err(invariant("setter value slot"));
                    };
                    if !matches!(signature.result, SignatureResult::Setter) {
                        return Err(invariant("setter result"));
                    }
                    self.mapping(
                        &context,
                        Slot {
                            kind: PositionKind::Setter,
                            direction: Direction::Parameter,
                            parameter: Some(name.to_string()),
                            python_parameter: None,
                            observation,
                            typ: SlotType::Lowered(typ),
                        },
                    )?;
                    self.mapping(
                        &context,
                        Slot {
                            kind: PositionKind::SetterResult,
                            direction: Direction::Owned,
                            parameter: None,
                            python_parameter: None,
                            observation: property_observation(self.facts, property, &bound, true)?
                                .structural(),
                            typ: SlotType::Structural("()", Reason::SetterUnit),
                        },
                    )?;
                } else {
                    let SignatureResult::Lowered(typ) = &signature.result else {
                        return Err(invariant("getter result"));
                    };
                    if !signature.parameters.is_empty() {
                        return Err(invariant("getter parameters"));
                    }
                    self.mapping(
                        &context,
                        Slot {
                            kind: PositionKind::Getter,
                            direction: Direction::Owned,
                            parameter: None,
                            python_parameter: None,
                            observation,
                            typ: SlotType::Lowered(typ),
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    fn mapping(&mut self, context: &Context<'_>, slot: Slot<'_>) -> Result<()> {
        self.meter.add()?;
        let (owned_type, parameter_type, emitted_type, components) = match slot.typ {
            SlotType::Lowered(typ) => (
                typ.decision.owned.to_string(),
                typ.decision.borrowed.to_string(),
                typ.tokens.to_string(),
                components(
                    &typ.decision.input,
                    &typ.decision.resolution,
                    &slot.observation,
                    self.facts,
                    &mut self.meter,
                )?,
            ),
            SlotType::Structural(tokens, reason) => (
                tokens.to_owned(),
                tokens.to_owned(),
                tokens.to_owned(),
                self.meter.structural_component(reason)?,
            ),
        };
        let mut locations = Vec::new();
        for location in &context.member.locations {
            self.meter.add()?;
            let scope = match location {
                MemberLocation::Module => RustScope::Module,
                MemberLocation::Inherent { class, delegate } => RustScope::Inherent {
                    class: class.to_string(),
                    delegate: delegate.as_ref().map(ToString::to_string),
                },
                MemberLocation::Trait(name) => RustScope::Trait {
                    name: name.to_string(),
                },
                MemberLocation::TraitImplementation { class, trait_ident } => {
                    RustScope::TraitImplementation {
                        class: class.to_string(),
                        trait_name: trait_ident.to_string(),
                    }
                }
            };
            locations.push(RustLocation {
                scope,
                member: context.member.signature.ident.to_string(),
                parameter: slot.parameter.clone(),
            });
        }
        locations.sort();
        self.insert(
            PositionIdentity {
                symbol: context.source.to_owned(),
                symbol_kind: context.symbol_kind,
                kind: slot.kind,
            },
            PositionMapping {
                bound_symbol: context.bound.to_owned(),
                declaring_member: context.declaring_member.map(str::to_owned),
                rust_module: context.rust_module.to_owned(),
                python_parameter: slot.python_parameter,
                owned_type,
                parameter_type,
                emitted_type,
                direction: slot.direction,
                annotation: slot.observation.direct,
                effective_annotation: slot.observation.effective,
                annotation_source: slot.observation.source,
                origin: slot.observation.origin,
                components,
                locations,
            },
        )
    }
}

pub(crate) fn canonical_member(
    facts: &AnnotationFacts,
    member: &EmittedSignature,
    source: &str,
) -> (String, Option<String>) {
    let owner = member
        .declaring_class
        .as_ref()
        .map(|owner| {
            format!(
                "{}.{}",
                owner.to_py(),
                member.signature.member.name().as_py()
            )
        })
        .or_else(|| {
            facts
                .member_owner(&member.bound_member.to_py())
                .map(str::to_owned)
        });
    (owner.clone().unwrap_or_else(|| source.to_owned()), owner)
}

fn property_observation(
    facts: &AnnotationFacts,
    property: &acquired::PropertyObservations,
    bound: &str,
    setter: bool,
) -> Result<Observation> {
    use acquired::PropertyTypeOrigin as Origin;
    let (direct, origin) = if setter {
        (&property.setter, property.setter_origin)
    } else {
        (&property.getter, property.getter_origin)
    };
    // Getter fallback is one acquisition edge; it cannot recurse into another setter.
    let (effective, effective_origin) = if origin == Origin::Getter {
        (&property.getter, property.getter_origin)
    } else {
        (direct, origin)
    };
    let (effective, source) = match effective_origin {
        Origin::ClassDeclaration => {
            let field = facts
                .get_class_field(bound)
                .ok_or_else(|| invariant("missing class declaration"))?;
            (
                AnnotationInfo::from(&field.annotation),
                field.source_member.clone(),
            )
        }
        Origin::RuntimeValue => (
            AnnotationInfo::from(&AnnotationObservation::Inferred),
            property.source_member.clone(),
        ),
        _ => (
            AnnotationInfo::from(effective),
            property.source_member.clone(),
        ),
    };
    Ok(Observation {
        direct: AnnotationInfo::from(direct),
        effective,
        source: Some(source),
        origin: match origin {
            Origin::Annotation => TypeOrigin::Annotation,
            Origin::ClassDeclaration => TypeOrigin::ClassDeclaration,
            Origin::RuntimeValue => TypeOrigin::RuntimeValue,
            Origin::Getter => TypeOrigin::Getter,
            Origin::Unknown => TypeOrigin::Unknown,
            Origin::AsyncHandle => TypeOrigin::AsyncHandle,
        },
    })
}

impl AnnotationInfo {
    fn uninspected(reason: UninspectedReason) -> Self {
        Self {
            status: AnnotationStatus::Uninspected,
            spelling: None,
            outcome: None,
            uninspected_reason: Some(reason),
            causes: Vec::new(),
        }
    }
}

impl From<&AnnotationObservation> for AnnotationInfo {
    fn from(value: &AnnotationObservation) -> Self {
        let mut info = Self {
            status: AnnotationStatus::Absent,
            spelling: None,
            outcome: None,
            uninspected_reason: None,
            causes: Vec::new(),
        };
        info.status = match value {
            AnnotationObservation::Absent => AnnotationStatus::Absent,
            AnnotationObservation::Inferred => AnnotationStatus::Inferred,
            AnnotationObservation::Unreadable => AnnotationStatus::Unreadable,
            AnnotationObservation::Uninspected(reason) => {
                info.uninspected_reason = Some(match reason {
                    acquired::UninspectedReason::Variadic => UninspectedReason::Variadic,
                    acquired::UninspectedReason::AsyncResult => UninspectedReason::AsyncResult,
                    acquired::UninspectedReason::AsyncSetter => UninspectedReason::AsyncSetter,
                    acquired::UninspectedReason::NoAccessor => UninspectedReason::NoAccessor,
                });
                AnnotationStatus::Uninspected
            }
            AnnotationObservation::Declared {
                form,
                spelling,
                outcome,
                parse_facts,
            } => {
                info.spelling.clone_from(spelling);
                info.outcome = Some(match outcome {
                    acquired::AnnotationOutcome::Parsed => AnnotationOutcome::Parsed,
                    acquired::AnnotationOutcome::Unmapped => AnnotationOutcome::Unmapped,
                    acquired::AnnotationOutcome::ParseFailed => AnnotationOutcome::ParseFailed,
                    acquired::AnnotationOutcome::UntrustedSource => {
                        AnnotationOutcome::UntrustedSource
                    }
                    acquired::AnnotationOutcome::NotLowered => AnnotationOutcome::NotLowered,
                });
                for (cause, public) in [
                    (
                        acquired::ParseCause::ExplicitAny,
                        AnnotationCause::ExplicitAny,
                    ),
                    (acquired::ParseCause::Mapping, AnnotationCause::Mapping),
                    (acquired::ParseCause::Sequence, AnnotationCause::Sequence),
                    (acquired::ParseCause::Iterable, AnnotationCause::Iterable),
                    (acquired::ParseCause::Iterator, AnnotationCause::Iterator),
                    (acquired::ParseCause::Callable, AnnotationCause::Callable),
                    (
                        acquired::ParseCause::ForbiddenName,
                        AnnotationCause::ForbiddenName,
                    ),
                ] {
                    if parse_facts.contains(cause) {
                        info.causes.push(public);
                    }
                }
                match form {
                    acquired::AnnotationForm::Text => AnnotationStatus::Text,
                    acquired::AnnotationForm::NoneValue => AnnotationStatus::NoneValue,
                    acquired::AnnotationForm::RuntimeObject => AnnotationStatus::RuntimeObject,
                }
            }
        };
        info
    }
}

fn components(
    input: &Type,
    resolution: &Resolution,
    observation: &Observation,
    facts: &AnnotationFacts,
    meter: &mut Meter<'_>,
) -> Result<Vec<TypeComponent>> {
    meter.add()?;
    let mut pending = vec![(input, resolution, Vec::new())];
    let mut components = Vec::new();
    while let Some((input, resolution, path)) = pending.pop() {
        let owned_reasons = reasons(
            input,
            &resolution.mapping,
            observation,
            facts,
            false,
            path.is_empty(),
        );
        let parameter_reasons = if path.is_empty() {
            reasons(input, &resolution.mapping, observation, facts, true, true)
        } else {
            owned_reasons.clone()
        };
        for (index, child) in resolution.children.iter().enumerate().rev() {
            meter.add()?;
            let child_type = match input {
                Type::Optional(value)
                | Type::Collection(value)
                | Type::FixedArray(value, _)
                | Type::PyList(value)
                | Type::PySet(value)
                    if index == 0 =>
                {
                    Some(value.as_ref())
                }
                Type::PyDict { key_type, .. } if index == 0 => Some(key_type.as_ref()),
                Type::PyDict { value_type, .. } if index == 1 => Some(value_type.as_ref()),
                Type::PyTuple(values) => values.get(index),
                _ => None,
            }
            .ok_or_else(|| invariant("retained lowering child"))?;
            let mut child_path = path.clone();
            child_path.push(index);
            pending.push((child_type, child, child_path));
        }
        components.push(TypeComponent {
            path,
            owned_reasons,
            parameter_reasons,
        });
    }
    Ok(components)
}

fn declaration_reason(kind: acquired::TypeDeclarationKind) -> Reason {
    match kind {
        acquired::TypeDeclarationKind::Nominal => Reason::KnownTypeUnavailable,
        acquired::TypeDeclarationKind::TypeVariable => Reason::TypeVariable,
        acquired::TypeDeclarationKind::NonRuntimeProtocol => Reason::NonRuntimeProtocol,
    }
}

fn reasons(
    input: &Type,
    mapping: &Mapping,
    observation: &Observation,
    facts: &AnnotationFacts,
    parameter: bool,
    root: bool,
) -> Vec<Reason> {
    let reason = match mapping {
        Mapping::DictionaryHandle {
            hashable_key,
            dynamic_value,
        } => {
            let mut reasons = Vec::new();
            if !hashable_key {
                reasons.push(Reason::DictionaryUnhashableKey);
            }
            if *dynamic_value {
                reasons.push(Reason::DictionaryDynamicValue);
            }
            return reasons;
        }
        Mapping::SetHandle => Reason::SetElementErased,
        Mapping::FrozenSetHandle => Reason::FrozenSetElementErased,
        Mapping::TupleHandle => Reason::TupleElementsErased,
        Mapping::MissingCollectionWrapper => Reason::CollectionWrapperUnavailable,
        #[cfg(feature = "numpy")]
        Mapping::Numpy => Reason::NumpyUntyped,
        Mapping::Local { .. } => match input {
            Type::Other(name) if name.contains('[') => Reason::LocalArgumentsErased,
            _ => Reason::Mapped,
        },
        Mapping::Direct => match input {
            Type::IpV4Addr | Type::IpV6Addr if !parameter => Reason::IpAddressWidened,
            Type::PyFunction { .. } => Reason::CallableSignatureErased,
            _ => Reason::Mapped,
        },
        Mapping::Dynamic => {
            if root
                && (observation.origin == TypeOrigin::AsyncHandle
                    || observation.effective.uninspected_reason
                        == Some(UninspectedReason::AsyncResult))
            {
                Reason::AsyncHandle
            } else if let Some(reason) = observation_reason(&observation.effective, root) {
                reason
            } else {
                match input {
                    Type::PyNone => Reason::NoneDynamic,
                    Type::Union(_) => Reason::UnsupportedUnion,
                    Type::PyDelta | Type::PyEllipsis => Reason::UnsupportedBuiltin,
                    Type::PyFunction { .. } => Reason::CallableSignatureErased,
                    Type::Other(name) => {
                        // This exact declaration check does not reproduce name resolution.
                        let base = name.split_once('[').map_or(name.as_str(), |(base, _)| base);
                        facts
                            .get_type_declaration(base)
                            .map_or(Reason::UnresolvedReference, |declaration| {
                                declaration_reason(declaration.kind)
                            })
                    }
                    _ => dynamic_reason(input, &observation.effective, root),
                }
            }
        }
    };
    vec![reason]
}

fn dynamic_reason(input: &Type, annotation: &AnnotationInfo, root: bool) -> Reason {
    if let Some(reason) = observation_reason(annotation, root) {
        return reason;
    }
    match input {
        Type::PyAny if annotation.causes == [AnnotationCause::ExplicitAny] => Reason::ExplicitAny,
        Type::PyAny => Reason::DynamicAnnotation,
        _ => Reason::MissingTypeInformation,
    }
}

fn observation_reason(annotation: &AnnotationInfo, root: bool) -> Option<Reason> {
    match annotation.outcome {
        Some(AnnotationOutcome::UntrustedSource) => return Some(Reason::UntrustedAnnotation),
        Some(AnnotationOutcome::ParseFailed) => return Some(Reason::InvalidAnnotation),
        Some(AnnotationOutcome::NotLowered) => return Some(Reason::UninspectedAnnotation),
        _ => {}
    }
    match annotation.status {
        AnnotationStatus::Absent if root => Some(Reason::MissingAnnotation),
        AnnotationStatus::Unreadable => Some(Reason::UnreadableAnnotation),
        AnnotationStatus::Uninspected => Some(Reason::UninspectedAnnotation),
        _ => None,
    }
}
