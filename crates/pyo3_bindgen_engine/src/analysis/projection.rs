//! One bounded, Python-free projection of the selected emitter's observations.

use super::{
    AnalyzedEnumFamily, AnalyzedEnumMapping, AnalyzedEnumOutcome, AnalyzedEnumReason,
    AnalyzedOverloadGroup, AnalyzedOverloadLocation, AnalyzedOverloadParameter,
    AnalyzedOverloadSignature, AnnotationCause, AnnotationInfo, AnnotationOutcome,
    AnnotationStatus, Direction, EnumReference, Export, ExportKind, GenerationAnalysis,
    PositionIdentity, PositionKind, PositionMapping, PrecisionPolicy, ProjectedAnalysis, Reason,
    RustLocation, RustScope, SymbolKind, SymbolSelection, TypeComponent, TypeOrigin, TypePosition,
    UninspectedReason,
};
use crate::Result;
use crate::annotation::{self as acquired, AnnotationFacts, AnnotationObservation};
use crate::emission::EmissionDecisions;
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::syntax::common::function_definition::{
    EmittedSignature, MemberKind, MemberLocation, SignatureResult,
};
use crate::typing::Type;
use crate::typing::into_rs::{LoweredType, Mapping, Resolution};
use std::collections::BTreeMap;
use std::ops::Bound;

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
        let overloads = project_overloads(decisions.overloads.as_deref(), &mut builder.meter)?;
        let enum_mappings =
            project_enum_mappings(decisions.enum_mappings.as_deref(), &mut builder.meter)?;
        for module in &decisions.modules {
            let rust_module = module.module.to_rs();
            for member in &module.signatures {
                builder.signature(
                    member.rust_module.as_deref().unwrap_or(&rust_module),
                    member,
                )?;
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
                    enum_references: Vec::new(),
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
                        signature_ordinal: None,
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
        if let Some(async_tasks) = decisions.async_tasks.as_deref() {
            builder.async_tasks(async_tasks)?;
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
                effective_features: super::effective_features(),
                positions,
                exports: builder.exports,
                overloads,
                enum_mappings,
                model_nodes: builder.meter.nodes,
            },
            unmatched_symbols,
        })
    }
}

fn project_enum_mappings(
    mappings: Option<&[crate::emission::EnumMappingDecision]>,
    meter: &mut Meter<'_>,
) -> Result<Option<Vec<AnalyzedEnumMapping>>> {
    let Some(mappings) = mappings else {
        return Ok(None);
    };
    let mut projected = Vec::with_capacity(mappings.len());
    for mapping in mappings {
        meter.add()?;
        let family = match mapping.family {
            "flag_bits" => AnalyzedEnumFamily::FlagBits,
            "open_integer" => AnalyzedEnumFamily::OpenInteger,
            "open_string" => AnalyzedEnumFamily::OpenString,
            _ => return Err(invariant("unknown enum mapping family")),
        };
        let outcome = match mapping.outcome {
            "mapped" => AnalyzedEnumOutcome::Mapped,
            "fallback" => AnalyzedEnumOutcome::Fallback,
            "omitted" => AnalyzedEnumOutcome::Omitted,
            _ => return Err(invariant("unknown enum mapping outcome")),
        };
        let reason = match mapping.reason {
            "mapped" => AnalyzedEnumReason::Mapped,
            "metadata_absent" => AnalyzedEnumReason::MetadataAbsent,
            "metadata_unavailable" => AnalyzedEnumReason::MetadataUnavailable,
            "unsupported_policy" => AnalyzedEnumReason::UnsupportedPolicy,
            "unsupported_value" => AnalyzedEnumReason::UnsupportedValue,
            "configuration_disabled" => AnalyzedEnumReason::ConfigurationDisabled,
            "class_fallback" => AnalyzedEnumReason::ClassFallback,
            "mirror_fallback" => AnalyzedEnumReason::MirrorFallback,
            _ => return Err(invariant("unknown enum mapping reason")),
        };
        if (outcome == AnalyzedEnumOutcome::Mapped) != (reason == AnalyzedEnumReason::Mapped) {
            return Err(invariant("enum mapping outcome/reason mismatch"));
        }
        let mut rust_locations = Vec::with_capacity(mapping.rust_locations.len());
        for location in &mapping.rust_locations {
            rust_locations.push(AnalyzedOverloadLocation {
                bound_symbol: location.bound_symbol.clone(),
                rust_module: location.rust_module.clone(),
                scope: location.scope.clone(),
                member: location.member.clone(),
            });
        }
        rust_locations.sort();
        rust_locations.dedup();
        for _ in &rust_locations {
            meter.add()?;
        }
        if outcome == AnalyzedEnumOutcome::Omitted && !rust_locations.is_empty() {
            return Err(invariant("omitted enum has emitted Rust locations"));
        }
        projected.push(AnalyzedEnumMapping {
            symbol: mapping.symbol.clone(),
            family,
            outcome,
            reason,
            rust_locations,
        });
    }
    projected.sort_by(|left, right| left.symbol.cmp(&right.symbol));
    if projected
        .windows(2)
        .any(|pair| pair[0].symbol == pair[1].symbol)
    {
        return Err(invariant("duplicate enum mapping symbol"));
    }
    Ok(Some(projected))
}

fn project_overloads(
    groups: Option<&[crate::emission::OverloadAnalysisGroup]>,
    meter: &mut Meter<'_>,
) -> Result<Option<Vec<AnalyzedOverloadGroup>>> {
    let Some(groups) = groups else {
        return Ok(None);
    };
    let mut projected = Vec::new();
    for group in groups {
        meter.add()?;
        let mut signatures = Vec::new();
        for signature in &group.signatures {
            meter.add()?;
            let mut parameters = Vec::new();
            for parameter in &signature.parameters {
                meter.add()?;
                parameters.push(AnalyzedOverloadParameter {
                    name: parameter.name.clone(),
                    kind: parameter.kind,
                    annotation: parameter.annotation.clone(),
                    has_default: parameter.has_default,
                });
            }
            let mut rust_locations = Vec::new();
            for location in &signature.rust_locations {
                rust_locations.push(AnalyzedOverloadLocation {
                    bound_symbol: location.bound_symbol.clone(),
                    rust_module: location.rust_module.clone(),
                    scope: location.scope.clone(),
                    member: location.member.clone(),
                });
            }
            rust_locations.sort();
            rust_locations.dedup();
            for _ in &rust_locations {
                meter.add()?;
            }
            signatures.push(AnalyzedOverloadSignature {
                ordinal: signature.ordinal,
                parameters,
                return_annotation: signature.return_annotation.clone(),
                rust_locations,
            });
        }
        projected.push(AnalyzedOverloadGroup {
            symbol: group.symbol.clone(),
            symbol_kind: group.symbol_kind,
            signatures,
        });
    }
    projected.sort_by(|left, right| {
        left.symbol
            .cmp(&right.symbol)
            .then_with(|| left.symbol_kind.cmp(&right.symbol_kind))
    });
    Ok(Some(projected))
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
    slot_type: SlotType<'a>,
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
                let parameters = signature
                    .parameters
                    .iter()
                    .zip(&observed.bindings)
                    .enumerate();
                for (ordinal, ((name, lowered_type), binding)) in parameters {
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
                            slot_type: SlotType::Lowered(lowered_type),
                        },
                    )?;
                }
                let mut observation = Observation::callable(&observed.return_annotation, &source);
                let slot_type = match &signature.result {
                    SignatureResult::Lowered(lowered_type) => SlotType::Lowered(lowered_type),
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
                        slot_type,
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
                    let [(name, lowered_type)] = signature.parameters.as_slice() else {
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
                            slot_type: SlotType::Lowered(lowered_type),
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
                            slot_type: SlotType::Structural("()", Reason::SetterUnit),
                        },
                    )?;
                } else {
                    let SignatureResult::Lowered(lowered_type) = &signature.result else {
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
                            slot_type: SlotType::Lowered(lowered_type),
                        },
                    )?;
                }
            }
        }
        Ok(())
    }

    fn async_tasks(&mut self, tasks: &[crate::emission::AsyncTaskAnalysisDecision]) -> Result<()> {
        for task in tasks {
            if !self.selection.matches(&task.source)? {
                continue;
            }
            for helper in &task.helper_locations {
                if helper.bound_symbol != task.bound_symbol
                    || helper.rust_module != task.rust_module
                {
                    return Err(invariant("async helper context association"));
                }
                self.meter.add()?; // contextual awaited-result mapping
                let observation = Observation::callable(&task.annotation, &task.source);
                let components = components(
                    &task.awaited_type,
                    &task.lowered_type.decision.resolution,
                    &observation,
                    self.facts,
                    &mut self.meter,
                )?;
                let enum_references = enum_references(
                    &task.awaited_type,
                    &task.lowered_type.decision.resolution,
                    &mut self.meter,
                )?;
                self.meter.add()?; // actual helper result location
                let mapping = PositionMapping {
                    bound_symbol: task.bound_symbol.clone(),
                    declaring_member: task.declaring_member.clone(),
                    rust_module: task.rust_module.clone(),
                    python_parameter: None,
                    owned_type: task.lowered_type.decision.owned.to_string(),
                    parameter_type: task.lowered_type.decision.borrowed.to_string(),
                    emitted_type: task.lowered_type.tokens.to_string(),
                    direction: Direction::Owned,
                    annotation: observation.direct.clone(),
                    effective_annotation: observation.effective.clone(),
                    annotation_source: observation.source.clone(),
                    origin: observation.origin,
                    components,
                    enum_references,
                    locations: vec![RustLocation {
                        scope: rust_scope(&helper.location),
                        member: helper.helper_member.clone(),
                        parameter: None,
                    }],
                };
                self.insert(
                    PositionIdentity {
                        symbol: task.source.clone(),
                        symbol_kind: task.symbol_kind,
                        kind: PositionKind::AwaitedReturn,
                        signature_ordinal: None,
                    },
                    mapping,
                )?;

                for parameter in &helper.parameters {
                    let kind = match parameter.source_ordinal {
                        Some(ordinal) => PositionKind::Parameter { ordinal },
                        None => PositionKind::SyntheticParameter {
                            ordinal: parameter.parameter_ordinal,
                        },
                    };
                    // Uncorrelated helper parameters own exactly this identity; correlated
                    // overload positions for the same slot follow it in key order.
                    let identity = PositionIdentity {
                        symbol: task.source.clone(),
                        symbol_kind: task.symbol_kind,
                        kind,
                        signature_ordinal: None,
                    };
                    let in_context = |mapping: &PositionMapping| {
                        mapping.bound_symbol == helper.bound_symbol
                            && mapping.rust_module == helper.rust_module
                    };
                    #[cfg(test)]
                    async_task_tests::count_position_probe();
                    if !self
                        .positions
                        .get(&identity)
                        .is_some_and(|mappings| mappings.iter().any(in_context))
                    {
                        let last_overload = PositionIdentity {
                            signature_ordinal: Some(usize::MAX),
                            ..identity.clone()
                        };
                        let has_only_correlated_overload_positions = self
                            .positions
                            .range((Bound::Excluded(&identity), Bound::Included(&last_overload)))
                            .any(|(_, mappings)| {
                                #[cfg(test)]
                                async_task_tests::count_position_probe();
                                mappings.iter().any(in_context)
                            });
                        if has_only_correlated_overload_positions {
                            // Async facts carry no overload ordinal. Leave the helper's
                            // parameter location uncorrelated rather than guessing one.
                            continue;
                        }
                        return Err(invariant("async helper parameter association"));
                    }
                    self.meter.add()?; // actual helper parameter location
                    let mapping = self
                        .positions
                        .get_mut(&identity)
                        .ok_or_else(|| invariant("async helper parameter position"))?
                        .iter_mut()
                        .find(|mapping| in_context(mapping))
                        .ok_or_else(|| invariant("async helper parameter context"))?;
                    if mapping.emitted_type != parameter.lowered_type.tokens.to_string()
                        || mapping.owned_type != parameter.lowered_type.decision.owned.to_string()
                        || mapping.parameter_type
                            != parameter.lowered_type.decision.borrowed.to_string()
                    {
                        return Err(invariant("async helper parameter lowering"));
                    }
                    mapping.locations.push(RustLocation {
                        scope: rust_scope(&helper.location),
                        member: helper.helper_member.clone(),
                        parameter: Some(parameter.helper_ident.clone()),
                    });
                    mapping.locations.sort();
                    mapping.locations.dedup();
                }
            }
        }
        Ok(())
    }

    fn mapping(&mut self, context: &Context<'_>, slot: Slot<'_>) -> Result<()> {
        self.meter.add()?;
        let (owned_type, parameter_type, emitted_type, components, enum_references) =
            match slot.slot_type {
                SlotType::Lowered(lowered_type) => (
                    lowered_type.decision.owned.to_string(),
                    lowered_type.decision.borrowed.to_string(),
                    lowered_type.tokens.to_string(),
                    components(
                        &lowered_type.decision.input,
                        &lowered_type.decision.resolution,
                        &slot.observation,
                        self.facts,
                        &mut self.meter,
                    )?,
                    enum_references(
                        &lowered_type.decision.input,
                        &lowered_type.decision.resolution,
                        &mut self.meter,
                    )?,
                ),
                SlotType::Structural(tokens, reason) => (
                    tokens.to_owned(),
                    tokens.to_owned(),
                    tokens.to_owned(),
                    self.meter.structural_component(reason)?,
                    Vec::new(),
                ),
            };
        let mut locations = Vec::new();
        for location in &context.member.locations {
            self.meter.add()?;
            locations.push(RustLocation {
                scope: rust_scope(location),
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
                signature_ordinal: context.member.signature.signature_ordinal,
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
                enum_references,
                locations,
            },
        )
    }
}

fn rust_scope(location: &MemberLocation) -> RustScope {
    match location {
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

#[cfg(test)]
mod overload_tests {
    use super::*;
    use crate::GenerationBudget;
    use crate::emission::{
        EnumMappingDecision, OverloadAnalysisGroup, OverloadAnalysisLocation,
        OverloadAnalysisParameter, OverloadAnalysisSignature,
    };

    fn location(bound_symbol: &str, member: &str) -> OverloadAnalysisLocation {
        OverloadAnalysisLocation {
            bound_symbol: bound_symbol.to_owned(),
            rust_module: "pkg".to_owned(),
            scope: RustScope::Module,
            member: member.to_owned(),
        }
    }

    #[test]
    fn enum_mapping_projection_sorts_rows_and_deduplicates_actual_locations() {
        let mappings = vec![
            EnumMappingDecision {
                symbol: "pkg.ZFlags".to_owned(),
                family: "flag_bits",
                outcome: "mapped",
                reason: "mapped",
                rust_locations: vec![
                    location("pkg.ZFlags", "ZFlags"),
                    location("pkg.ZFlags", "ZFlags"),
                ],
            },
            EnumMappingDecision {
                symbol: "pkg.AOpen".to_owned(),
                family: "open_integer",
                outcome: "fallback",
                reason: "metadata_absent",
                rust_locations: Vec::new(),
            },
        ];
        let budget = BudgetTracker::new(GenerationBudget::default());
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };
        let projected = project_enum_mappings(Some(&mappings), &mut meter)
            .unwrap()
            .unwrap();
        assert_eq!(projected[0].symbol(), "pkg.AOpen");
        assert_eq!(projected[0].outcome(), AnalyzedEnumOutcome::Fallback);
        assert_eq!(projected[0].reason(), AnalyzedEnumReason::MetadataAbsent);
        assert_eq!(projected[1].family(), AnalyzedEnumFamily::FlagBits);
        assert_eq!(projected[1].rust_locations().len(), 1);
        assert_eq!(meter.nodes, 3);
        assert!(project_enum_mappings(None, &mut meter).unwrap().is_none());
        assert_eq!(
            project_enum_mappings(Some(&[]), &mut meter)
                .unwrap()
                .unwrap(),
            Vec::<AnalyzedEnumMapping>::new()
        );
    }

    #[test]
    fn enum_mapping_projection_rejects_mapped_fallback_and_omitted_locations() {
        let contradictory = [EnumMappingDecision {
            symbol: "pkg.Flags".to_owned(),
            family: "flag_bits",
            outcome: "fallback",
            reason: "mapped",
            rust_locations: Vec::new(),
        }];
        let budget = BudgetTracker::new(GenerationBudget::default());
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };
        assert!(project_enum_mappings(Some(&contradictory), &mut meter).is_err());

        let omitted_with_location = [EnumMappingDecision {
            symbol: "pkg.Open".to_owned(),
            family: "open_integer",
            outcome: "omitted",
            reason: "configuration_disabled",
            rust_locations: vec![location("pkg.Open", "Open")],
        }];
        assert!(project_enum_mappings(Some(&omitted_with_location), &mut meter).is_err());
    }

    #[test]
    fn overload_projection_keeps_declarations_sorts_and_deduplicates_locations() {
        let groups = vec![
            OverloadAnalysisGroup {
                symbol: "z.call".to_owned(),
                symbol_kind: SymbolKind::Function,
                signatures: Vec::new(),
            },
            OverloadAnalysisGroup {
                symbol: "a.call".to_owned(),
                symbol_kind: SymbolKind::Function,
                signatures: vec![OverloadAnalysisSignature {
                    ordinal: 1,
                    parameters: vec![
                        OverloadAnalysisParameter {
                            name: "x".to_owned(),
                            kind: "positional_or_keyword",
                            annotation: None,
                            has_default: false,
                        },
                        OverloadAnalysisParameter {
                            name: "y".to_owned(),
                            kind: "keyword_only",
                            annotation: Some("Any".to_owned()),
                            has_default: true,
                        },
                    ],
                    return_annotation: Some("int".to_owned()),
                    rust_locations: vec![
                        location("pkg.call", "call_overload_1"),
                        location("pkg.alias", "call_overload_1"),
                        location("pkg.alias", "call_overload_1"),
                    ],
                }],
            },
        ];
        let budget = BudgetTracker::new(GenerationBudget::default());
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };

        let projected = project_overloads(Some(&groups), &mut meter)
            .unwrap()
            .unwrap();
        assert_eq!(projected[0].symbol(), "a.call");
        let signature = &projected[0].signatures()[0];
        assert_eq!(signature.parameters()[0].annotation(), None);
        assert_eq!(signature.parameters()[1].annotation(), Some("Any"));
        assert_eq!(signature.return_annotation(), Some("int"));
        assert_eq!(signature.rust_locations().len(), 2);
        assert_eq!(signature.rust_locations()[0].bound_symbol(), "pkg.alias");

        let position = |signature_ordinal| PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::Return,
            signature_ordinal: Some(signature_ordinal),
        };
        assert_ne!(position(1), position(2));

        assert!(project_overloads(None, &mut meter).unwrap().is_none());
        assert_eq!(
            project_overloads(Some(&[]), &mut meter).unwrap().unwrap(),
            Vec::<AnalyzedOverloadGroup>::new()
        );
    }

    #[test]
    fn overload_projection_meters_unique_locations_only() {
        let groups = [OverloadAnalysisGroup {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            signatures: vec![OverloadAnalysisSignature {
                ordinal: 1,
                parameters: Vec::new(),
                return_annotation: None,
                rust_locations: vec![
                    location("pkg.call", "call_overload_1"),
                    location("pkg.call", "call_overload_1"),
                ],
            }],
        }];
        let budget = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 3,
            ..GenerationBudget::default()
        });
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };

        let projected = project_overloads(Some(&groups), &mut meter)
            .unwrap()
            .unwrap();
        let signature = &projected[0].signatures()[0];
        assert_eq!(signature.rust_locations().len(), 1);
        assert_eq!(meter.nodes, 3);
    }

    #[test]
    fn overload_projection_checks_model_budget_before_retaining_entities() {
        let groups = [OverloadAnalysisGroup {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            signatures: Vec::new(),
        }];
        let budget = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 0,
            ..GenerationBudget::default()
        });
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };

        let Err(crate::PyBindgenError::ResourceLimitExceeded(limit)) =
            project_overloads(Some(&groups), &mut meter)
        else {
            panic!("overload graph should fail with its model-node budget");
        };
        assert_eq!(limit.kind, ResourceKind::ModelNodes);
        assert_eq!(limit.phase, ResourcePhase::Emission);
        assert_eq!(limit.observed, 1);
        assert_eq!(limit.limit, 0);
        assert_eq!(meter.nodes, 0);
    }

    #[test]
    fn equal_parameter_declarations_keep_distinct_return_position_correlations() {
        let parameter = || OverloadAnalysisParameter {
            name: "value".to_owned(),
            kind: "positional_or_keyword",
            annotation: Some("int".to_owned()),
            has_default: false,
        };
        let groups = [OverloadAnalysisGroup {
            symbol: "pkg.convert".to_owned(),
            symbol_kind: SymbolKind::Function,
            signatures: vec![
                OverloadAnalysisSignature {
                    ordinal: 1,
                    parameters: vec![parameter()],
                    return_annotation: Some("int".to_owned()),
                    rust_locations: vec![location("pkg.convert", "convert_overload_1")],
                },
                OverloadAnalysisSignature {
                    ordinal: 2,
                    parameters: vec![parameter()],
                    return_annotation: Some("str".to_owned()),
                    rust_locations: vec![location("pkg.convert", "convert_overload_2")],
                },
            ],
        }];
        let budget = BudgetTracker::new(GenerationBudget::default());
        let mut meter = Meter {
            budget: &budget,
            nodes: 0,
        };

        let projected = project_overloads(Some(&groups), &mut meter)
            .unwrap()
            .unwrap();
        let signatures = projected[0].signatures();
        assert_eq!(signatures[0].parameters(), signatures[1].parameters());
        assert_eq!(signatures[0].return_annotation(), Some("int"));
        assert_eq!(signatures[1].return_annotation(), Some("str"));

        let mut positions = BTreeMap::new();
        for signature in signatures {
            positions.insert(
                PositionIdentity {
                    symbol: projected[0].symbol().to_owned(),
                    symbol_kind: projected[0].symbol_kind(),
                    kind: PositionKind::Return,
                    signature_ordinal: Some(signature.ordinal()),
                },
                signature.return_annotation(),
            );
        }
        assert_eq!(positions.len(), 2);
        assert_eq!(
            positions
                .get(&PositionIdentity {
                    symbol: "pkg.convert".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::Return,
                    signature_ordinal: Some(1),
                })
                .copied(),
            Some(Some("int"))
        );
        assert_eq!(
            positions
                .get(&PositionIdentity {
                    symbol: "pkg.convert".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::Return,
                    signature_ordinal: Some(2),
                })
                .copied(),
            Some(Some("str"))
        );
    }
}

#[cfg(test)]
mod async_task_tests {
    use super::*;

    thread_local! {
        static POSITION_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count_position_probe() {
        POSITION_PROBES.with(|probes| probes.set(probes.get() + 1));
    }
    use crate::GenerationBudget;
    use crate::annotation::{AnnotationForm, AnnotationOutcome, ParseFacts};
    use crate::emission::{
        AsyncTaskAnalysisDecision, AsyncTaskAnalysisLocation, AsyncTaskAnalysisParameter,
    };
    use crate::planning::LocalTypes;

    fn mapping(
        bound_symbol: &str,
        rust_module: &str,
        member: &str,
        kind: PositionKind,
        observation: &AnnotationObservation,
        lowered: &LoweredType,
    ) -> (PositionIdentity, PositionMapping) {
        let info = AnnotationInfo::from(observation);
        (
            PositionIdentity {
                symbol: "pkg.call".to_owned(),
                symbol_kind: SymbolKind::Function,
                kind,
                signature_ordinal: None,
            },
            PositionMapping {
                bound_symbol: bound_symbol.to_owned(),
                declaring_member: Some("pkg.call".to_owned()),
                rust_module: rust_module.to_owned(),
                python_parameter: None,
                owned_type: lowered.decision.owned.to_string(),
                parameter_type: lowered.decision.borrowed.to_string(),
                emitted_type: lowered.tokens.to_string(),
                direction: Direction::Owned,
                annotation: info.clone(),
                effective_annotation: info,
                annotation_source: Some("pkg.call".to_owned()),
                origin: TypeOrigin::Annotation,
                components: Vec::new(),
                enum_references: Vec::new(),
                locations: vec![RustLocation {
                    scope: RustScope::Module,
                    member: member.to_owned(),
                    parameter: None,
                }],
            },
        )
    }

    #[test]
    fn awaited_result_and_helper_parameters_keep_separate_correlated_locations() {
        use crate::planning::{LocalType, LocalTypes, Path};
        use std::rc::Rc;

        let budget = BudgetTracker::new(GenerationBudget::default());
        let facts = AnnotationFacts::default();
        let selection = SymbolSelection::new(None, &budget).unwrap();
        let ordinary_annotation = AnnotationObservation::Absent;
        let ordinary_type = Type::PyInt.into_rs_owned_observed(&LocalTypes::default());
        let canonical_enum = Rc::new(Path::from_py("enum_owner.Mode"));
        let enum_alias = LocalType::try_from_path(Path::from_rs("super::enum_owner::Mode"), true)
            .unwrap()
            .with_definition(canonical_enum);
        let enum_types = LocalTypes::from_maps(
            Rc::new(std::iter::once((Path::from_py("PublicMode"), enum_alias.clone())).collect()),
            Rc::new(std::iter::once((Path::from_py("consumer.PublicMode"), enum_alias)).collect()),
            None,
        )
        .in_module(Path::from_py("consumer"))
        .scoped_to(Path::from_py("consumer"))
        .with_enum_alias_identity(true);
        let awaited_type = Type::Optional(Box::new(Type::Other("PublicMode".to_owned())));
        let awaited_lowering = awaited_type.clone().into_rs_owned_observed(&enum_types);
        let awaited_owned_type = awaited_lowering.decision.owned.to_string();
        let enum_annotation = AnnotationObservation::Declared {
            form: AnnotationForm::Text,
            spelling: Some("Optional[PublicMode]".to_owned()),
            typed_numpy_spelling: None,
            literal_union_spelling: None,
            literal_union_fallback: None,
            outcome: AnnotationOutcome::Parsed,
            parse_facts: ParseFacts::default(),
        };
        let mut builder = Builder {
            facts: &facts,
            declared_source: true,
            meter: Meter {
                budget: &budget,
                nodes: 0,
            },
            positions: BTreeMap::new(),
            exports: Vec::new(),
            selection,
        };
        for (kind, member) in [
            (PositionKind::Parameter { ordinal: 0 }, "call"),
            (PositionKind::Return, "call"),
        ] {
            let (identity, mapping) = mapping(
                "pkg.call",
                "pkg",
                member,
                kind,
                &ordinary_annotation,
                &ordinary_type,
            );
            builder.insert(identity, mapping).unwrap();
        }
        let explicit_none = AnnotationObservation::Declared {
            form: AnnotationForm::NoneValue,
            spelling: Some("None".to_owned()),
            typed_numpy_spelling: None,
            literal_union_spelling: None,
            literal_union_fallback: None,
            outcome: AnnotationOutcome::Parsed,
            parse_facts: ParseFacts::default(),
        };
        let none_type = Type::PyNone;
        let none_lowering = none_type
            .clone()
            .into_rs_owned_observed_with_explicit_none(&LocalTypes::default(), true);
        builder
            .async_tasks(&[
                AsyncTaskAnalysisDecision {
                    source: "pkg.call".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    bound_symbol: "pkg.call".to_owned(),
                    declaring_member: Some("pkg.call".to_owned()),
                    rust_module: "pkg".to_owned(),
                    awaited_type,
                    annotation: enum_annotation,
                    lowered_type: awaited_lowering,
                    helper_locations: vec![AsyncTaskAnalysisLocation {
                        bound_symbol: "pkg.call".to_owned(),
                        rust_module: "pkg".to_owned(),
                        helper_member: "call_task".to_owned(),
                        location: MemberLocation::Module,
                        parameters: vec![AsyncTaskAnalysisParameter {
                            source_ordinal: Some(0),
                            parameter_ordinal: 0,
                            helper_ident: "value".to_owned(),
                            lowered_type: ordinary_type,
                        }],
                    }],
                },
                AsyncTaskAnalysisDecision {
                    source: "pkg.none_call".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    bound_symbol: "pkg.none_call".to_owned(),
                    declaring_member: Some("pkg.none_call".to_owned()),
                    rust_module: "pkg".to_owned(),
                    awaited_type: none_type,
                    annotation: explicit_none,
                    lowered_type: none_lowering,
                    helper_locations: vec![AsyncTaskAnalysisLocation {
                        bound_symbol: "pkg.none_call".to_owned(),
                        rust_module: "pkg".to_owned(),
                        helper_member: "none_call_task".to_owned(),
                        location: MemberLocation::Module,
                        parameters: Vec::new(),
                    }],
                },
            ])
            .unwrap();

        let parameter = &builder.positions[&PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::Parameter { ordinal: 0 },
            signature_ordinal: None,
        }];
        assert_eq!(parameter[0].locations.len(), 2);
        assert_eq!(parameter[0].locations[1].member, "call_task");
        assert_eq!(
            parameter[0].locations[1].parameter.as_deref(),
            Some("value")
        );

        let raw_return = &builder.positions[&PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::Return,
            signature_ordinal: None,
        }];
        assert_eq!(raw_return[0].locations.len(), 1);
        assert_eq!(raw_return[0].locations[0].member, "call");

        let awaited = &builder.positions[&PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::AwaitedReturn,
            signature_ordinal: None,
        }];
        assert_eq!(awaited[0].owned_type, awaited_owned_type);
        assert_eq!(awaited[0].annotation.status, AnnotationStatus::Text);
        assert_eq!(awaited[0].locations[0].member, "call_task");
        assert_eq!(awaited[0].enum_references.len(), 1);
        assert_eq!(awaited[0].enum_references[0].path, [0]);
        assert_eq!(
            awaited[0].enum_references[0].bound_symbol,
            "consumer.PublicMode"
        );
        assert_eq!(awaited[0].enum_references[0].symbol, "enum_owner.Mode");

        let explicit_none = &builder.positions[&PositionIdentity {
            symbol: "pkg.none_call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::AwaitedReturn,
            signature_ordinal: None,
        }];
        assert_eq!(
            explicit_none[0].annotation.status,
            AnnotationStatus::NoneValue
        );
        assert_eq!(
            explicit_none[0].annotation.spelling.as_deref(),
            Some("None")
        );
    }

    #[test]
    fn awaited_positions_fail_at_the_model_node_budget() {
        let budget = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 0,
            ..GenerationBudget::default()
        });
        let facts = AnnotationFacts::default();
        let mut builder = Builder {
            facts: &facts,
            declared_source: true,
            meter: Meter {
                budget: &budget,
                nodes: 0,
            },
            positions: BTreeMap::new(),
            exports: Vec::new(),
            selection: SymbolSelection::new(None, &budget).unwrap(),
        };
        let awaited_type = Type::PyInt;
        let task = AsyncTaskAnalysisDecision {
            source: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            bound_symbol: "pkg.call".to_owned(),
            declaring_member: None,
            rust_module: "pkg".to_owned(),
            awaited_type: awaited_type.clone(),
            annotation: AnnotationObservation::Absent,
            lowered_type: awaited_type.into_rs_owned_observed(&LocalTypes::default()),
            helper_locations: vec![AsyncTaskAnalysisLocation {
                bound_symbol: "pkg.call".to_owned(),
                rust_module: "pkg".to_owned(),
                helper_member: "call_task".to_owned(),
                location: MemberLocation::Module,
                parameters: Vec::new(),
            }],
        };
        assert!(matches!(
            builder.async_tasks(&[task]),
            Err(crate::PyBindgenError::ResourceLimitExceeded(error))
                if error.kind == ResourceKind::ModelNodes
        ));
    }

    #[test]
    fn async_metadata_does_not_guess_an_overload_ordinal_for_helper_parameters() {
        let budget = BudgetTracker::new(GenerationBudget::default());
        let facts = AnnotationFacts::default();
        let mut builder = Builder {
            facts: &facts,
            declared_source: true,
            meter: Meter {
                budget: &budget,
                nodes: 0,
            },
            positions: BTreeMap::new(),
            exports: Vec::new(),
            selection: SymbolSelection::new(None, &budget).unwrap(),
        };
        let annotation = AnnotationObservation::Absent;
        let parameter_type = Type::PyInt.into_rs_owned_observed(&LocalTypes::default());
        let (mut identity, mapping) = mapping(
            "pkg.call",
            "pkg",
            "call_overload_1",
            PositionKind::Parameter { ordinal: 0 },
            &annotation,
            &parameter_type,
        );
        identity.signature_ordinal = Some(1);
        builder.insert(identity, mapping).unwrap();
        let awaited_type = Type::PyString;
        let task = AsyncTaskAnalysisDecision {
            source: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            bound_symbol: "pkg.call".to_owned(),
            declaring_member: Some("pkg.call".to_owned()),
            rust_module: "pkg".to_owned(),
            awaited_type: awaited_type.clone(),
            annotation,
            lowered_type: awaited_type.into_rs_owned_observed(&LocalTypes::default()),
            helper_locations: vec![AsyncTaskAnalysisLocation {
                bound_symbol: "pkg.call".to_owned(),
                rust_module: "pkg".to_owned(),
                helper_member: "call_task".to_owned(),
                location: MemberLocation::Module,
                parameters: vec![AsyncTaskAnalysisParameter {
                    source_ordinal: Some(0),
                    parameter_ordinal: 0,
                    helper_ident: "value".to_owned(),
                    lowered_type: parameter_type,
                }],
            }],
        };
        builder.async_tasks(&[task]).unwrap();
        let overload_parameter = &builder.positions[&PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::Parameter { ordinal: 0 },
            signature_ordinal: Some(1),
        }];
        assert_eq!(overload_parameter[0].locations.len(), 1);
        assert!(builder.positions.contains_key(&PositionIdentity {
            symbol: "pkg.call".to_owned(),
            symbol_kind: SymbolKind::Function,
            kind: PositionKind::AwaitedReturn,
            signature_ordinal: None,
        }));
    }

    #[test]
    fn helper_parameters_resolve_their_position_by_key_not_by_scanning() {
        let mut counts = Vec::new();
        for count in [64_usize, 128] {
            let budget = BudgetTracker::new(GenerationBudget::default());
            let facts = AnnotationFacts::default();
            let mut builder = Builder {
                facts: &facts,
                declared_source: true,
                meter: Meter {
                    budget: &budget,
                    nodes: 0,
                },
                positions: BTreeMap::new(),
                exports: Vec::new(),
                selection: SymbolSelection::new(None, &budget).unwrap(),
            };
            let annotation = AnnotationObservation::Absent;
            let parameter_type = Type::PyInt.into_rs_owned_observed(&LocalTypes::default());
            for ordinal in 0..count {
                for symbol in ["pkg.call".to_owned(), format!("pkg.other{ordinal}")] {
                    let (mut identity, mapping) = mapping(
                        "pkg.call",
                        "pkg",
                        "call",
                        PositionKind::Parameter { ordinal },
                        &annotation,
                        &parameter_type,
                    );
                    identity.symbol = symbol;
                    builder.insert(identity, mapping).unwrap();
                }
            }
            // The replaced association filtered every position, including the awaited
            // result inserted first, once per helper parameter.
            let scanned_visits = count * (builder.positions.len() + 1);
            let awaited_type = Type::PyString;
            let task = AsyncTaskAnalysisDecision {
                source: "pkg.call".to_owned(),
                symbol_kind: SymbolKind::Function,
                bound_symbol: "pkg.call".to_owned(),
                declaring_member: Some("pkg.call".to_owned()),
                rust_module: "pkg".to_owned(),
                awaited_type: awaited_type.clone(),
                annotation: AnnotationObservation::Absent,
                lowered_type: awaited_type.into_rs_owned_observed(&LocalTypes::default()),
                helper_locations: vec![AsyncTaskAnalysisLocation {
                    bound_symbol: "pkg.call".to_owned(),
                    rust_module: "pkg".to_owned(),
                    helper_member: "call_task".to_owned(),
                    location: MemberLocation::Module,
                    parameters: (0..count)
                        .map(|ordinal| AsyncTaskAnalysisParameter {
                            source_ordinal: Some(ordinal),
                            parameter_ordinal: ordinal,
                            helper_ident: format!("value{ordinal}"),
                            lowered_type: parameter_type.clone(),
                        })
                        .collect(),
                }],
            };
            POSITION_PROBES.with(|probes| probes.set(0));
            builder.async_tasks(&[task]).unwrap();
            for ordinal in 0..count {
                let locations = &builder.positions[&PositionIdentity {
                    symbol: "pkg.call".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::Parameter { ordinal },
                    signature_ordinal: None,
                }][0]
                    .locations;
                assert_eq!(locations.len(), 2);
                assert!(
                    locations
                        .iter()
                        .any(|location| location.parameter.as_deref()
                            == Some(format!("value{ordinal}").as_str()))
                );
            }
            counts.push((scanned_visits, POSITION_PROBES.with(std::cell::Cell::get)));
        }
        assert_eq!(counts, [(64 * 129, 64), (128 * 257, 128)]);
    }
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
                ..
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
            Direction::Owned,
            path.is_empty(),
        );
        let parameter_reasons = if path.is_empty() {
            reasons(
                input,
                &resolution.mapping,
                observation,
                facts,
                Direction::Parameter,
                true,
            )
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

fn enum_references(
    input: &Type,
    resolution: &Resolution,
    meter: &mut Meter<'_>,
) -> Result<Vec<EnumReference>> {
    let mut pending = vec![(input, resolution, Vec::new())];
    let mut references = Vec::new();
    while let Some((input, resolution, path)) = pending.pop() {
        if let Some(reference) = resolution
            .reference
            .as_deref()
            .and_then(|reference| reference.enum_reference.as_ref())
        {
            references.push(EnumReference {
                path: path.clone(),
                bound_symbol: reference.bound_symbol.to_py(),
                symbol: reference.symbol.to_py(),
            });
        }
        for (index, child) in resolution.children.iter().enumerate().rev() {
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
            .ok_or_else(|| invariant("enum reference lowering child"))?;
            let mut child_path = path.clone();
            child_path.push(index);
            pending.push((child_type, child, child_path));
        }
    }
    references.sort();
    references.dedup();
    for _ in &references {
        meter.add()?;
    }
    Ok(references)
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
    direction: Direction,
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
        Mapping::LiteralUnion => Reason::Mapped,
        Mapping::LiteralUnionFallback(reason) => match reason {
            crate::typing::literal_union::FallbackReason::Overlapping => {
                Reason::LiteralUnionAmbiguous
            }
            crate::typing::literal_union::FallbackReason::TooManyBranches
            | crate::typing::literal_union::FallbackReason::TooManyLiteralValues
            | crate::typing::literal_union::FallbackReason::TooDeep => Reason::LiteralUnionLimit,
            crate::typing::literal_union::FallbackReason::Empty
            | crate::typing::literal_union::FallbackReason::UnsupportedSyntax
            | crate::typing::literal_union::FallbackReason::UnsupportedScalar => {
                Reason::LiteralUnionUnsupported
            }
        },
        #[cfg(feature = "numpy")]
        Mapping::Numpy => Reason::NumpyUntyped,
        #[cfg(feature = "numpy")]
        Mapping::TypedNumpy => Reason::Mapped,
        Mapping::Local { .. } => match input {
            Type::Other(name) if name.contains('[') => Reason::LocalArgumentsErased,
            _ => Reason::Mapped,
        },
        Mapping::Direct => match input {
            Type::IpV4Addr | Type::IpV6Addr if direction == Direction::Owned => {
                Reason::IpAddressWidened
            }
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
