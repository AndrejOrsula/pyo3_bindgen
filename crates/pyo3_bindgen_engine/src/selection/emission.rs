//! Candidate-local selected emission using the complete acquired namespace.

#[cfg(test)]
use crate::normalized::{AcquisitionFacts, NormalizationInput};
#[cfg(test)]
use crate::{Config, SchemaIr};

use super::meter::{SelectionMeter, SelectionResourceError};
#[cfg(test)]
use super::source::SourceSelectionError;
use super::source::{
    Availability, DeclarationKind, SourceDependency, SourceInventory, SourceSelection,
};
use super::{EdgeKind, ReferencedTypes};
#[cfg(test)]
use crate::GenerationOptions;
#[cfg(test)]
use crate::emission::TokenStreamMetadata;
use crate::emission::selected::SelectedEmission;
use crate::emission::{EmissionPolicy, PlanEmission};
#[cfg(test)]
use crate::external_ir::ExternalIrState;
#[cfg(test)]
use crate::normalized;
use crate::normalized::NormalizedPlan;
use crate::planning::{KnownType, KnownTypeAvailability, Path, SelectedTypePolicy};
use crate::resource::{BudgetTracker, ResourcePhase};
#[cfg(test)]
use crate::schema::FunctionIr;
#[cfg(test)]
use crate::schema::FunctionKindIr;
#[cfg(test)]
use crate::schema::PropertyIr;
use crate::syntax::common::function_definition::SignatureResult;
use crate::typing::into_rs::{Mapping, ReferenceTarget, Resolution};
use crate::{PyBindgenError, emission};
#[cfg(test)]
use pyo3::ffi::Py_IsInitialized;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::env;
use std::rc::Rc;

impl From<Availability> for KnownTypeAvailability {
    fn from(value: Availability) -> Self {
        match value {
            Availability::Enabled => Self::Enabled,
            Availability::Disabled => Self::Disabled,
            Availability::Unsupported | Availability::Unacquired => Self::Unsupported,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[cfg(test)]
enum Error {
    #[error("{0:?}")]
    Source(SourceSelectionError),
    #[error(transparent)]
    Generation(PyBindgenError),
}

#[cfg(test)]
impl From<PyBindgenError> for Error {
    fn from(error: PyBindgenError) -> Self {
        Self::Generation(error)
    }
}

#[cfg(test)]
impl From<SourceSelectionError> for Error {
    fn from(error: SourceSelectionError) -> Self {
        Self::Source(error)
    }
}

fn known_types(
    inventory: &SourceInventory,
    plan: &NormalizedPlan<'_>,
    meter: &mut SelectionMeter<'_>,
) -> crate::Result<BTreeMap<Path, KnownType>> {
    let mut direct = BTreeMap::new();
    for declaration in inventory.declarations() {
        meter
            .visit()
            .map_err(SelectionResourceError::into_generation)?;
        if matches!(
            declaration.kind,
            DeclarationKind::Class | DeclarationKind::Enum
        ) {
            meter
                .charge(1)
                .map_err(SelectionResourceError::into_generation)?;
            direct.insert(
                declaration.path.clone(),
                KnownType {
                    definition: Rc::new(declaration.path.clone()),
                    via_export: None,
                    is_enum: if declaration.availability == Availability::Enabled {
                        plan.non_newtype_paths().contains(&declaration.path)
                    } else {
                        declaration.kind == DeclarationKind::Enum
                    },
                    emitted: None,
                    availability: declaration.availability.into(),
                },
            );
        }
    }
    meter
        .charge(direct.len())
        .map_err(SelectionResourceError::into_generation)?;
    let mut aliased = Vec::new();
    for alias in inventory.declarations() {
        meter
            .visit()
            .map_err(SelectionResourceError::into_generation)?;
        if alias.kind != DeclarationKind::Alias {
            continue;
        }
        // Only actual module exports introduce a namespace prefix. On-demand virtual
        // descendants remain route facts and must not manufacture another import.
        if alias
            .owner
            .as_ref()
            .and_then(|owner| inventory.declaration(&owner.to_py()))
            .is_none_or(|owner| owner.kind != DeclarationKind::Module)
        {
            continue;
        }
        let Some(origin) = &alias.canonical_origin else {
            continue;
        };
        for (definition, known) in &direct {
            meter
                .visit()
                .map_err(SelectionResourceError::into_generation)?;
            if !definition.starts_with(origin) {
                continue;
            }
            meter
                .charge(1)
                .map_err(SelectionResourceError::into_generation)?;
            let mut known = known.clone();
            known.via_export = Some(Rc::new(alias.path.clone()));
            // Canonical type availability is independent of the optional export route.
            // Explicit disabled alias roots still fail in the source projection.
            let lookup = alias.path.concat(&Path::from(&definition[origin.len()..]));
            aliased.push((lookup, known));
        }
    }
    let mut catalog = direct;
    for (lookup, known) in aliased {
        catalog.entry(lookup).or_insert(known);
    }
    Ok(catalog)
}

fn reference_edges(
    emission: &PlanEmission,
    meter: &mut SelectionMeter<'_>,
) -> crate::Result<Vec<SourceDependency>> {
    let mut edges = BTreeSet::new();
    for module in &emission.decisions.modules {
        meter
            .visit()
            .map_err(SelectionResourceError::into_generation)?;
        for observed in &module.signatures {
            meter
                .visit()
                .map_err(SelectionResourceError::into_generation)?;
            let signature = &observed.signature;
            let result = match &signature.result {
                SignatureResult::Lowered(result) => Some(&result.decision),
                SignatureResult::Constructor | SignatureResult::Setter => None,
            };
            let positions = signature
                .parameters
                .iter()
                .map(|(_, value)| &value.decision)
                .chain(result);
            for decision in positions {
                meter
                    .visit()
                    .map_err(SelectionResourceError::into_generation)?;
                let original = decision
                    .original_resolution
                    .as_deref()
                    .unwrap_or(&decision.resolution);
                for (resolution, kind) in [
                    (original, EdgeKind::TypeReference),
                    (&decision.resolution, EdgeKind::Export),
                ] {
                    meter
                        .charge(1)
                        .map_err(SelectionResourceError::into_generation)?;
                    let mut pending = vec![resolution];
                    while let Some(Resolution {
                        mapping,
                        reference,
                        children,
                    }) = pending.pop()
                    {
                        meter
                            .visit()
                            .map_err(SelectionResourceError::into_generation)?;
                        if let Some(reference) = reference {
                            if let ReferenceTarget::Local(target) = &reference.target {
                                match kind {
                                    EdgeKind::TypeReference => {
                                        meter
                                            .charge(1)
                                            .map_err(SelectionResourceError::into_generation)?;
                                        edges.insert(SourceDependency {
                                            source: signature.member.clone(),
                                            kind,
                                            target: target.as_ref().clone(),
                                        });
                                    }
                                    EdgeKind::Export
                                        if matches!(mapping, Mapping::Local { .. }) =>
                                    {
                                        if let Some(export) = &reference.via_export {
                                            meter
                                                .charge(1)
                                                .map_err(SelectionResourceError::into_generation)?;
                                            edges.insert(SourceDependency {
                                                source: signature.member.clone(),
                                                kind,
                                                target: export.as_ref().clone(),
                                            });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        meter
                            .charge(children.len())
                            .map_err(SelectionResourceError::into_generation)?;
                        pending.extend(children);
                    }
                }
            }
        }
    }
    meter
        .charge(edges.len())
        .map_err(SelectionResourceError::into_generation)?;
    Ok(edges.into_iter().collect())
}

#[cfg(test)]
fn generate(
    schema: SchemaIr,
    cfg: Config,
    roots: &[&str],
    referenced: ReferencedTypes,
    builders: bool,
) -> Result<(PlanEmission, SourceSelection), Error> {
    let mut meter = SelectionMeter::unbounded();
    let (finish, inventory) = ExternalIrState::register(None, schema)
        .finish_observed(&cfg, SourceInventory::from_validated)?;
    assert_eq!(finish.validation_lowering_passes, 1);
    let candidates = normalized::normalize(
        NormalizationInput {
            acquisition: AcquisitionFacts::external_ir(vec!["selected_fixture".into()], None)
                .with_annotations(finish.annotations),
            config: cfg,
            modules: finish.modules,
            dependency_diagnostics: vec![],
            live_parents: vec![],
        },
        &BudgetTracker::new(crate::GenerationBudget::default()),
    )?;
    let candidate = &candidates;
    let plan = NormalizedPlan::build(candidate.graph(), candidate.config(), None)?;
    let original_modules = serde_json::to_vec(plan.graph().modules()).unwrap();
    let original_hashes = plan.graph().input_hashes().clone();
    let projection = inventory
        .project(plan.graph().modules(), plan.config())
        .unwrap();
    let mut source = projection.select(roots, referenced)?;
    let selected = SelectedEmission::new(
        source
            .selection
            .retained
            .keys()
            .map(|path| Path::from_py(path))
            .collect(),
        known_types(&source.inventory, &plan, &mut meter)?,
        match referenced {
            ReferencedTypes::Include => SelectedTypePolicy::Include,
            ReferencedTypes::Dynamic => SelectedTypePolicy::Dynamic,
        },
    );
    let policy = EmissionPolicy::new(TokenStreamMetadata::Included)
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_operation_id("op:private-selection-fixture");
    loop {
        let emitted = emission::emit_selected_plan(&plan, &policy, &selected)?;
        let previous = source.selection.retained.clone();
        source = source.extend_dependencies(
            roots,
            referenced,
            reference_edges(&emitted, &mut meter)?,
        )?;
        if source.selection.retained == previous {
            assert_eq!(
                serde_json::to_vec(plan.graph().modules()).unwrap(),
                original_modules
            );
            assert_eq!(plan.graph().input_hashes(), &original_hashes);
            return Ok((emitted, source));
        }
        assert!(
            previous
                .keys()
                .all(|path| source.selection.retained.contains_key(path))
        );
        selected.update_retained(
            source
                .selection
                .retained
                .keys()
                .map(|path| Path::from_py(path))
                .collect(),
        )?;
    }
}

/// Selected preparation for one already acquired candidate. Both adaptive candidates invoke
/// this independently; only the caller's exact artifact selector chooses the final result.
pub(crate) fn emit_candidate(
    plan: &NormalizedPlan<'_>,
    request: &super::Request,
    policy: &EmissionPolicy,
    budget: &BudgetTracker,
) -> crate::Result<(PlanEmission, SourceSelection)> {
    let mut meter = SelectionMeter::new(budget, ResourcePhase::Emission);
    meter
        .entry()
        .map_err(SelectionResourceError::into_generation)?;
    let inventory = plan.graph().selection_inventory().ok_or_else(|| {
        PyBindgenError::CodegenError("selection requires pre-registration acquisition".into())
    })?;
    meter
        .charge(request.roots.len())
        .map_err(SelectionResourceError::into_generation)?;
    let roots = request.roots.iter().map(String::as_str).collect::<Vec<_>>();
    let projection = inventory
        .project_plan_metered(plan, &mut meter)
        .map_err(PyBindgenError::from)?;
    let mut source = projection
        .select_metered(&roots, request.referenced_types, &mut meter)
        .map_err(PyBindgenError::from)?;
    meter
        .charge(source.selection.retained.len().saturating_mul(2))
        .map_err(SelectionResourceError::into_generation)?;
    let selected = SelectedEmission::new(
        source
            .selection
            .retained
            .keys()
            .map(|path| Path::from_py(path))
            .collect(),
        known_types(&source.inventory, plan, &mut meter)?,
        match request.referenced_types {
            ReferencedTypes::Include => SelectedTypePolicy::Include,
            ReferencedTypes::Dynamic => SelectedTypePolicy::Dynamic,
        },
    )
    .with_budget(budget)
    .with_member_scopes(
        source
            .inventory
            .member_scopes_metered(&mut meter)
            .map_err(SelectionResourceError::into_generation)?,
    );
    loop {
        meter
            .visit()
            .map_err(SelectionResourceError::into_generation)?;
        meter
            .checkpoint()
            .map_err(SelectionResourceError::into_generation)?;
        let emitted = emission::emit_selected_plan(plan, policy, &selected)?;
        meter
            .checkpoint()
            .map_err(SelectionResourceError::into_generation)?;
        meter
            .charge(source.selection.retained.len())
            .map_err(SelectionResourceError::into_generation)?;
        let previous = source.selection.retained.clone();
        let edges = reference_edges(&emitted, &mut meter)?;
        source = source
            .extend_dependencies_metered(&roots, request.referenced_types, edges, &mut meter)
            .map_err(PyBindgenError::from)?;
        if previous == source.selection.retained {
            meter
                .exit()
                .map_err(SelectionResourceError::into_generation)?;
            return Ok((emitted, source));
        }
        debug_assert!(
            previous
                .keys()
                .all(|path| source.selection.retained.contains_key(path)),
            "selection dependency extension must retain all previously retained paths"
        );
        meter
            .charge(source.selection.retained.len())
            .map_err(SelectionResourceError::into_generation)?;
        selected.update_retained(
            source
                .selection
                .retained
                .keys()
                .map(|path| Path::from_py(path))
                .collect(),
        )?;
    }
}

#[test]
fn selected_ir_retains_exact_alias_dependencies_and_dynamic_fallbacks() {
    let fixture = || {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/selection/references.json"
        ))
        .unwrap()
    };
    let cfg = Config {
        generate_dependencies: false,
        generate_preludes: false,
        ..Config::default()
    };
    let (included, source) = generate(
        fixture(),
        cfg.clone(),
        &["pkg.exports.echo"],
        ReferencedTypes::Include,
        false,
    )
    .unwrap();
    assert_eq!(
        source
            .selection
            .retained
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "pkg",
            "pkg.a",
            "pkg.a.Item",
            "pkg.exports",
            "pkg.exports.PublicItem",
            "pkg.exports.echo"
        ]
    );
    let included = crate::RustArtifact::from_tokens(included.generated.tokens).unwrap();
    assert!(
        included
            .as_ref()
            .contains("pub use super::a::Item as PublicItem;")
    );
    assert!(!included.as_ref().contains("pub struct A"));
    let (dynamic, source) = generate(
        fixture(),
        cfg,
        &["pkg.exports.echo"],
        ReferencedTypes::Dynamic,
        false,
    )
    .unwrap();
    assert_eq!(
        source
            .selection
            .retained
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["pkg", "pkg.exports", "pkg.exports.echo"]
    );
    assert_eq!(source.selection.fallbacks.len(), 1);
    let dynamic = crate::RustArtifact::from_tokens(dynamic.generated.tokens).unwrap();
    assert!(
        dynamic
            .as_ref()
            .contains("::pyo3::Bound<'py, ::pyo3::types::PyAny>")
    );
    assert!(!dynamic.as_ref().contains("PublicItem"));
}

#[test]
fn selected_ir_enabled_alias_replaces_disabled_direct_declaration() {
    let fixture = || {
        serde_json::from_value(serde_json::json!({"modules": [
            {"name": "other", "is_package": false, "classes": [{"name": "other.Target"}]},
            {"name": "api", "is_package": false,
             "functions": [{"name": "api.Target", "kind": "Function"}],
             "imports": [{"origin": "other.Target", "target": "api.Target"}]}
        ]}))
        .unwrap()
    };
    let cfg = Config {
        generate_functions: false,
        generate_dependencies: false,
        generate_preludes: false,
        ..Config::default()
    };
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        let (emitted, source) =
            generate(fixture(), cfg.clone(), &["api.Target"], policy, false).unwrap();
        assert_eq!(
            source.selection.retained,
            BTreeMap::from([
                ("api".to_owned(), super::Extent::Structure),
                ("api.Target".to_owned(), super::Extent::Surface),
                ("other".to_owned(), super::Extent::Structure),
                ("other.Target".to_owned(), super::Extent::Surface),
            ])
        );
        assert!(source.selection.fallbacks.is_empty());
        let artifact = crate::RustArtifact::from_tokens(emitted.generated.tokens).unwrap();
        assert!(artifact.as_ref().contains("pub use super::other::Target;"));
        assert!(!artifact.as_ref().contains("pub fn Target"));
    }
}

#[test]
fn selected_ir_alias_replacing_disabled_class_keeps_canonical_enum_kind() {
    let fixture = || {
        serde_json::from_value(serde_json::json!({"modules": [
            {"name": "other", "is_package": false, "enums": [{
                "name": "other.Kind", "kind": "Enum",
                "variants": [{"py_name": "A", "value_repr": "1"}]
            }]},
            {"name": "api", "is_package": false, "classes": [
                {"name": "api.Base"},
                {"name": "api.Target", "base_classes": ["api.Base"]}
             ],
             "imports": [{"origin": "other.Kind", "target": "api.Target"}],
             "functions": [{"name": "api.take", "kind": "Function",
                "params": [{"name": "value", "kind": "PositionalOrKeyword", "annotation": "Target", "has_default": false}],
                "return_type": "Target"
             }]}
        ]}))
        .unwrap()
    };
    let cfg = Config {
        generate_classes: false,
        generate_dependencies: false,
        generate_preludes: false,
        ..Config::default()
    };
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        let (emitted, source) = generate(
            fixture(),
            cfg.clone(),
            &["api.Target", "api.take"],
            policy,
            false,
        )
        .unwrap();
        assert_eq!(
            source.inventory.declaration("api.Target").unwrap().kind,
            DeclarationKind::Alias
        );
        assert!(!source.selection.retained.contains_key("api.Base"));
        let decision = &emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.signatures)
            .find(|observed| observed.signature.member.to_py() == "api.take")
            .unwrap()
            .signature
            .parameters[0]
            .1
            .decision;
        assert_eq!(
            decision.resolution.mapping,
            Mapping::Local { is_enum: true }
        );
        assert!(
            matches!(&decision.resolution.reference.as_ref().unwrap().target, ReferenceTarget::Local(path) if path.to_py() == "other.Kind")
        );
    }
}

#[test]
fn selected_ir_disabled_local_identity_never_rebinds_to_external_adapter() {
    let fixture = || {
        serde_json::from_value(serde_json::json!({"modules": [
        {"name": "numpy", "is_package": false, "classes": [{"name": "numpy.ndarray"}]},
        {"name": "consumer", "is_package": false, "functions": [{
            "name": "consumer.take", "kind": "Function",
            "params": [{"name": "value", "kind": "PositionalOrKeyword", "annotation": "numpy.ndarray", "has_default": false}],
            "return_type": "numpy.ndarray"
        }]}
    ]})).unwrap()
    };
    for enabled in [true, false] {
        let cfg = Config {
            generate_classes: enabled,
            generate_dependencies: false,
            generate_preludes: false,
            ..Config::default()
        };
        let (dynamic, selection) = generate(
            fixture(),
            cfg.clone(),
            &["consumer.take"],
            ReferencedTypes::Dynamic,
            false,
        )
        .unwrap();
        assert!(!selection.selection.retained.contains_key("numpy.ndarray"));
        assert_eq!(selection.selection.fallbacks.len(), 1);
        for module in dynamic.decisions.modules {
            for observed in module.signatures {
                let resolution = observed.signature.parameters[0]
                    .1
                    .decision
                    .resolution
                    .clone();
                assert_eq!(resolution.mapping, Mapping::Dynamic);
                assert!(
                    matches!(resolution.reference.unwrap().target, ReferenceTarget::Local(ref path) if path.to_py() == "numpy.ndarray")
                );
            }
        }
        let included = generate(
            fixture(),
            cfg,
            &["consumer.take"],
            ReferencedTypes::Include,
            false,
        );
        if enabled {
            assert!(
                included
                    .unwrap()
                    .1
                    .selection
                    .retained
                    .contains_key("numpy.ndarray")
            );
        } else {
            assert!(
                matches!(included, Err(Error::Source(SourceSelectionError::Kernel(super::SelectionError::DisabledDependency { target, kind: EdgeKind::TypeReference, .. }))) if target == "numpy.ndarray")
            );
        }
    }
}

#[test]
fn selected_ir_disabled_container_dependencies_remain_visible() {
    for (annotation, target) in [
        ("dict[str, ItemA]", "retention.ItemA"),
        ("dict[Key, str]", "retention.Key"),
        ("set[Key]", "retention.Key"),
    ] {
        let fixture = || {
            let mut schema: serde_json::Value = serde_json::from_str(include_str!(
                "../../tests/fixtures/selection/retention.json"
            ))
            .unwrap();
            schema["modules"][0]["functions"].as_array_mut().unwrap().push(serde_json::json!({
                "name": "retention.disabled_container", "kind": "Function",
                "params": [{"name": "value", "kind": "PositionalOrKeyword", "annotation": annotation, "has_default": false}],
                "return_type": annotation
            }));
            serde_json::from_value(schema).unwrap()
        };
        let cfg = Config {
            generate_dependencies: false,
            generate_classes: false,
            generate_enums: false,
            ..Config::default()
        };
        let included = generate(
            fixture(),
            cfg.clone(),
            &["retention.disabled_container"],
            ReferencedTypes::Include,
            false,
        );
        assert!(
            matches!(included, Err(Error::Source(SourceSelectionError::Kernel(super::SelectionError::DisabledDependency { target: actual, kind: EdgeKind::TypeReference, .. }))) if actual == target),
            "{annotation}"
        );
        let (_, source) = generate(
            fixture(),
            cfg,
            &["retention.disabled_container"],
            ReferencedTypes::Dynamic,
            false,
        )
        .unwrap();
        assert_eq!(
            source.selection.fallbacks,
            BTreeSet::from([super::Fallback {
                source: "retention.disabled_container".into(),
                target: target.into(),
                reason: super::FallbackReason::Disabled,
            }])
        );
    }
}

#[test]
fn selected_ir_disabled_alias_route_uses_retained_canonical_type() {
    let fixture = || {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/selection/references.json"
        ))
        .unwrap()
    };
    let cfg = Config {
        generate_dependencies: false,
        generate_imports: false,
        ..Config::default()
    };
    for (policy, target_root, typed) in [
        (ReferencedTypes::Include, false, true),
        (ReferencedTypes::Dynamic, false, false),
        (ReferencedTypes::Dynamic, true, true),
    ] {
        let mut roots = vec!["pkg.exports.echo"];
        if target_root {
            roots.push("pkg.a.Item");
        }
        let (emitted, source) = generate(fixture(), cfg.clone(), &roots, policy, false).unwrap();
        assert!(
            !source
                .selection
                .retained
                .contains_key("pkg.exports.PublicItem")
        );
        assert_eq!(source.selection.fallbacks.is_empty(), typed);
        let signature = &emitted
            .decisions
            .modules
            .iter()
            .flat_map(|module| &module.signatures)
            .find(|observed| observed.signature.member.to_py() == "pkg.exports.echo")
            .unwrap()
            .signature;
        let resolution = &signature.parameters[0].1.decision.resolution;
        assert_eq!(
            resolution.mapping,
            if typed {
                Mapping::Local { is_enum: false }
            } else {
                Mapping::Dynamic
            }
        );
        assert!(resolution.reference.as_ref().unwrap().via_export.is_none());
        assert!(
            matches!(&resolution.reference.as_ref().unwrap().target, ReferenceTarget::Local(path) if path.to_py() == "pkg.a.Item")
        );
    }
    assert!(
        matches!(generate(fixture(), cfg, &["pkg.exports.PublicItem"], ReferencedTypes::Include, false), Err(Error::Source(SourceSelectionError::DisabledRoot(path))) if path == "pkg.exports.PublicItem")
    );
}

#[test]
fn selected_ir_reconciles_types_retained_by_another_root() {
    let fixture = serde_json::from_str(include_str!(
        "../../tests/fixtures/selection/references.json"
    ))
    .unwrap();
    let (emitted, source) = generate(
        fixture,
        Config {
            generate_dependencies: false,
            generate_preludes: false,
            ..Config::default()
        },
        &["pkg.a.Item", "pkg.exports.echo"],
        ReferencedTypes::Dynamic,
        false,
    )
    .unwrap();
    assert!(source.selection.fallbacks.is_empty());
    assert!(
        source
            .selection
            .retained
            .contains_key("pkg.exports.PublicItem")
    );
    let observed = emitted
        .decisions
        .modules
        .iter()
        .flat_map(|module| &module.signatures)
        .find(|observed| observed.signature.member.to_py() == "pkg.exports.echo")
        .unwrap();
    assert_eq!(
        observed.signature.parameters[0]
            .1
            .decision
            .resolution
            .mapping,
        Mapping::Local { is_enum: false }
    );
}

#[test]
fn selected_ir_full_root_preserves_canonical_output_and_report() {
    for builders in [false, true] {
        let fixture = || {
            serde_json::from_str(include_str!(
                "../../tests/fixtures/selection/references.json"
            ))
            .unwrap()
        };
        let cfg = Config {
            generate_dependencies: false,
            ..Config::default()
        };
        let (selected, _) = generate(
            fixture(),
            cfg.clone(),
            &["pkg"],
            ReferencedTypes::Include,
            builders,
        )
        .unwrap();
        let finish = ExternalIrState::register(None, fixture())
            .finish(&cfg)
            .unwrap();
        let candidates = normalized::normalize(
            NormalizationInput {
                acquisition: AcquisitionFacts::external_ir(vec!["selected_fixture".into()], None)
                    .with_annotations(finish.annotations),
                config: cfg,
                modules: finish.modules,
                dependency_diagnostics: vec![],
                live_parents: vec![],
            },
            &BudgetTracker::new(crate::GenerationBudget::default()),
        )
        .unwrap();
        let candidate = &candidates;
        let plan = NormalizedPlan::build(candidate.graph(), candidate.config(), None).unwrap();
        let full = emission::emit_plan(
            &plan,
            &EmissionPolicy::new(TokenStreamMetadata::Included)
                .with_generation_options(GenerationOptions::new().with_call_builders(builders))
                .with_operation_id("op:private-selection-fixture"),
        )
        .unwrap();
        assert_eq!(
            crate::RustArtifact::from_tokens(selected.generated.tokens)
                .unwrap()
                .as_ref(),
            crate::RustArtifact::from_tokens(full.generated.tokens)
                .unwrap()
                .as_ref(),
            "builders: {builders}"
        );
        assert_eq!(
            serde_json::to_value(selected.generated.report).unwrap(),
            serde_json::to_value(full.generated.report).unwrap()
        );
    }
}

#[test]
fn selected_ir_structural_descendant_omits_unselected_diamond_forwarders() {
    use crate::syntax::common::function_definition::MemberLocation;
    let fixture = || {
        let mut schema: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/selection/references.json"
        ))
        .unwrap();
        schema["modules"][1]["functions"] = serde_json::json!([{
            "name": "pkg.b.get_d", "kind": "Function", "params": [], "return_type": "D"
        }]);
        serde_json::from_value(schema).unwrap()
    };
    for requested in [false, true] {
        let mut roots = vec!["pkg.a.A.foo", "pkg.b.get_d"];
        if requested {
            roots.push("pkg.b.D.foo");
        }
        let (emitted, source) = generate(
            fixture(),
            Config {
                generate_dependencies: false,
                ..Config::default()
            },
            &roots,
            ReferencedTypes::Include,
            true,
        )
        .unwrap();
        assert_eq!(
            source.selection.retained.contains_key("pkg.b.D.foo"),
            requested
        );
        let emits_forwarder = emitted.decisions.modules.iter().flat_map(|module| &module.signatures).any(|observed| {
            observed.signature.member.to_py() == "pkg.a.A.foo" && observed.locations.iter().any(|location| {
                matches!(location, MemberLocation::Inherent { class, .. } if class == "D")
            })
        });
        assert_eq!(emits_forwarder, requested);
        let artifact = crate::RustArtifact::from_tokens(emitted.generated.tokens).unwrap();
        assert_eq!(
            artifact.as_ref().contains("pub struct D_fooCall"),
            requested
        );
    }
}

#[test]
fn selected_ir_omitted_diamond_keeps_module_builder_type_reservations() {
    let method = |owner: &str| {
        serde_json::json!({
            "name": format!("naming.{owner}.foo"), "kind": {"Method": {"method_type": "Instance"}},
            "params": [{"name": "self", "kind": "PositionalOrKeyword", "annotation": "", "has_default": false}],
            "return_type": "int"
        })
    };
    let fixture = || {
        serde_json::from_value(serde_json::json!({"modules": [{
        "name": "naming", "is_package": false,
        "classes": [
            {"name": "naming.A", "methods": [method("A")]},
            {"name": "naming.B", "methods": [method("B")]},
            {"name": "naming.Joint", "base_classes": ["naming.A", "naming.B"]}
        ],
        "functions": [{"name": "naming.Joint_foo", "kind": "Function", "params": [], "return_type": "int"}]
    }]})).unwrap()
    };
    let builder_result = |emitted: PlanEmission| {
        use quote::ToTokens;
        let syntax: syn::File = syn::parse2(emitted.generated.tokens).unwrap();
        let module = syntax
            .items
            .into_iter()
            .find_map(|item| match item {
                syn::Item::Mod(module) if module.ident == "naming" => Some(module),
                _ => None,
            })
            .unwrap();
        module
            .content
            .unwrap()
            .1
            .into_iter()
            .find_map(|item| match item {
                syn::Item::Fn(function) if function.sig.ident == "Joint_foo_builder" => {
                    Some(function.sig.output.to_token_stream().to_string())
                }
                _ => None,
            })
            .unwrap()
    };
    let cfg = Config {
        generate_dependencies: false,
        ..Config::default()
    };
    let full = generate(
        fixture(),
        cfg.clone(),
        &["naming"],
        ReferencedTypes::Include,
        true,
    )
    .unwrap()
    .0;
    let selected = generate(
        fixture(),
        cfg,
        &["naming.Joint_foo"],
        ReferencedTypes::Include,
        true,
    )
    .unwrap()
    .0;
    assert_eq!(builder_result(selected), builder_result(full));
}

#[test]
fn selected_ir_consumers_run_without_initializing_generation_python() {
    use crate::bounded_consumer;
    use std::fs;
    use std::process::Command;

    const CHILD: &str = "PYO3_BINDGEN_SELECTED_CONSUMER_CHILD";
    if env::var_os(CHILD).is_none() {
        let mut directory = bounded_consumer::OwnedTempDir::allocate("selected_child").unwrap();
        let mut command = Command::new(env::current_exe().unwrap());
        command.args([
            "--exact",
            "selection::emission::selected_ir_consumers_run_without_initializing_generation_python",
            "--nocapture",
        ]).env(CHILD, "1");
        let output = directory
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            output.stdout,
            output.stderr
        );
        return;
    }
    // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
    let retention_roots: &[&str] = &[
        "retention.A.foo",
        "retention.B.bar",
        "retention.B.value",
        "retention.echo_optional",
        "retention.echo_optional_dict",
        "retention.echo_dict",
        "retention.echo_set",
        "retention.echo_kwargs",
        "retention_api.echo",
        "retention_api.via_module",
    ];
    let reference_roots: &[&str] = &[
        "pkg.b.D.foo",
        "pkg.b.B.bar",
        "pkg.exports.echo",
        "pkg.exports.via_module",
    ];
    let cases = [
        (
            "retention",
            retention_roots,
            include_str!("../../tests/fixtures/selection/retention.json"),
            include_str!("../../tests/fixtures/selection/retention.py"),
            include_str!("../../tests/fixtures/selection/retention_consumer.rs"),
        ),
        (
            "references",
            reference_roots,
            include_str!("../../tests/fixtures/selection/references.json"),
            include_str!("../../tests/fixtures/selection/references.py"),
            include_str!("../../tests/fixtures/selection/selected_reference_consumer.rs"),
        ),
        (
            "canonical_aliases",
            reference_roots,
            include_str!("../../tests/fixtures/selection/references.json"),
            include_str!("../../tests/fixtures/selection/references.py"),
            include_str!("../../tests/fixtures/selection/selected_reference_consumer.rs"),
        ),
        (
            "colliding_aliases",
            reference_roots,
            include_str!("../../tests/fixtures/selection/references.json"),
            include_str!("../../tests/fixtures/selection/references.py"),
            include_str!("../../tests/fixtures/selection/selected_reference_consumer.rs"),
        ),
        (
            "coexisting_aliases",
            reference_roots,
            include_str!("../../tests/fixtures/selection/references.json"),
            include_str!("../../tests/fixtures/selection/references.py"),
            include_str!("../../tests/fixtures/selection/selected_reference_consumer.rs"),
        ),
    ];
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("selected_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    for (name, roots, schema, setup, program) in cases {
        fs::write(consumer.path().join("src/main.rs"), program).unwrap();
        fs::write(consumer.path().join("src/setup.py"), setup).unwrap();
        for referenced in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            for builders in [false, true] {
                let mut fixture: SchemaIr = serde_json::from_str(schema).unwrap();
                if name == "colliding_aliases" {
                    fixture.modules[2].properties.push(PropertyIr {
                        name: "pkg.exports.PublicItem".to_owned(),
                        py_type: "int".to_owned(),
                        setter_type: None,
                        readonly: true,
                        docstring: None,
                        setter_docstring: None,
                    });
                }
                if name == "coexisting_aliases" {
                    fixture.modules[2].functions.push(FunctionIr {
                        name: "pkg.exports.PublicItem".to_owned(),
                        kind: FunctionKindIr::Function,
                        params: Vec::new(),
                        return_type: "Any".to_owned(),
                        docstring: None,
                    });
                }
                let cfg = Config {
                    generate_dependencies: false,
                    generate_imports: name != "canonical_aliases",
                    generate_properties: name != "colliding_aliases",
                    ..Config::default()
                };
                let (emitted, source) =
                    generate(fixture, cfg, roots, referenced, builders).unwrap();
                if name == "retention" {
                    assert!(source.selection.retained.contains_key("retention.B.foo"));
                    assert!(
                        !source
                            .selection
                            .retained
                            .contains_key("retention.B.unrelated")
                    );
                    for target in ["retention.ItemA", "retention.ItemB", "retention.Key"] {
                        assert_eq!(
                            source.selection.retained.contains_key(target),
                            referenced == ReferencedTypes::Include
                        );
                    }
                } else {
                    assert!(source.selection.retained.contains_key("pkg.a.A.foo"));
                    assert!(!source.selection.retained.contains_key("pkg.b.C.foo"));
                    for module in &emitted.decisions.modules {
                        for observed in &module.signatures {
                            let expected = match observed.signature.member.to_py().as_str() {
                                "pkg.a.A.foo" => "pkg.a.Item",
                                "pkg.b.B.bar" => "pkg.b.Item",
                                _ => continue,
                            };
                            let decision = &observed.signature.parameters[0].1.decision;
                            assert!(
                                matches!(&decision.original_resolution.as_ref().unwrap().reference.as_ref().unwrap().target, ReferenceTarget::Local(path) if path.to_py() == expected)
                            );
                        }
                    }
                }
                let artifact = crate::RustArtifact::from_tokens(emitted.generated.tokens).unwrap();
                fs::write(consumer.path().join("src/bindings.rs"), artifact.as_ref()).unwrap();
                for edition in ["2021", "2024"] {
                    fs::write(consumer.path().join("Cargo.toml"), format!(
                        "[package]\nname = \"selected_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[features]\ntyped = []\nbuilders = []\ncoexisting = []\n\n[dependencies]\npyo3 = {{ version = \"={}\", features = [\"auto-initialize\"] }}\n",
                        env!("PYO3_BINDGEN_PYO3_VERSION"),
                    )).unwrap();
                    let mut command =
                        Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
                    command
                        .args(["run", "--offline", "--quiet"])
                        .current_dir(consumer.path())
                        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
                    if referenced == ReferencedTypes::Include {
                        command.args(["--features", "typed"]);
                    }
                    if builders {
                        command.args(["--features", "builders"]);
                    }
                    if name == "coexisting_aliases" {
                        command.args(["--features", "coexisting"]);
                    }
                    let output = consumer
                        .run(&mut command, bounded_consumer::cargo_command_timeout())
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "{name}, {referenced:?}, builders {builders}, edition {edition}: {}\n{}",
                        output.stdout,
                        output.stderr
                    );
                }
            }
        }
    }
    // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
}
