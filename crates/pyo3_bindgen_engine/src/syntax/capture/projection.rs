//! Python-free capture projection, separate from ordinary Rust emission.
//! Discovery completeness stays separate from representation losses.

use std::collections::{BTreeMap, BTreeSet};

use super::annotation_text::render as canonical_annotation_text;
use crate::annotation::{
    AnnotationFacts, AnnotationForm, AnnotationObservation, AnnotationOutcome, CallableKind,
    ParseCause, PropertyTypeOrigin, UninspectedReason,
};
use crate::report::{
    DiagnosticCode, DiscoveryOutcome, DomainDiagnostic, DomainSeverity, KnownDiagnosticCode,
};
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::schema::{
    ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
    MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
};
use crate::syntax::enumeration::PyEnumKind;
use crate::syntax::function::ParameterKind;
use crate::syntax::{
    Class, Function, FunctionType, IrAnnotationTypes, IrSchemaAnnotations, MethodType, Module,
    Property, PyEnum,
};
use crate::typing::Type;
use crate::{Config, Result};

mod annotations;
use annotations::{property_annotation_modules, source_module};
mod budget;
mod lowering;
#[cfg(test)]
mod lowering_tests;
mod metadata;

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
        ProjectionSettings {
            typed_numpy,
            include_overloads,
            enum_value_entries,
            enum_value_observations,
            flag_enum_values,
            open_enum_values,
            enum_alias_identity,
            nested_owners: None,
        },
    )
}

/// Independent capture options and bounded sidecars passed across the projection seam.
pub(crate) struct ProjectionSettings<'a> {
    pub(crate) typed_numpy: bool,
    pub(crate) include_overloads: bool,
    pub(crate) enum_value_entries: &'a BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
    pub(crate) enum_value_observations:
        &'a BTreeMap<String, crate::live_enum_values::LiveEnumValuesResult>,
    pub(crate) flag_enum_values: bool,
    pub(crate) open_enum_values: bool,
    pub(crate) enum_alias_identity: bool,
    pub(crate) nested_owners: Option<&'a crate::nested_metadata::NestedOwners>,
}

pub(crate) fn project_metered_with_nested(
    modules: &[Module],
    facts: &AnnotationFacts,
    cfg: &Config,
    dependency_diagnostics: &[DomainDiagnostic],
    budget: &BudgetTracker,
    settings: ProjectionSettings<'_>,
) -> Result<Projection> {
    let ProjectionSettings {
        typed_numpy,
        include_overloads,
        enum_value_entries,
        enum_value_observations,
        flag_enum_values,
        open_enum_values,
        enum_alias_identity,
        nested_owners,
    } = settings;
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
            if !matches!(py_enum.kind, PyEnumKind::Flag | PyEnumKind::IntFlag) {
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
