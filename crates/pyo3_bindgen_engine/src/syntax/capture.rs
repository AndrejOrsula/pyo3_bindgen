//! Python-free capture projection, separate from ordinary Rust emission.
//! Discovery completeness stays separate from representation losses.

use std::collections::{BTreeMap, BTreeSet};

use super::{Class, Function, FunctionType, MethodType, Module, Property, PyEnum};
use crate::{
    Config, Result,
    annotation::{
        AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
        ParseCause, PropertyTypeOrigin, UninspectedReason,
    },
    planning::Type,
    report::{
        DiagnosticCode, DiscoveryOutcome, DomainDiagnostic, DomainSeverity, KnownDiagnosticCode,
    },
    resource::{BudgetTracker, ResourceKind, ResourcePhase},
    schema::{
        ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr,
        ImportIr, MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
    },
};

pub(crate) use crate::capture::{
    CaptureDiscovery as DiscoveryStatus, CaptureLoss as Loss, CaptureLossReason as LossReason,
    CaptureObservation as AcquisitionObservation, CapturePosition as Position,
};

#[derive(Debug)]
pub(crate) struct Projection {
    pub(crate) schema: SchemaIr,
    pub(crate) losses: Vec<Loss>,
    pub(crate) discovery: DiscoveryStatus,
    pub(crate) overloads: Option<Vec<crate::overload::OverloadGroup>>,
    pub(crate) async_callables: Option<Vec<crate::async_metadata::AsyncCallable>>,
    pub(crate) nested_owners: Option<crate::nested_metadata::NestedOwners>,
}

type AcquisitionKey = (String, Option<String>, Option<String>);

enum AsyncAnnotationResult {
    Available(Option<String>),
    Unavailable(LossReason),
}

enum AsyncRecordFact {
    Unique(Option<String>),
    Conflicting,
}

fn async_position(role: crate::annotation::AsyncRole) -> Position {
    match role {
        crate::annotation::AsyncRole::Callable => Position::Return,
        crate::annotation::AsyncRole::Getter => Position::Getter,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AnnotationSlot {
    Parameter(usize),
    Return,
    Getter,
    Setter,
}

#[derive(Clone, Copy)]
enum MemberKind {
    Inherent,
    Method,
    Property,
}

struct Projector<'a> {
    facts: &'a AnnotationFacts,
    include_docs: bool,
    typed_numpy: bool,
    classes: BTreeMap<String, &'a Class>,
    class_modules: BTreeMap<String, String>,
    annotation_imports: BTreeMap<String, Option<String>>,
    nominal_paths: BTreeSet<String>,
    losses: BTreeSet<Loss>,
    discovery_complete: bool,
    acquisition_observations: BTreeMap<AcquisitionKey, u64>,
    budget: &'a BudgetTracker,
    nodes: usize,
    metadata_nodes: usize,
    visits: usize,
    represented_overloads: BTreeSet<String>,
    async_metadata_sites: BTreeSet<(String, crate::async_metadata::AsyncRole)>,
    emitted_async_sites: BTreeMap<(String, crate::annotation::AsyncRole), BTreeSet<String>>,
    enum_value_entries: &'a BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    enum_value_observations: &'a BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    enum_alias_identity: bool,
    enum_alias_paths: BTreeMap<(String, String), Option<String>>,
    nested_owners: Option<&'a crate::nested_metadata::NestedOwners>,
    nested_class_scopes: Option<BTreeSet<String>>,
}

pub(crate) fn checkpoint(budget: &BudgetTracker) -> Result<()> {
    budget.checkpoint_wall(ResourcePhase::Normalization)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Normalization)
}

fn overload_annotation_nodes(annotation: &str) -> usize {
    annotation.chars().fold(1usize, |nodes, character| {
        nodes.saturating_add(match character {
            '[' | '(' | ',' | ';' => 1,
            '|' => 2,
            _ => 0,
        })
    })
}

/// Reject excessive depth before any recursive projection or schema indexing.
pub(crate) fn check_input(
    modules: &[Module],
    facts: &AnnotationFacts,
    diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
) -> Result<()> {
    checkpoint(budget)?;
    let mut observations = facts
        .capture_resource_nodes()
        .saturating_add(diagnostics.len());
    let mut pending = modules
        .iter()
        .map(|module| (module, 0usize))
        .collect::<Vec<_>>();
    let mut visits = 0usize;
    while let Some((module, depth)) = pending.pop() {
        if depth > crate::schema_validation::MAX_SUBMODULE_DEPTH {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "capture submodule nesting exceeds the supported depth ({})",
                crate::schema_validation::MAX_SUBMODULE_DEPTH,
            )));
        }
        observations = observations.saturating_add(module.diagnostics.len());
        pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
        visits += 1;
        if visits % 128 == 0 {
            checkpoint(budget)?;
        }
    }
    budget.check_structure(
        ResourcePhase::Normalization,
        crate::normalized::structural_resources(modules),
    )?;
    budget.check_whole_resource(
        ResourceKind::ModelNodes,
        ResourcePhase::Normalization,
        observations as u128,
    )?;
    checkpoint(budget)
}

/// Project only acquired modules. Callers finish dependency discovery and meter
/// this input before entering this Python-free boundary.
#[cfg(test)]
pub(crate) fn project(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
) -> Result<Projection> {
    project_with_diagnostics(modules, facts, cfg, &[])
}

#[cfg(test)]
pub(crate) fn project_with_diagnostics(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
) -> Result<Projection> {
    let budget = BudgetTracker::new(crate::GenerationBudget::default());
    project_metered(
        modules,
        facts,
        cfg,
        dependency_diagnostics,
        &budget,
        false,
        false,
        &BTreeMap::new(),
        &BTreeMap::new(),
        false,
        false,
        false,
    )
}

#[cfg(test)]
// Keep each independent metering input visible at this test-only projection seam.
#[expect(clippy::too_many_arguments)]
pub(crate) fn project_metered(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
    typed_numpy: bool,
    include_overloads: bool,
    enum_value_entries: &'_ BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    enum_value_observations: &'_ BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    flag_enum_values: bool,
    open_enum_values: bool,
    enum_alias_identity: bool,
) -> Result<Projection> {
    project_metered_with_nested(
        modules,
        facts,
        cfg,
        dependency_diagnostics,
        budget,
        typed_numpy,
        include_overloads,
        enum_value_entries,
        enum_value_observations,
        flag_enum_values,
        open_enum_values,
        enum_alias_identity,
        None,
    )
}

// Keep the existing capture projection inputs explicit: they represent independent
// opt-ins and bounded sidecars, and are assembled at the Codegen boundary.
#[expect(clippy::too_many_arguments)]
pub(crate) fn project_metered_with_nested(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
    typed_numpy: bool,
    include_overloads: bool,
    enum_value_entries: &'_ BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    enum_value_observations: &'_ BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    flag_enum_values: bool,
    open_enum_values: bool,
    enum_alias_identity: bool,
    nested_owners: Option<&crate::nested_metadata::NestedOwners>,
) -> Result<Projection> {
    check_input(modules, facts, dependency_diagnostics, budget)?;
    let capture_overloads = include_overloads;
    let overloads_inspected = facts.overload_normalization();
    let mut projector = Projector {
        facts,
        include_docs: cfg.generate_docs,
        typed_numpy,
        classes: BTreeMap::new(),
        class_modules: BTreeMap::new(),
        annotation_imports: BTreeMap::new(),
        nominal_paths: BTreeSet::new(),
        losses: BTreeSet::new(),
        discovery_complete: true,
        acquisition_observations: BTreeMap::new(),
        budget,
        nodes: 0,
        metadata_nodes: 0,
        visits: 0,
        represented_overloads: BTreeSet::new(),
        async_metadata_sites: BTreeSet::new(),
        emitted_async_sites: BTreeMap::new(),
        enum_value_entries,
        enum_value_observations,
        enum_alias_identity,
        enum_alias_paths: BTreeMap::new(),
        nested_owners,
        nested_class_scopes: None,
    };
    projector.capture_enum_value_losses()?;
    if let Some(owners) = nested_owners {
        projector.reserve_metadata(owners.len())?;
        projector.reserve_metadata(owners.len().saturating_mul(2))?;
        projector.nested_class_scopes = Some(
            owners
                .iter()
                .flat_map(|(class, owner)| [class.clone(), owner.clone()])
                .collect(),
        );
        let mut pending = modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            projector.tick()?;
            let module_path = module.name.to_py();
            for import in &module.imports {
                projector.tick()?;
                let origin = import.origin.to_py();
                if !projector
                    .nested_class_scopes
                    .as_ref()
                    .is_some_and(|scopes| scopes.contains(&origin))
                {
                    continue;
                }
                let target = import.target.to_py();
                let Some(local) = target
                    .strip_prefix(&module_path)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                else {
                    continue;
                };
                if local.is_empty() || local.contains('.') {
                    continue;
                }
                if let Some(existing) = projector.annotation_imports.get_mut(&target) {
                    if existing.as_deref() != Some(origin.as_str()) {
                        *existing = None;
                    }
                } else {
                    projector.reserve_metadata(1)?;
                    projector.annotation_imports.insert(target, Some(origin));
                }
            }
            pending.extend(&module.submodules);
        }
    }
    for diagnostic in dependency_diagnostics {
        projector.acquisition_diagnostic(diagnostic, "<dependency>")?;
    }
    let mut pending = modules.iter().collect::<Vec<_>>();
    let mut canonical_enum_paths = BTreeSet::new();
    while let Some(module) = pending.pop() {
        projector.tick()?;
        let module_path = module.name.to_py();
        for diagnostic in &module.diagnostics {
            projector.acquisition_diagnostic(diagnostic, &module_path)?;
        }
        for class in &module.classes {
            projector.reserve(2)?;
            let class_path = class.name.to_py();
            projector.classes.insert(class_path.clone(), class);
            if nested_owners.is_some() {
                projector.reserve_metadata(1)?;
                projector
                    .class_modules
                    .insert(class_path.clone(), module.name.to_py());
            }
            projector.nominal_paths.insert(class_path);
            for failure in facts.class_failures(&class.name.to_py()) {
                use crate::annotation::ClassAnnotationIssue;
                let code = match failure.issue {
                    ClassAnnotationIssue::HierarchyUnavailable => {
                        "capture_class_hierarchy_unavailable"
                    }
                    ClassAnnotationIssue::OwnerDictionaryUnavailable => {
                        "capture_class_dictionary_unavailable"
                    }
                    ClassAnnotationIssue::DeclarationsUnavailable => {
                        "capture_class_declarations_unknown"
                    }
                    ClassAnnotationIssue::DeferredAnnotationsUnreadable => {
                        "capture_class_deferred_annotations_unreadable"
                    }
                    ClassAnnotationIssue::MappingUnreadable => {
                        "capture_class_annotation_mapping_unreadable"
                    }
                    ClassAnnotationIssue::EntryUnreadable => {
                        "capture_class_annotation_entry_unreadable"
                    }
                    ClassAnnotationIssue::NameInvalid => "capture_class_annotation_name_invalid",
                };
                projector.discovery_complete = false;
                projector.observe_acquisition(
                    code,
                    Some(class.name.to_py()),
                    Some(failure.owner.clone()),
                )?;
            }
        }
        for py_enum in &module.enums {
            let enum_path = py_enum.name.to_py();
            let is_supported_flag = enum_value_entries.get(&enum_path).is_some_and(|entry| {
                entry.path == enum_path
                    && entry.support == crate::enum_metadata::MetadataSupport::Supported
                    && matches!(
                        &entry.family,
                        crate::enum_metadata::EnumFamily::FlagBits { .. }
                    )
                    && enum_value_observations
                        .get(&enum_path)
                        .is_some_and(|outcome| {
                            matches!(
                                outcome,
                                crate::live_enum_values::LiveEnumValuesResult::Recognized { .. }
                            )
                        })
                    && flag_enum_values
            });
            if !matches!(
                py_enum.kind,
                super::enumeration::PyEnumKind::Flag | super::enumeration::PyEnumKind::IntFlag
            ) {
                projector.reserve(1)?;
                projector.nominal_paths.insert(enum_path.clone());
                if enum_alias_identity && canonical_enum_paths.insert(enum_path) {
                    projector.reserve_metadata(1)?;
                }
            } else if is_supported_flag
                && enum_alias_identity
                && canonical_enum_paths.insert(enum_path)
            {
                projector.reserve_metadata(1)?;
            }
        }
        projector.reserve(module.type_vars.len())?;
        projector
            .nominal_paths
            .extend(module.type_vars.iter().map(|item| item.name.to_py()));
        pending.extend(&module.submodules);
    }
    if projector.enum_alias_identity {
        let mut pending = modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            projector.tick()?;
            for import in &module.imports {
                projector.tick()?;
                if canonical_enum_paths.contains(&import.origin.to_py()) {
                    let alias_path = import.target.to_py();
                    if projector.nominal_paths.insert(alias_path) {
                        projector.reserve_metadata(1)?;
                    }
                    let key = (module.name.to_py(), import.origin.to_py());
                    if let Some(existing) = projector.enum_alias_paths.get_mut(&key) {
                        if existing.as_deref() != Some(import.target.to_py().as_str()) {
                            *existing = None;
                        }
                    } else {
                        projector.reserve_metadata(1)?;
                        projector
                            .enum_alias_paths
                            .insert(key, Some(import.target.to_py()));
                    }
                }
            }
            pending.extend(&module.submodules);
        }
    }
    let mut schema = SchemaIr {
        modules: modules
            .iter()
            .map(|module| projector.module(module))
            .collect::<Result<_>>()?,
    };
    let async_callables = projector.project_async_callables()?;
    // Side facts are a separate derived capture graph even though they refer to members
    // already represented by EnumIr. Charge them independently before retaining them.
    let mut pending = schema.modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        projector.tick()?;
        for item in &module.enums {
            projector.tick()?;
            if let Some(entry) = enum_value_entries.get(&item.name).filter(|entry| {
                entry.path == item.name
                    && entry.support == crate::enum_metadata::MetadataSupport::Supported
                    && match &entry.family {
                        crate::enum_metadata::EnumFamily::FlagBits { .. } => {
                            item.is_flag && !item.is_open && !item.string_backed
                        }
                        crate::enum_metadata::EnumFamily::OpenInteger => {
                            item.is_open && !item.is_flag && !item.string_backed
                        }
                        crate::enum_metadata::EnumFamily::OpenString => {
                            item.is_open && !item.is_flag && item.string_backed
                        }
                    }
            }) {
                projector.reserve_metadata(1usize.saturating_add(entry.members.len()))?;
            }
        }
        pending.extend(module.submodules.iter());
    }
    // Retained definitions are portable input for later emission policies. Do not
    // hide invalid captured surfaces behind this run's disabled Rust categories.
    let validation_cfg = Config::default();
    projector.repair_graph(&mut schema, &validation_cfg)?;
    projector.check_annotation_contexts(&mut schema)?;
    // A collection of individually plausible declarations is not yet valid IR.
    budget.check_structure(
        ResourcePhase::Validation,
        crate::external_ir::ExternalIrState::schema_resources(&schema),
    )?;
    checkpoint(budget)?;
    // Rich enum semantics are valid only with matching supported side facts and an explicit
    // producer opt-in. The validator still applies every ordinary schema and ownership check.
    let validation_options = crate::GenerationOptions::new()
        .with_flag_enum_values(flag_enum_values)
        .with_open_enum_values(open_enum_values)
        .with_enum_alias_identity(enum_alias_identity)
        .with_nested_classes(nested_owners.is_some());
    crate::schema_validation::validate_schema_with_enum_values(
        &schema,
        &validation_cfg,
        &validation_options,
        enum_value_entries,
    )?;
    let acquired_overload_nodes = if capture_overloads && overloads_inspected {
        facts
            .selection_overload_groups()
            .iter()
            .fold(0usize, |nodes, group| {
                group
                    .signatures
                    .iter()
                    .fold(nodes.saturating_add(1), |nodes, signature| {
                        let annotation_nodes = signature.parameters.iter().fold(
                            overload_annotation_nodes(&signature.return_type),
                            |nodes, parameter| {
                                nodes.saturating_add(overload_annotation_nodes(
                                    &parameter.annotation,
                                ))
                            },
                        );
                        nodes
                            .saturating_add(1)
                            .saturating_add(signature.parameters.len())
                            .saturating_add(annotation_nodes)
                    })
            })
    } else {
        0
    };
    budget.check_whole_resource(
        ResourceKind::ModelNodes,
        ResourcePhase::Normalization,
        (facts
            .capture_resource_nodes()
            .saturating_add(projector.metadata_nodes)
            .saturating_add(acquired_overload_nodes)) as u128,
    )?;
    let overloads = if capture_overloads && overloads_inspected {
        let groups = facts.selection_overload_groups();
        let estimated_bytes =
            groups
                .iter()
                .filter(|group| group.kind.is_some())
                .fold(0usize, |bytes, group| {
                    let signatures = group.signatures.iter().fold(0usize, |bytes, signature| {
                        signature.parameters.iter().fold(
                            bytes
                                .saturating_add(signature.return_type.len().saturating_mul(6))
                                .saturating_add(128),
                            |bytes, parameter| {
                                bytes
                                    .saturating_add(parameter.name.len().saturating_mul(6))
                                    .saturating_add(parameter.annotation.len().saturating_mul(6))
                                    .saturating_add(128)
                            },
                        )
                    });
                    bytes
                        .saturating_add(group.path.len().saturating_mul(6))
                        .saturating_add(signatures)
                        .saturating_add(128)
                });
        let mut candidate = if estimated_bytes > 64 * 1024 * 1024 {
            Vec::new()
        } else {
            groups
                .iter()
                .filter_map(|group| {
                    if !group.capture_representable {
                        return None;
                    }
                    Some(crate::overload::OverloadGroup {
                        path: group.path.clone(),
                        kind: group.kind.clone()?,
                        signatures: group.signatures.clone(),
                    })
                })
                .collect::<Vec<_>>()
        };
        candidate.sort_by(|left, right| left.path.cmp(&right.path));
        let mut path_counts = BTreeMap::new();
        for group in &candidate {
            *path_counts.entry(group.path.clone()).or_insert(0usize) += 1;
        }
        candidate.retain(|group| path_counts.get(&group.path) == Some(&1));
        let metadata = serde_json::to_value(&candidate)
            .ok()
            .and_then(|mut wire| {
                let groups = wire.as_array_mut()?;
                for group in groups {
                    let signatures = group.get_mut("signatures")?.as_array_mut()?;
                    for signature in signatures {
                        let parameters = signature.get_mut("parameters")?.as_array_mut()?;
                        for parameter in parameters {
                            let kind = match parameter.get("kind")?.as_str()? {
                                "PositionalOnly" => "positional_only",
                                "PositionalOrKeyword" => "positional_or_keyword",
                                "VarPositional" => "var_positional",
                                "KeywordOnly" => "keyword_only",
                                "VarKeyword" => "var_keyword",
                                _ => return None,
                            };
                            parameter["kind"] = serde_json::Value::String(kind.to_owned());
                        }
                    }
                }
                serde_json::to_string(&wire).ok()
            })
            .and_then(|encoded| crate::overload::OverloadMetadata::parse_json_array(&encoded).ok());
        let overloads = if let Some(metadata) = metadata {
            let model_nodes = metadata.model_nodes().ok_or_else(|| {
                crate::PyBindgenError::CodegenError(
                    "capture overload model node count overflow".into(),
                )
            })?;
            budget.check_whole_resource(
                ResourceKind::ModelNodes,
                ResourcePhase::Normalization,
                (facts
                    .capture_resource_nodes()
                    .saturating_add(projector.metadata_nodes)
                    .saturating_add(model_nodes)) as u128,
            )?;
            let depth = metadata.max_recursion_depth().ok_or_else(|| {
                crate::PyBindgenError::CodegenError(
                    "capture overload recursion depth overflow".into(),
                )
            })?;
            budget.check_whole_resource(
                ResourceKind::RecursionDepth,
                ResourcePhase::Normalization,
                depth as u128,
            )?;
            if metadata.validate_against(&schema).is_ok() {
                metadata.groups().to_vec()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        projector
            .represented_overloads
            .extend(overloads.iter().map(|group| group.path.clone()));
        Some(overloads)
    } else {
        None
    };
    if capture_overloads && !overloads_inspected {
        projector.loss(
            "<overloads>",
            Position::Definition,
            LossReason::OverloadsUnavailable,
        )?;
    }
    projector.capture_observation_losses(&schema)?;
    checkpoint(budget)?;
    Ok(Projection {
        schema,
        losses: projector.losses.into_iter().collect(),
        discovery: DiscoveryStatus {
            complete: projector.discovery_complete,
            observations: projector
                .acquisition_observations
                .into_iter()
                .map(
                    |((code, path, owner), occurrences)| AcquisitionObservation {
                        code,
                        path,
                        owner,
                        occurrences,
                    },
                )
                .collect(),
        },
        overloads,
        async_callables: (!async_callables.is_empty()).then_some(async_callables),
        nested_owners: nested_owners.cloned(),
    })
}

impl Projector<'_> {
    fn project_async_callables(&mut self) -> Result<Vec<crate::async_metadata::AsyncCallable>> {
        use crate::async_metadata::{AsyncCallable, AsyncRole as MetadataRole};

        if !self.facts.async_normalization() {
            return Ok(Vec::new());
        }

        let mut records = BTreeMap::<String, BTreeMap<MetadataRole, AsyncRecordFact>>::new();
        for ((source_path, source_role), fact) in self.facts.async_callables() {
            let awaited_return = match self.async_annotation(fact)? {
                AsyncAnnotationResult::Available(awaited_return) => awaited_return,
                AsyncAnnotationResult::Unavailable(reason) => {
                    self.loss(&fact.source_path, async_position(*source_role), reason)?;
                    continue;
                }
            };
            let metadata_role = match source_role {
                crate::annotation::AsyncRole::Callable => MetadataRole::Callable,
                crate::annotation::AsyncRole::Getter => MetadataRole::Getter,
            };
            let metadata_position = async_position(*source_role);
            let metadata_site = (fact.source_path.clone(), metadata_role);
            if !self
                .async_metadata_sites
                .iter()
                .any(|site| site == &metadata_site)
            {
                self.reserve_metadata(1)?;
                self.async_metadata_sites.insert(metadata_site);
            }

            // The capture walk records only bound IR sites that will actually be
            // serialized. Inherent aliases have their own records; omitted trait
            // aliases fall back to the proven declaring owner.
            let bound_paths = self
                .emitted_async_sites
                .remove(&(source_path.clone(), *source_role))
                .unwrap_or_else(|| {
                    BTreeSet::from([self
                        .facts
                        .member_owner(source_path)
                        .unwrap_or(source_path)
                        .to_owned()])
                });
            for path in bound_paths {
                self.tick()?;
                if path.len() > crate::async_metadata::MAX_PATH_BYTES {
                    self.loss(
                        &fact.source_path,
                        metadata_position.clone(),
                        LossReason::AnnotationNotRepresentable,
                    )?;
                    continue;
                }
                if let Some(existing) = records
                    .get(&path)
                    .and_then(|records_for_path| records_for_path.get(&metadata_role))
                {
                    match existing {
                        AsyncRecordFact::Unique(existing_return)
                            if existing_return == &awaited_return =>
                        {
                            continue;
                        }
                        AsyncRecordFact::Unique(_) => {
                            records
                                .get_mut(&path)
                                .expect("existing async path record")
                                .insert(metadata_role, AsyncRecordFact::Conflicting);
                            self.loss(
                                &path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            self.loss(
                                &fact.source_path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            continue;
                        }
                        AsyncRecordFact::Conflicting => {
                            self.loss(
                                &fact.source_path,
                                metadata_position.clone(),
                                LossReason::AnnotationNotRepresentable,
                            )?;
                            continue;
                        }
                    }
                }
                self.reserve_metadata(1usize.saturating_add(overload_annotation_nodes(
                    awaited_return.as_deref().unwrap_or_default(),
                )))?;
                records.entry(path).or_default().insert(
                    metadata_role,
                    AsyncRecordFact::Unique(awaited_return.clone()),
                );
            }
        }
        Ok(records
            .into_iter()
            .flat_map(|(path, roles)| {
                roles
                    .into_iter()
                    .filter_map(move |(role, record)| match record {
                        AsyncRecordFact::Unique(awaited_return) => Some(AsyncCallable {
                            path: path.clone(),
                            role,
                            awaited_return,
                        }),
                        AsyncRecordFact::Conflicting => None,
                    })
            })
            .collect())
    }

    fn async_annotation(
        &mut self,
        fact: &crate::annotation::AsyncCallableFact,
    ) -> Result<AsyncAnnotationResult> {
        let safe = |annotation: String| {
            (annotation.len() <= crate::async_metadata::MAX_ANNOTATION_BYTES).then_some(annotation)
        };
        let (outcome, parse_facts) = match &fact.observation {
            AnnotationObservation::Absent => {
                return Ok(AsyncAnnotationResult::Available(None));
            }
            AnnotationObservation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            } => {
                return Ok(AsyncAnnotationResult::Available(Some("None".to_owned())));
            }
            AnnotationObservation::Declared {
                outcome,
                parse_facts,
                ..
            } => (outcome, parse_facts),
            AnnotationObservation::Inferred
            | AnnotationObservation::Unreadable
            | AnnotationObservation::Uninspected(_) => {
                return Ok(AsyncAnnotationResult::Unavailable(
                    LossReason::AnnotationUnavailable,
                ));
            }
        };

        if self.facts.literal_union_normalization() {
            if let Some(spelling) = AnnotationFacts::literal_union_spelling(&fact.observation) {
                return Ok(match safe(spelling.to_owned()) {
                    Some(spelling) => AsyncAnnotationResult::Available(Some(spelling)),
                    None => {
                        AsyncAnnotationResult::Unavailable(LossReason::AnnotationNotRepresentable)
                    }
                });
            }
            if AnnotationFacts::literal_union_fallback(&fact.observation).is_some() {
                return Ok(AsyncAnnotationResult::Unavailable(
                    LossReason::AnnotationNotRepresentable,
                ));
            }
        }
        if self.facts.typed_numpy_normalization()
            && AnnotationFacts::is_parsed_declaration(&fact.observation)
        {
            if let Some(spelling) = AnnotationFacts::typed_numpy_spelling(&fact.observation) {
                return Ok(match safe(spelling.to_owned()) {
                    Some(spelling) => AsyncAnnotationResult::Available(Some(spelling)),
                    None => {
                        AsyncAnnotationResult::Unavailable(LossReason::AnnotationNotRepresentable)
                    }
                });
            }
        }

        if *outcome != AnnotationOutcome::Parsed {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationUnavailable,
            ));
        }
        if [
            ParseCause::Mapping,
            ParseCause::Sequence,
            ParseCause::Iterable,
            ParseCause::Iterator,
            ParseCause::Callable,
            ParseCause::ForbiddenName,
        ]
        .into_iter()
        .any(|cause| parse_facts.contains(cause))
        {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationNotRepresentable,
            ));
        }
        // Async facts retain the declaration's annotation module. Nested lookup
        // needs that scope so local names match ordinary annotation resolution.
        let module = fact.source_module.clone();
        let Some(spelling) = self
            .annotation_text(&fact.awaited_type, &module, &fact.source_path)?
            .and_then(safe)
        else {
            return Ok(AsyncAnnotationResult::Unavailable(
                LossReason::AnnotationNotRepresentable,
            ));
        };
        Ok(AsyncAnnotationResult::Available(Some(spelling)))
    }

    fn capture_enum_value_losses(&mut self) -> Result<()> {
        for (path, observation) in self.enum_value_observations {
            self.tick()?;
            let reason = match observation {
                crate::live_enum_values::LiveEnumValuesResult::Recognized { .. } => continue,
                crate::live_enum_values::LiveEnumValuesResult::Unsupported {
                    shape: crate::live_enum_values::EnumClassShape::Flag(_),
                    ..
                } => LossReason::FlagEnum,
                crate::live_enum_values::LiveEnumValuesResult::Unsupported { .. }
                | crate::live_enum_values::LiveEnumValuesResult::Unreadable
                | crate::live_enum_values::LiveEnumValuesResult::OverLimit { .. } => {
                    LossReason::MissingObservation
                }
            };
            self.loss(path, Position::Definition, reason)?;
        }
        Ok(())
    }

    fn tick(&mut self) -> Result<()> {
        self.visits = self.visits.wrapping_add(1);
        if self.visits % 128 == 0 {
            checkpoint(self.budget)?;
        }
        Ok(())
    }

    fn reserve(&mut self, count: usize) -> Result<()> {
        self.tick()?;
        let nodes = self.nodes.saturating_add(count);
        self.budget.check_whole_resource(
            ResourceKind::ModelNodes,
            ResourcePhase::Normalization,
            nodes as u128,
        )?;
        self.nodes = nodes;
        Ok(())
    }

    fn reserve_metadata(&mut self, count: usize) -> Result<()> {
        self.reserve(count)?;
        self.metadata_nodes = self.metadata_nodes.saturating_add(count);
        Ok(())
    }

    fn observe_acquisition(
        &mut self,
        code: &str,
        path: Option<String>,
        owner: Option<String>,
    ) -> Result<()> {
        let key = (code.to_owned(), path, owner);
        self.tick()?;
        if !self.acquisition_observations.contains_key(&key) {
            self.reserve(1)?;
        }
        *self.acquisition_observations.entry(key).or_default() += 1;
        Ok(())
    }

    fn acquisition_diagnostic(
        &mut self,
        diagnostic: &DomainDiagnostic,
        fallback_path: &str,
    ) -> Result<()> {
        // Only engine-owned codes and Python paths enter portable observations.
        // Never retain the message or an arbitrary unknown diagnostic code.
        let code = if matches!(diagnostic.code, DiagnosticCode::Unknown(_)) {
            "unknown_acquisition_diagnostic"
        } else {
            diagnostic.code.as_str()
        };
        self.observe_acquisition(code, diagnostic.path.clone(), None)?;
        match diagnostic.code {
            DiagnosticCode::Discovery {
                outcome:
                    DiscoveryOutcome::Skipped | DiscoveryOutcome::Failed | DiscoveryOutcome::Truncated,
                ..
            }
            | DiagnosticCode::Known(
                KnownDiagnosticCode::AttributeAccessFailed
                | KnownDiagnosticCode::ClassAttributeInaccessible
                | KnownDiagnosticCode::ClassAnnotationsUnreadable
                | KnownDiagnosticCode::ClassAnnotationUnreadable
                | KnownDiagnosticCode::ClassAnnotationNameInvalid
                | KnownDiagnosticCode::SubmoduleShadowedByImport,
            )
            | DiagnosticCode::Unknown(_) => self.discovery_complete = false,
            DiagnosticCode::Known(_) if diagnostic.severity == DomainSeverity::Warning => {
                self.loss(
                    diagnostic.path.as_deref().unwrap_or(fallback_path),
                    Position::Diagnostic(code.to_owned()),
                    LossReason::AcquisitionDiagnostic,
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    fn repair_graph(&mut self, schema: &mut SchemaIr, cfg: &Config) -> Result<()> {
        // Resolve against the complete candidate first so valid chains and
        // synthetic parents do not depend on module or import iteration order.
        let mut missing_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let budget = self.budget;
            let mut resolver =
                crate::schema_validation::SchemaPathResolver::new(&schema.modules, cfg, budget)?;
            let mut pending = schema.modules.iter().collect::<Vec<_>>();
            while let Some(module) = pending.pop() {
                self.tick()?;
                // Missing edges may be omitted; malformed paths and duplicate prelude
                // entries must not disappear before the final validator sees them.
                crate::schema_validation::validate_capture_edges(module)?;
                for import in &module.imports {
                    self.tick()?;
                    if !resolver.resolves(&import.origin)? {
                        self.loss(
                            &import.target,
                            Position::Import(import.origin.clone()),
                            LossReason::MissingImport,
                        )?;
                        self.reserve(1)?;
                        missing_imports
                            .entry(import.origin.clone())
                            .or_default()
                            .insert(import.target.clone());
                    }
                }
                pending.extend(&module.submodules);
            }
        }
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            module.imports.retain(|import| {
                !missing_imports
                    .get(&import.origin)
                    .is_some_and(|targets| targets.contains(&import.target))
            });
            pending.extend(&mut module.submodules);
        }

        let mut missing_preludes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        {
            let budget = self.budget;
            let mut resolver =
                crate::schema_validation::SchemaPathResolver::new(&schema.modules, cfg, budget)?;
            let mut pending = schema.modules.iter().collect::<Vec<_>>();
            while let Some(module) = pending.pop() {
                self.tick()?;
                for name in &module.prelude {
                    self.tick()?;
                    let path = format!("{}.{name}", module.name);
                    if !resolver.resolves(&path)? {
                        self.loss(&path, Position::Prelude, LossReason::MissingPrelude)?;
                        self.reserve(1)?;
                        missing_preludes
                            .entry(module.name.clone())
                            .or_default()
                            .insert(name.clone());
                    }
                }
                pending.extend(&module.submodules);
            }
        }
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            if let Some(missing) = missing_preludes.get(&module.name) {
                module.prelude.retain(|name| !missing.contains(name));
            }
            pending.extend(&mut module.submodules);
        }
        Ok(())
    }

    fn capture_observation_losses(&mut self, schema: &SchemaIr) -> Result<()> {
        use crate::annotation::{CaptureMember, OverloadObservation, QualifiedOwnership};
        let Some(facts) = self.facts.capture() else {
            return Ok(());
        };
        // An import can fully represent a nested class alias, but only when the
        // imported canonical class and its owner both survived in this same
        // real module. Keep descendant paths and aliases of unretained classes
        // as explicit ownership losses.
        let mut represented_nested_aliases = BTreeSet::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let classes = module
                .classes
                .iter()
                .map(|class| class.name.as_str())
                .collect::<BTreeSet<_>>();
            self.reserve(classes.len())?;
            for import in &module.imports {
                self.tick()?;
                let Some(owner) = self
                    .nested_owners
                    .and_then(|owners| owners.get(&import.origin))
                else {
                    continue;
                };
                let direct_module_target = import
                    .target
                    .strip_prefix(module.name.as_str())
                    .and_then(|target| target.strip_prefix('.'))
                    .is_some_and(|target| !target.is_empty() && !target.contains('.'));
                if direct_module_target
                    && classes.contains(import.origin.as_str())
                    && classes.contains(owner.as_str())
                    && represented_nested_aliases.insert(import.target.as_str())
                {
                    self.reserve(1)?;
                }
            }
            pending.extend(&module.submodules);
        }
        for (key, observation) in &facts.observations {
            self.tick()?;
            let position = match key.member {
                CaptureMember::Definition | CaptureMember::Callable => Position::Definition,
                CaptureMember::Getter => Position::Getter,
                CaptureMember::Setter => Position::Setter,
            };
            let represented_nested_definition = key.member == CaptureMember::Definition
                && (self
                    .nested_owners
                    .is_some_and(|owners| owners.contains_key(&key.path))
                    || represented_nested_aliases.contains(key.path.as_str()));
            let ownership = match observation.ownership {
                QualifiedOwnership::FitsBinding => None,
                QualifiedOwnership::Nested if represented_nested_definition => None,
                QualifiedOwnership::Nested => Some(LossReason::NestedOwnership),
                QualifiedOwnership::Unavailable => Some(LossReason::OwnershipUnavailable),
            };
            if let Some(reason) = ownership {
                self.loss(&key.path, position.clone(), reason)?;
            }
            let overloads = match observation.overloads {
                None | Some(OverloadObservation::Empty) => None,
                Some(OverloadObservation::Present)
                    if self.represented_overloads.contains(&key.path) =>
                {
                    None
                }
                Some(OverloadObservation::Present) => Some(LossReason::Overloads),
                Some(OverloadObservation::Unavailable) => Some(LossReason::OverloadsUnavailable),
                Some(OverloadObservation::Unreadable) => Some(LossReason::OverloadsUnreadable),
            };
            if let Some(reason) = overloads {
                self.loss(&key.path, position, reason)?;
            }
        }
        Ok(())
    }

    fn check_annotation_contexts(&mut self, schema: &mut SchemaIr) -> Result<()> {
        // Keep one local reader table at a time. Global qualified mappings appear
        // in every table, so retaining all tables would make the working set grow
        // with both module count and the number of captured type names.
        let shared = super::IrSchemaAnnotations::new(&schema.modules);
        let mut repairs: BTreeMap<String, BTreeSet<AnnotationSlot>> = BTreeMap::new();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            let scope = super::IrAnnotationTypes::new(Module::ir_annotation_types(module, &shared));
            let facts = self.facts;
            let mut check = |annotation: &str,
                             symbol: &str,
                             position: Position,
                             slot: AnnotationSlot|
             -> Result<()> {
                if self.check_annotation_context(annotation, &scope, symbol, position)? {
                    self.reserve(1)?;
                    repairs.entry(symbol.to_owned()).or_default().insert(slot);
                }
                Ok(())
            };
            for function in module
                .functions
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.methods))
            {
                let (kind, receiver) = match function.kind {
                    FunctionKindIr::Function => (CallableKind::Function, false),
                    FunctionKindIr::Closure => (CallableKind::Closure, false),
                    FunctionKindIr::Method { method_type } => (
                        CallableKind::Method,
                        matches!(
                            method_type,
                            MethodKindIr::Instance
                                | MethodKindIr::Constructor
                                | MethodKindIr::Callable
                        ),
                    ),
                };
                for (index, parameter) in function.params.iter().enumerate() {
                    let original = index
                        .checked_sub(usize::from(receiver))
                        .and_then(|index| {
                            facts
                                .get_callable(&function.name, kind)?
                                .bindings
                                .get(index)?
                                .original
                        })
                        .unwrap_or(index);
                    check(
                        &parameter.annotation,
                        &function.name,
                        Position::Parameter(original),
                        AnnotationSlot::Parameter(index),
                    )?;
                }
                check(
                    &function.return_type,
                    &function.name,
                    Position::Return,
                    AnnotationSlot::Return,
                )?;
            }
            for property in module
                .properties
                .iter()
                .chain(module.classes.iter().flat_map(|class| &class.properties))
            {
                check(
                    &property.py_type,
                    &property.name,
                    Position::Getter,
                    AnnotationSlot::Getter,
                )?;
                if let Some(setter) = &property.setter_type {
                    check(
                        setter,
                        &property.name,
                        Position::Setter,
                        AnnotationSlot::Setter,
                    )?;
                }
            }
            pending.extend(&module.submodules);
        }
        // Clearing an annotation cannot change any declaration or import used by
        // the checked tables. Empty text cannot be shadowed; IR maps it to PyNone,
        // which has the same dynamic owned/borrowed/preprocessing behavior as Any.
        let mut pending = schema.modules.iter_mut().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            self.tick()?;
            for function in module.functions.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.methods),
            ) {
                if let Some(slots) = repairs.get(&function.name) {
                    for (index, parameter) in function.params.iter_mut().enumerate() {
                        if slots.contains(&AnnotationSlot::Parameter(index)) {
                            parameter.annotation.clear();
                        }
                    }
                    if slots.contains(&AnnotationSlot::Return) {
                        function.return_type.clear();
                    }
                }
            }
            for property in module.properties.iter_mut().chain(
                module
                    .classes
                    .iter_mut()
                    .flat_map(|class| &mut class.properties),
            ) {
                if let Some(slots) = repairs.get(&property.name) {
                    if slots.contains(&AnnotationSlot::Getter) {
                        property.py_type.clear();
                    }
                    if slots.contains(&AnnotationSlot::Setter) {
                        if let Some(setter) = &mut property.setter_type {
                            setter.clear();
                        }
                    }
                }
            }
            pending.extend(&mut module.submodules);
        }
        Ok(())
    }

    fn check_annotation_context(
        &mut self,
        annotation: &str,
        scope: &super::IrAnnotationTypes,
        symbol: &str,
        position: Position,
    ) -> Result<bool> {
        self.tick()?;
        let canonical = annotation.parse::<Type>()?;
        let replay = Function::parse_ir_annotation(annotation, scope)?;
        if canonical != replay {
            self.loss(symbol, position, LossReason::AnnotationContextChanged)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn docstring(&self, value: Option<&str>) -> Option<String> {
        value.filter(|_| self.include_docs).map(str::to_owned)
    }

    fn loss(&mut self, symbol: &str, position: Position, reason: LossReason) -> Result<()> {
        let loss = Loss {
            symbol: symbol.to_owned(),
            position,
            reason,
        };
        self.tick()?;
        if !self.losses.iter().any(|existing| existing == &loss) {
            self.reserve(1)?;
            self.losses.insert(loss);
        }
        Ok(())
    }

    fn record_emitted_async_site(
        &mut self,
        path: String,
        role: crate::annotation::AsyncRole,
    ) -> Result<()> {
        if !self.facts.async_normalization() {
            return Ok(());
        }
        let source_path = if self.facts.get_async_callable(&path, role).is_some() {
            path.clone()
        } else if let Some(owner) = self.facts.member_owner(&path) {
            if self.facts.get_async_callable(owner, role).is_some() {
                owner.to_owned()
            } else {
                return Ok(());
            }
        } else {
            return Ok(());
        };
        let metadata_role = match role {
            crate::annotation::AsyncRole::Callable => crate::async_metadata::AsyncRole::Callable,
            crate::annotation::AsyncRole::Getter => crate::async_metadata::AsyncRole::Getter,
        };
        let metadata_site = (path.clone(), metadata_role);
        if !self
            .async_metadata_sites
            .iter()
            .any(|site| site == &metadata_site)
        {
            self.reserve_metadata(1)?;
            self.async_metadata_sites.insert(metadata_site);
        }
        let key = (source_path, role);
        if !self
            .emitted_async_sites
            .get(&key)
            .is_some_and(|paths| paths.contains(&path))
        {
            self.reserve_metadata(1)?;
            self.emitted_async_sites
                .entry(key)
                .or_default()
                .insert(path);
        }
        Ok(())
    }

    fn module(&mut self, module: &Module) -> Result<ModuleIr> {
        self.reserve(1 + module.prelude.len() + module.imports.len() + module.type_vars.len())?;
        let name = module.name.to_py();
        let mut functions = Vec::with_capacity(module.functions.len());
        for function in &module.functions {
            let path = function.name.to_py();
            self.record_emitted_async_site(path.clone(), crate::annotation::AsyncRole::Callable)?;
            functions.push(self.function(function, &name, path)?);
        }
        let mut properties = Vec::new();
        for property in &module.properties {
            let path = property.name.to_py();
            if property.has_getter {
                self.record_emitted_async_site(path.clone(), crate::annotation::AsyncRole::Getter)?;
            }
            properties.extend(self.property(property, &name, path, false)?);
        }
        for item in &module.type_vars {
            // Bounds, variance and protocol details are not in the retained alias.
            self.loss(
                &item.name.to_py(),
                Position::Definition,
                LossReason::TypeVariableSemantics,
            )?;
        }
        Ok(ModuleIr {
            name: name.clone(),
            docstring: self.docstring(module.docstring.as_deref()),
            is_package: module.is_package,
            classes: module
                .classes
                .iter()
                .map(|item| self.class(item, &name))
                .collect::<Result<_>>()?,
            enums: module
                .enums
                .iter()
                .map(|item| self.enumeration(item))
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect(),
            functions,
            properties,
            submodules: module
                .submodules
                .iter()
                .map(|item| self.module(item))
                .collect::<Result<_>>()?,
            prelude: module
                .prelude
                .iter()
                .map(|name| name.as_py().to_owned())
                .collect(),
            imports: module
                .imports
                .iter()
                .map(|item| ImportIr {
                    origin: item.origin.to_py(),
                    target: item.target.to_py(),
                })
                .collect(),
            type_vars: module
                .type_vars
                .iter()
                .map(|item| item.name.to_py())
                .collect(),
        })
    }

    fn class(&mut self, class: &Class, module: &str) -> Result<ClassIr> {
        self.reserve(1 + class.direct_base_classes.len())?;
        let name = class.name.to_py();
        let mut base_classes = Vec::new();
        for base in &class.direct_base_classes {
            self.tick()?;
            if self.facts.ambiguous_live_paths().contains(base) {
                continue;
            }
            let base = base.to_py();
            // IR root classes already express Python's implicit object base.
            if base == "object" {
                continue;
            }
            if self.classes.contains_key(&base) {
                base_classes.push(base);
            } else {
                self.loss(&name, Position::Base(base), LossReason::MissingBase)?;
            }
        }
        let mut methods = Vec::new();
        for method in &class.methods {
            let bound = format!("{name}.{}", method.name.name().as_py());
            let kind = match method.typ {
                FunctionType::Method {
                    typ: MethodType::InstanceMethod | MethodType::Callable,
                    ..
                } => MemberKind::Method,
                _ => MemberKind::Inherent,
            };
            if !self.inherited(&bound, &name, kind)? {
                self.record_emitted_async_site(
                    bound.clone(),
                    crate::annotation::AsyncRole::Callable,
                )?;
                methods.push(self.function(method, module, bound)?);
            }
        }
        let mut properties = Vec::new();
        for property in &class.properties {
            let bound = format!("{name}.{}", property.name.name().as_py());
            if !self.inherited(&bound, &name, MemberKind::Property)? {
                if property.has_getter {
                    self.record_emitted_async_site(
                        bound.clone(),
                        crate::annotation::AsyncRole::Getter,
                    )?;
                }
                properties.extend(self.property(property, module, bound, true)?);
            }
        }
        Ok(ClassIr {
            name,
            base_classes,
            docstring: self.docstring(class.docstring.as_deref()),
            methods,
            properties,
        })
    }

    fn inherited(&mut self, member: &str, class: &str, kind: MemberKind) -> Result<bool> {
        self.tick()?;
        let Some(owner) = self.facts.member_owner(member) else {
            self.loss(member, Position::Definition, LossReason::MissingObservation)?;
            return Ok(false);
        };
        let owner_class = owner
            .rsplit_once('.')
            .map(|(path, _)| path)
            .unwrap_or_default();
        // Constructors/static/class members must remain on every wrapper: Rust
        // does not inherit inherent impls. Trait members use their declaring class.
        if matches!(kind, MemberKind::Inherent) || owner_class == class {
            return Ok(false);
        }
        let Some(declaration) = self.classes.get(owner_class) else {
            return Ok(false);
        };
        // Ownership alone does not prove that the declaring wrapper supplies the
        // member. Custom discovery can hide it on the owner but expose it here.
        let supplied = match kind {
            MemberKind::Inherent => false,
            MemberKind::Method => declaration.methods.iter().any(|method| {
                method.name.to_py() == owner
                    && matches!(
                        method.typ,
                        FunctionType::Method {
                            typ: MethodType::InstanceMethod | MethodType::Callable,
                            ..
                        }
                    )
            }),
            MemberKind::Property => declaration
                .properties
                .iter()
                .any(|property| property.name.to_py() == owner && property.has_getter),
        };
        if !supplied {
            return Ok(false);
        }
        // A second name for the same Python class is not an inheritance edge. It
        // retains its own wrapper surface, just as ordinary live generation does.
        let mut pending = vec![class.to_owned()];
        let mut visited = BTreeSet::new();
        while let Some(path) = pending.pop() {
            self.tick()?;
            if !visited.insert(path.clone()) {
                continue;
            }
            if let Some(base) = self.classes.get(&path) {
                for ancestor in &base.direct_base_classes {
                    let ancestor = ancestor.to_py();
                    if ancestor == owner_class {
                        return Ok(true);
                    }
                    pending.push(ancestor);
                }
            }
        }
        Ok(false)
    }

    fn function(&mut self, function: &Function, module: &str, name: String) -> Result<FunctionIr> {
        self.reserve(1)?;
        let (kind, observation_kind, receiver) = match &function.typ {
            FunctionType::Function => (FunctionKindIr::Function, CallableKind::Function, false),
            FunctionType::Closure => (FunctionKindIr::Closure, CallableKind::Closure, false),
            FunctionType::Method { typ, .. } => {
                let method_type = match typ {
                    MethodType::InstanceMethod => MethodKindIr::Instance,
                    MethodType::ClassMethod => MethodKindIr::Class,
                    MethodType::StaticMethod => MethodKindIr::Static,
                    MethodType::Constructor => MethodKindIr::Constructor,
                    MethodType::Callable => MethodKindIr::Callable,
                    MethodType::Unknown => MethodKindIr::Unknown,
                };
                let receiver = matches!(
                    typ,
                    MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable
                );
                (
                    FunctionKindIr::Method { method_type },
                    CallableKind::Method,
                    receiver,
                )
            }
        };
        let observations = self.facts.get_callable(&name, observation_kind);
        let module = observations
            .and_then(|item| {
                source_module(
                    &item.source_member,
                    observation_kind == CallableKind::Method,
                    &self.class_modules,
                    self.nested_owners.is_some(),
                )
            })
            .unwrap_or_else(|| module.to_owned());
        if let Some(observations) = observations {
            if !observations.signature_readable {
                self.loss(
                    &name,
                    Position::Definition,
                    LossReason::SignatureUnavailable,
                )?;
            }
        } else {
            self.loss(&name, Position::Definition, LossReason::MissingObservation)?;
        }
        let mut params = Vec::new();
        if receiver {
            self.reserve(1)?;
            params.push(ParameterIr {
                name: "self".to_owned(),
                kind: ParameterKindIr::PositionalOnly,
                annotation: String::new(),
                has_default: false,
            });
        }
        for (index, parameter) in function.parameters.iter().enumerate() {
            self.reserve(1)?;
            let original = observations
                .and_then(|item| item.bindings.get(index))
                .and_then(|binding| binding.original);
            let position = Position::Parameter(original.unwrap_or(index));
            let observation =
                original.and_then(|index| observations.and_then(|item| item.parameters.get(index)));
            if observation.is_none_or(|original| original.python_name != parameter.name.as_py()) {
                self.loss(&name, position.clone(), LossReason::ParameterRewritten)?;
            }
            let kind = match parameter.kind {
                super::function::ParameterKind::PositionalOnly => ParameterKindIr::PositionalOnly,
                super::function::ParameterKind::PositionalOrKeyword => {
                    ParameterKindIr::PositionalOrKeyword
                }
                super::function::ParameterKind::VarPositional => ParameterKindIr::VarPositional,
                super::function::ParameterKind::KeywordOnly => ParameterKindIr::KeywordOnly,
                super::function::ParameterKind::VarKeyword => ParameterKindIr::VarKeyword,
            };
            let annotation = if matches!(
                kind,
                ParameterKindIr::VarPositional | ParameterKindIr::VarKeyword
            ) {
                // Both adapters give variadics the same fixed synthetic types.
                String::new()
            } else {
                self.annotation(
                    &parameter.annotation,
                    observation.map(|item| &item.annotation),
                    &module,
                    &name,
                    position,
                )?
            };
            params.push(ParameterIr {
                name: parameter.name.as_py().to_owned(),
                kind,
                annotation,
                has_default: parameter.has_default,
            });
        }
        let return_type = self.annotation(
            &function.return_annotation,
            observations.map(|item| &item.return_annotation),
            &module,
            &name,
            Position::Return,
        )?;
        Ok(FunctionIr {
            name,
            kind,
            params,
            return_type,
            docstring: self.docstring(function.docstring.as_deref()),
        })
    }

    fn property(
        &mut self,
        property: &Property,
        module: &str,
        name: String,
        class_member: bool,
    ) -> Result<Option<PropertyIr>> {
        self.reserve(1)?;
        if !property.has_getter {
            self.loss(&name, Position::Getter, LossReason::GetterUnavailable)?;
            return Ok(None);
        }
        let observations = self.facts.get_property(&name);
        let runtime_module = observations
            .and_then(|item| {
                source_module(
                    &item.source_member,
                    class_member,
                    &self.class_modules,
                    self.nested_owners.is_some(),
                )
            })
            .unwrap_or_else(|| module.to_owned());
        let declaration = self.facts.get_class_field(&name);
        let (getter_module, setter_module) = property_annotation_modules(
            self.facts,
            &name,
            &runtime_module,
            observations.map_or(PropertyTypeOrigin::Unknown, |item| item.getter_origin),
            observations.map_or(PropertyTypeOrigin::Unknown, |item| item.setter_origin),
        );
        let getter_observation = observations.and_then(|item| {
            if item.getter_origin == PropertyTypeOrigin::ClassDeclaration {
                declaration.map(|item| &item.annotation)
            } else {
                Some(&item.getter)
            }
        });
        if observations.is_some_and(|item| {
            matches!(
                item.setter,
                AnnotationObservation::Uninspected(UninspectedReason::AsyncSetter)
            )
        }) {
            self.loss(&name, Position::Setter, LossReason::AsyncSemantics)?;
        }
        let py_type = self.annotation(
            &property.annotation,
            getter_observation,
            &getter_module,
            &name,
            Position::Getter,
        )?;
        let setter_type = property
            .is_mutable
            .then(|| {
                self.annotation(
                    &property.setter_annotation,
                    observations.and_then(|item| match item.setter_origin {
                        PropertyTypeOrigin::ClassDeclaration => {
                            declaration.map(|item| &item.annotation)
                        }
                        PropertyTypeOrigin::Getter => getter_observation,
                        _ => Some(&item.setter),
                    }),
                    &setter_module,
                    &name,
                    Position::Setter,
                )
            })
            .transpose()?;
        Ok(Some(PropertyIr {
            name,
            py_type,
            setter_type,
            readonly: !property.is_mutable,
            docstring: self.docstring(property.docstring.as_deref()),
            setter_docstring: self.docstring(property.setter_docstring.as_deref()),
        }))
    }

    fn enumeration(&mut self, py_enum: &PyEnum) -> Result<Option<EnumIr>> {
        use super::enumeration::PyEnumKind;
        self.reserve(1 + py_enum.variants.len() + py_enum.aliases.len())?;
        let name = py_enum.name.to_py();
        let entry = self.enum_value_entries.get(&name).filter(|entry| {
            entry.path == name
                && entry.support == crate::enum_metadata::MetadataSupport::Supported
                && match &entry.family {
                    crate::enum_metadata::EnumFamily::FlagBits { boundary, .. } => {
                        matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag)
                            && !matches!(
                                boundary,
                                crate::enum_metadata::FlagBoundary::Conform
                                    | crate::enum_metadata::FlagBoundary::Eject
                            )
                    }
                    crate::enum_metadata::EnumFamily::OpenInteger => {
                        !matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag)
                    }
                    // Live class-backed string enums keep their established class transport.
                    crate::enum_metadata::EnumFamily::OpenString => false,
                }
        });
        let kind = match entry.map(|entry| &entry.family) {
            Some(crate::enum_metadata::EnumFamily::FlagBits { class_kind, .. }) => match class_kind
            {
                crate::enum_metadata::FlagClassKind::Flag => EnumKindIr::Enum,
                crate::enum_metadata::FlagClassKind::IntFlag => EnumKindIr::IntEnum,
            },
            _ => match py_enum.kind {
                PyEnumKind::Enum => EnumKindIr::Enum,
                PyEnumKind::IntEnum => EnumKindIr::IntEnum,
                PyEnumKind::StrEnum => EnumKindIr::StrEnum,
                // Recognized flag metadata selects the flag family above, so a flag class
                // reaches this arm only without usable metadata.
                PyEnumKind::Flag | PyEnumKind::IntFlag => {
                    self.loss(&name, Position::Definition, LossReason::FlagEnum)?;
                    return Ok(None);
                }
            },
        };
        let (is_flag, is_open) = match entry.map(|entry| &entry.family) {
            Some(crate::enum_metadata::EnumFamily::FlagBits { .. }) => (true, false),
            Some(
                crate::enum_metadata::EnumFamily::OpenInteger
                | crate::enum_metadata::EnumFamily::OpenString,
            ) => (false, true),
            None => (false, false),
        };
        if entry.is_none() && self.enum_value_observations.contains_key(&name) {
            let reason = if matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag) {
                LossReason::FlagEnum
            } else {
                LossReason::MissingObservation
            };
            self.loss(&name, Position::Definition, reason)?;
        }
        Ok(Some(EnumIr {
            name,
            kind,
            variants: py_enum
                .variants
                .iter()
                .map(|item| EnumVariantIr {
                    py_name: item.py_name.clone(),
                    value_repr: item.value_repr.clone(),
                })
                .collect(),
            aliases: py_enum
                .aliases
                .iter()
                .map(|item| EnumAliasIr {
                    py_name: item.py_name.clone(),
                    target_py_name: item.target_py_name.clone(),
                    value_repr: item.value_repr.clone(),
                })
                .collect(),
            docstring: self.docstring(py_enum.docstring.as_deref()),
            is_flag,
            is_open,
            string_backed: false,
            plain_mirror: false,
        }))
    }

    fn annotation(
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

    fn annotation_text(
        &mut self,
        typ: &Type,
        module: &str,
        symbol: &str,
    ) -> Result<Option<String>> {
        let (Some(scopes), Type::Other(name)) = (&self.nested_class_scopes, typ) else {
            return Ok(annotation_text(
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
            return Ok(annotation_text(
                typ,
                module,
                &self.nominal_paths,
                &self.enum_alias_paths,
                0,
            ));
        }
        let Some((owner, _)) = symbol.rsplit_once('.') else {
            return Ok(annotation_text(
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
            return Ok(annotation_text(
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
        Ok(annotation_text(
            typ,
            module,
            &self.nominal_paths,
            &self.enum_alias_paths,
            0,
        ))
    }
}

fn property_annotation_modules(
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

fn source_module(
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

#[test]
fn source_module_uses_retained_class_module_for_nested_and_child_classes() {
    let class_modules = BTreeMap::from([
        ("pkg.Outer.Inner".to_owned(), "pkg".to_owned()),
        ("pkg.sub.Base".to_owned(), "pkg.sub".to_owned()),
    ]);
    assert_eq!(
        source_module("pkg.Outer.Inner.same_forward", true, &class_modules, true).as_deref(),
        Some("pkg")
    );
    assert_eq!(
        source_module("pkg.sub.Base.inherited", true, &class_modules, true).as_deref(),
        Some("pkg.sub")
    );
}

#[test]
fn capture_standard_looking_namespace_cannot_silently_reinterpret_native_types() {
    let cfg = Config::default();
    let ir = serde_json::from_str::<ModuleIr>(
        r#"{
        "name":"builtins", "is_package":false,
        "classes":[{"name":"builtins.int"}],
        "functions":[{"name":"builtins.echo", "kind":"Function",
            "params":[{"name":"value", "kind":"PositionalOrKeyword", "annotation":"Any"}]}]
    }"#,
    )
    .unwrap();
    let mut module = Module::from_ir(&cfg, &ir).unwrap();
    // A native live type remains a primitive even when its defining class is in
    // the acquired graph. Authored IR gives that local class stronger precedence.
    module.functions[0].parameters[0].annotation = Type::PyInt;
    module.functions[0].return_annotation = Type::PyInt;
    let projected = project(&[module], &AnnotationFacts::default(), &cfg).unwrap();
    let function = &projected.schema.modules[0].functions[0];
    assert_eq!((function.params[0].annotation).len(), 0);
    assert_eq!((function.return_type).len(), 0);
    for position in [Position::Parameter(0), Position::Return] {
        assert!(projected.losses.contains(&Loss {
            symbol: "builtins.echo".into(),
            position,
            reason: LossReason::AnnotationContextChanged
        }));
    }
}

/// Canonical text for the supported retained tree. Unknown has the same dynamic
/// generated mapping as Any; unsupported shapes report a loss at the whole slot.
fn annotation_text(
    typ: &Type,
    module: &str,
    nominal_paths: &BTreeSet<String>,
    enum_alias_paths: &BTreeMap<(String, String), Option<String>>,
    depth: usize,
) -> Option<String> {
    if depth >= 32 {
        return None;
    }
    let child =
        |typ: &Type| annotation_text(typ, module, nominal_paths, enum_alias_paths, depth + 1);
    let generic = |head: &str, typ: &Type| child(typ).map(|inner| format!("{head}[{inner}]"));
    let multiple = |head: &str, types: &[Type]| {
        let items = types.iter().map(child).collect::<Option<Vec<_>>>()?;
        Some(format!("{head}[{}]", items.join(", ")))
    };
    Some(match typ {
        Type::PyAny | Type::Unknown => "typing.Any".to_owned(),
        Type::Other(name) => {
            if let Some(alias) = enum_alias_paths.get(&(module.to_owned(), name.clone())) {
                return alias.clone();
            }
            if nominal_paths.contains(name) || name == "numpy.ndarray" {
                name.clone()
            } else {
                let qualified = format!("{module}.{name}");
                if nominal_paths.contains(&qualified) {
                    qualified
                } else {
                    return None;
                }
            }
        }
        Type::PyBool => "builtins.bool".to_owned(),
        Type::PyByteArray => "builtins.bytearray".to_owned(),
        Type::PyBytes => "builtins.bytes".to_owned(),
        Type::PyFloat => "builtins.float".to_owned(),
        Type::PyInt => "builtins.int".to_owned(),
        Type::PyString => "builtins.str".to_owned(),
        Type::Optional(inner) => return generic("typing.Optional", inner),
        Type::Union(types) if types.len() >= 2 => return multiple("typing.Union", types),
        Type::Union(_) => return None,
        Type::PyNone => "None".to_owned(),
        // Collection/Array are IR-only semantics even if supplied as live strings.
        Type::Collection(_) | Type::FixedArray(..) => return None,
        Type::PyDict {
            key_type,
            value_type,
        } => format!(
            "builtins.dict[{}, {}]",
            child(key_type)?,
            child(value_type)?
        ),
        Type::PyFrozenSet(inner) => return generic("builtins.frozenset", inner),
        Type::PyList(inner) => return generic("builtins.list", inner),
        Type::PySet(inner) => return generic("builtins.set", inner),
        Type::PyTuple(types) if !types.is_empty() => return multiple("builtins.tuple", types),
        Type::PyTuple(_) => return None,
        Type::IpV4Addr => "ipaddress.IPv4Address".to_owned(),
        Type::IpV6Addr => "ipaddress.IPv6Address".to_owned(),
        Type::Path => "pathlib.Path".to_owned(),
        Type::PySlice => "builtins.slice".to_owned(),
        Type::PyComplex => "builtins.complex".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDate => "datetime.date".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDateTime => "datetime.datetime".to_owned(),
        Type::PyDelta => "datetime.timedelta".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTime => "datetime.time".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyTzInfo => "datetime.tzinfo".to_owned(),
        Type::PyCapsule => "builtins.capsule".to_owned(),
        Type::PyCFunction => "builtins.cfunction".to_owned(),
        #[cfg(not(Py_LIMITED_API))]
        Type::PyCode => "builtins.code".to_owned(),
        Type::PyEllipsis => "...".to_owned(),
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        Type::PyFrame => "builtins.frame".to_owned(),
        Type::PyFunction {
            param_types,
            return_annotation,
        } if param_types == &[Type::PyEllipsis] && **return_annotation == Type::Unknown => {
            "builtins.function".to_owned()
        }
        Type::PyFunction { .. } => return None,
        Type::PyModule => "builtins.module".to_owned(),
        #[cfg(not(PyPy))]
        Type::PySuper => "builtins.super".to_owned(),
        Type::PyTraceback => "builtins.traceback".to_owned(),
        Type::PyType => "builtins.type".to_owned(),
    })
}

#[cfg(test)]
mod async_projection_tests {
    use super::*;

    fn fact(
        path: &str,
        observation: AnnotationObservation,
    ) -> crate::annotation::AsyncCallableFact {
        crate::annotation::AsyncCallableFact {
            source_path: path.to_owned(),
            source_module: "pkg".to_owned(),
            role: crate::annotation::AsyncRole::Callable,
            awaited_type: Type::Unknown,
            observation,
            source_spelling: None,
        }
    }

    fn project_facts(
        facts: &AnnotationFacts,
        budget: &BudgetTracker,
    ) -> Result<(Vec<crate::async_metadata::AsyncCallable>, Vec<Loss>, usize)> {
        let enum_value_entries = BTreeMap::new();
        let enum_value_observations = BTreeMap::new();
        let mut projector = Projector {
            facts,
            include_docs: false,
            typed_numpy: false,
            classes: BTreeMap::new(),
            class_modules: BTreeMap::new(),
            annotation_imports: BTreeMap::new(),
            nominal_paths: BTreeSet::new(),
            losses: BTreeSet::new(),
            discovery_complete: true,
            acquisition_observations: BTreeMap::new(),
            budget,
            nodes: 0,
            metadata_nodes: 0,
            visits: 0,
            represented_overloads: BTreeSet::new(),
            async_metadata_sites: BTreeSet::new(),
            emitted_async_sites: BTreeMap::new(),
            enum_value_entries: &enum_value_entries,
            enum_value_observations: &enum_value_observations,
            enum_alias_identity: false,
            enum_alias_paths: BTreeMap::new(),
            nested_owners: None,
            nested_class_scopes: None,
        };
        let records = projector.project_async_callables()?;
        Ok((
            records,
            projector.losses.into_iter().collect(),
            projector.metadata_nodes,
        ))
    }

    fn inherited_facts(observation: AnnotationObservation) -> AnnotationFacts {
        let mut facts = AnnotationFacts::default();
        facts.set_async_normalization(true);
        facts.record_owners(
            "pkg.Derived",
            &[(
                "fetch".to_owned(),
                crate::planning::Path::from_py("pkg.Base"),
            )],
        );
        facts.record_async_callable(fact("pkg.Base.fetch", AnnotationObservation::Absent));
        facts.record_async_callable(fact("pkg.Derived.fetch", observation));
        facts
    }

    #[test]
    fn async_projection_coalesces_matches_and_omits_conflicts() {
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let matching = inherited_facts(AnnotationObservation::Absent);
        let (records, losses, _) = project_facts(&matching, &budget).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].path, "pkg.Base.fetch");
        assert_eq!(records[0].awaited_return, None);
        assert_eq!(losses.len(), 0);

        let declared = Function::ir_annotation_observation(
            "builtins.int",
            &Type::PyInt,
            false,
            crate::annotation::ParseFacts::default(),
            false,
        );
        let conflicting = inherited_facts(declared);
        let (records, losses, _) = project_facts(&conflicting, &budget).unwrap();
        assert_eq!(records.len(), 0);
        assert!(losses.iter().any(|loss| {
            loss.symbol() == "pkg.Base.fetch"
                && loss.reason() == LossReason::AnnotationNotRepresentable
        }));
    }

    #[test]
    fn async_projection_charges_derived_metadata_sites_and_records() {
        let mut facts = AnnotationFacts::default();
        facts.set_async_normalization(true);
        facts.record_async_callable(fact("pkg.module.fetch", AnnotationObservation::Absent));
        let budget = BudgetTracker::new(crate::GenerationBudget {
            max_model_nodes: 1,
            ..crate::GenerationBudget::default()
        });
        let error = project_facts(&facts, &budget).unwrap_err();
        assert!(matches!(
            error,
            crate::PyBindgenError::ResourceLimitExceeded(_)
        ));
    }
}
