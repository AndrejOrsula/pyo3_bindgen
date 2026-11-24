use super::acquisition::DescendantScope;
use super::meter::{SelectionMeter, SelectionResourceError};
use super::source::{SourceInventory, SourceProjectionError, SourceSelectionError};
use super::{Edge, EdgeKind, Graph, Node, ReferencedTypes};
use crate::annotation::AnnotationFacts;
use crate::resource::{BudgetTracker, ResourceKind, ResourceLimitExceeded, ResourcePhase};
use crate::schema::{
    ClassIr, FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, ParameterIr,
    ParameterKindIr, SchemaIr,
};
use crate::syntax::{IrSchemaAnnotations, Module, Path};
use crate::{Config, GenerationBudget, GenerationOptions, PyBindgenError, schema_validation};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::Duration;

fn budget(max_model_nodes: usize) -> GenerationBudget {
    GenerationBudget {
        max_model_nodes,
        max_wall_time: Duration::from_secs(30),
        max_peak_rss_delta_bytes: None,
        ..GenerationBudget::default()
    }
}

fn assert_native_limit(error: SelectionResourceError, phase: ResourcePhase) {
    let native = error.clone().into_generation();
    assert!(matches!(
        native,
        PyBindgenError::ResourceLimitExceeded(ResourceLimitExceeded {
            kind: ResourceKind::ModelNodes,
            phase: observed_phase,
            ..
        }) if observed_phase == phase
    ));
    assert!(matches!(
        error,
        SelectionResourceError::Limit(ResourceLimitExceeded {
            kind: ResourceKind::ModelNodes,
            phase: observed_phase,
            ..
        }) if observed_phase == phase
    ));
}

fn schema() -> SchemaIr {
    SchemaIr {
        modules: vec![ModuleIr {
            name: "budget".to_owned(),
            docstring: None,
            is_package: true,
            classes: vec![ClassIr {
                name: "budget.Item".to_owned(),
                base_classes: Vec::new(),
                docstring: None,
                methods: vec![FunctionIr {
                    name: "run".to_owned(),
                    kind: FunctionKindIr::Method {
                        method_type: MethodKindIr::Instance,
                    },
                    params: vec![ParameterIr {
                        name: "self".to_owned(),
                        kind: ParameterKindIr::PositionalOrKeyword,
                        annotation: String::new(),
                        has_default: false,
                    }],
                    return_type: String::new(),
                    docstring: None,
                }],
                properties: Vec::new(),
            }],
            enums: Vec::new(),
            functions: vec![FunctionIr {
                name: "budget.make".to_owned(),
                kind: FunctionKindIr::Function,
                params: Vec::new(),
                return_type: String::new(),
                docstring: None,
            }],
            properties: Vec::new(),
            submodules: Vec::new(),
            prelude: Vec::new(),
            imports: vec![ImportIr {
                origin: "budget.Item".to_owned(),
                target: "budget.PublicItem".to_owned(),
            }],
            type_vars: Vec::new(),
        }],
    }
}

fn modules(schema: &SchemaIr, cfg: &Config) -> Vec<Module> {
    let annotations = IrSchemaAnnotations::new(&schema.modules);
    let mut facts = AnnotationFacts::default();
    schema
        .modules
        .iter()
        .map(|module| Module::from_ir_in_schema(cfg, module, &annotations, &mut facts))
        .collect::<crate::Result<Vec<_>>>()
        .expect("budget schema modules build successfully")
}

fn run_inventory(
    schema: &SchemaIr,
    cfg: &Config,
    meter: &mut SelectionMeter<'_>,
) -> Result<SourceInventory, SelectionResourceError> {
    let validated = schema_validation::validate_schema(schema, cfg)
        .expect("budget test schema passes validation");
    SourceInventory::from_validated_metered(&validated, meter)
}

fn prepared() -> (Config, SourceInventory, Vec<Module>) {
    let cfg = Config::default();
    let schema = schema();
    let mut capture_meter = SelectionMeter::unbounded();
    let inventory = run_inventory(&schema, &cfg, &mut capture_meter)
        .expect("valid budget fixture creates an inventory");
    let modules = modules(&schema, &cfg);
    (cfg, inventory, modules)
}

fn projection<'a>(
    inventory: &SourceInventory,
    modules: &'a [Module],
    cfg: &'a Config,
    meter: &mut SelectionMeter<'_>,
) -> Result<super::source::SourceProjection<'a>, SourceProjectionError> {
    inventory.project_metered(modules, cfg, meter)
}

#[test]
fn validated_inventory_exact_budget_passes_and_one_less_is_typed() {
    let cfg = Config::default();
    let schema = schema();
    let mut unbounded = SelectionMeter::unbounded();
    run_inventory(&schema, &cfg, &mut unbounded).expect("unbounded inventory captures the fixture");
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    run_inventory(&schema, &cfg, &mut exact).expect("inventory fits its measured exact budget");
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    let error = run_inventory(&schema, &cfg, &mut below).unwrap_err();
    assert_native_limit(error, ResourcePhase::Validation);
}

#[test]
fn c3_self_alias_shadowing_does_not_consume_inventory_budget() {
    const REQUIRED_NODES: usize = 49;

    let cfg = Config::default();
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{
            "name": "budget",
            "is_package": false,
            "classes": [
                { "name": "budget.Base" },
                { "name": "budget.Base.Child" },
                { "name": "budget.Mixin" },
                {
                    "name": "budget.Derived",
                    "base_classes": ["budget.Base", "budget.Mixin"]
                }
            ]
        }]
    }))
    .expect("valid nested C3 budget fixture");
    let validation_budget = BudgetTracker::new(budget(100_000));
    let validated =
        schema_validation::validate_schema_with_enum_values_and_budget_and_nested_selection(
            &schema,
            &cfg,
            &GenerationOptions::new().with_nested_classes(true),
            &BTreeMap::new(),
            &validation_budget,
            true,
        )
        .expect("nested C3 budget fixture validates");
    assert!(validated.c3_linearizations().is_some());
    assert_eq!(validated.nested_owners().len(), 1);

    // The 49-node boundary is pinned from the pre-refactor inventory walk.
    let tracker = BudgetTracker::new(budget(REQUIRED_NODES));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    SourceInventory::from_validated_metered(&validated, &mut exact)
        .expect("nested C3 inventory fits the original exact node boundary");
    assert_eq!(exact.nodes(), REQUIRED_NODES);

    let tracker = BudgetTracker::new(budget(REQUIRED_NODES - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    assert_native_limit(
        SourceInventory::from_validated_metered(&validated, &mut below).unwrap_err(),
        ResourcePhase::Validation,
    );
}

#[test]
fn live_inventory_sidecar_exact_budget_passes_and_one_less_is_typed() {
    let cfg = Config::default();
    let schema = schema();
    let mut facts = AnnotationFacts::default();
    let modules = modules(&schema, &cfg);
    facts.enable_selection();
    let selection = facts.selection_mut().expect("selection sidecar");
    selection.record_blocked(
        Path::from_py("budget.missing"),
        super::acquisition::BlockedKind::Unacquired,
        DescendantScope::Subtree,
    );
    selection.record_hierarchy(
        Path::from_py("budget.Item"),
        vec![Path::from_py("budget.Base")],
        vec![Path::from_py("budget.Base")],
        BTreeMap::from([(String::from("run"), Path::from_py("budget.Item.run"))]),
    );

    let mut unbounded = SelectionMeter::unbounded();
    SourceInventory::from_live_metered(&modules, &facts, &mut unbounded)
        .expect("live inventory captures the recorded sidecar")
        .expect("live inventory");
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Normalization);
    SourceInventory::from_live_metered(&modules, &facts, &mut exact)
        .expect("live inventory fits its measured exact budget")
        .expect("live inventory");
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Normalization);
    let error = SourceInventory::from_live_metered(&modules, &facts, &mut below).unwrap_err();
    assert_native_limit(error, ResourcePhase::Normalization);
}

#[test]
fn candidate_projection_exact_budget_passes_and_one_less_is_typed() {
    let (cfg, inventory, modules) = prepared();
    let mut unbounded = SelectionMeter::unbounded();
    projection(&inventory, &modules, &cfg, &mut unbounded)
        .expect("unbounded projection builds from the inventory");
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    projection(&inventory, &modules, &cfg, &mut exact)
        .expect("projection fits its measured exact budget");
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let Err(error) = projection(&inventory, &modules, &cfg, &mut below) else {
        panic!("projection crossed the boundary without a resource error");
    };
    let SourceProjectionError::Resource(error) = error else {
        panic!("projection crossed the boundary without a resource error");
    };
    assert_native_limit(error, ResourcePhase::Emission);
}

#[test]
fn duplicate_root_closure_exact_budget_preserves_finite_witness() {
    let (cfg, inventory, modules) = prepared();
    let mut projection_meter = SelectionMeter::unbounded();
    let projection = projection(&inventory, &modules, &cfg, &mut projection_meter)
        .expect("budget fixture projection builds");

    let mut unbounded = SelectionMeter::unbounded();
    let duplicate = projection
        .select_metered(
            &["budget.PublicItem", "budget.PublicItem"],
            ReferencedTypes::Include,
            &mut unbounded,
        )
        .expect("duplicate roots select the expected closure");
    let required = unbounded.nodes();
    assert!(required > 0);
    let selected_symbol = duplicate
        .selection
        .retained
        .keys()
        .next()
        .cloned()
        .expect("retained closure");

    let mut witness_meter = SelectionMeter::unbounded();
    let witness = duplicate
        .selection
        .reason_chain_metered(&selected_symbol, &mut witness_meter)
        .expect("finite witness query completes within the unbounded meter")
        .expect("finite predecessor witness");
    assert_ne!((witness).len(), 0);
    let witness_nodes = witness_meter.nodes();
    assert!(witness_nodes > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let exact_selection = projection
        .select_metered(
            &["budget.PublicItem", "budget.PublicItem"],
            ReferencedTypes::Include,
            &mut exact,
        )
        .expect("duplicate roots fit their measured exact budget");
    assert_eq!(exact.nodes(), required);
    assert_eq!(
        exact_selection.selection.retained,
        duplicate.selection.retained
    );

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let error = projection
        .select_metered(
            &["budget.PublicItem", "budget.PublicItem"],
            ReferencedTypes::Include,
            &mut below,
        )
        .unwrap_err();
    assert_native_limit(
        match error {
            SourceSelectionError::Resource(error)
            | SourceSelectionError::Kernel(super::SelectionError::Resource(error)) => error,
            other => panic!("closure crossed the boundary with {other:?}"),
        },
        ResourcePhase::Emission,
    );

    let tracker = BudgetTracker::new(budget(witness_nodes));
    let mut exact_witness = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    assert!(
        duplicate
            .selection
            .reason_chain_metered(&selected_symbol, &mut exact_witness)
            .expect("finite witness fits its measured exact budget")
            .is_some()
    );
    assert_eq!(exact_witness.nodes(), witness_nodes);

    let tracker = BudgetTracker::new(budget(witness_nodes - 1));
    let mut below_witness = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let error = duplicate
        .selection
        .reason_chain_metered(&selected_symbol, &mut below_witness)
        .unwrap_err();
    assert_native_limit(error, ResourcePhase::Emission);

    assert_eq!(
        projection.select_metered(
            &[],
            ReferencedTypes::Include,
            &mut SelectionMeter::unbounded()
        ),
        Err(SourceSelectionError::Kernel(super::SelectionError::NoRoots))
    );
}

#[test]
fn root_alias_scans_are_metered_and_stop_at_first_match() {
    const EXTRA_ALIASES: usize = 128;
    const ROOT_COUNT: usize = 64;

    let cfg = Config::default();
    let mut baseline_schema = schema();
    baseline_schema.modules[0]
        .functions
        .extend((0..ROOT_COUNT).map(|index| FunctionIr {
            name: format!("budget.probe_{index}"),
            kind: FunctionKindIr::Function,
            params: Vec::new(),
            return_type: String::new(),
            docstring: None,
        }));
    let mut many_aliases_schema = baseline_schema.clone();
    many_aliases_schema.modules[0]
        .imports
        .extend((0..EXTRA_ALIASES).map(|index| ImportIr {
            origin: "budget.make".to_owned(),
            target: format!("budget.Alias{index}"),
        }));

    let mut inventory_meter = SelectionMeter::unbounded();
    let baseline_inventory = run_inventory(&baseline_schema, &cfg, &mut inventory_meter)
        .expect("baseline declarations create an inventory");
    let baseline_modules = modules(&baseline_schema, &cfg);
    let mut inventory_meter = SelectionMeter::unbounded();
    let many_aliases_inventory = run_inventory(&many_aliases_schema, &cfg, &mut inventory_meter)
        .expect("alias declarations create an inventory");
    let many_aliases_modules = modules(&many_aliases_schema, &cfg);

    let mut projection_meter = SelectionMeter::unbounded();
    let baseline_projection = projection(
        &baseline_inventory,
        &baseline_modules,
        &cfg,
        &mut projection_meter,
    )
    .expect("baseline aliases project successfully");
    let mut projection_meter = SelectionMeter::unbounded();
    let many_aliases_projection = projection(
        &many_aliases_inventory,
        &many_aliases_modules,
        &cfg,
        &mut projection_meter,
    )
    .expect("many aliases project successfully");

    let root_names = (0..ROOT_COUNT)
        .map(|index| format!("budget.probe_{index}"))
        .collect::<Vec<_>>();
    let roots = root_names.iter().map(String::as_str).collect::<Vec<_>>();
    let mut baseline_meter = SelectionMeter::unbounded();
    let baseline = baseline_projection
        .select_metered(&roots, ReferencedTypes::Include, &mut baseline_meter)
        .expect("all baseline roots select successfully");
    let baseline_nodes = baseline_meter.nodes();
    let mut many_aliases_meter = SelectionMeter::unbounded();
    let many_aliases = many_aliases_projection
        .select_metered(&roots, ReferencedTypes::Include, &mut many_aliases_meter)
        .expect("all roots select successfully with aliases");
    assert!(
        many_aliases_meter.nodes() - baseline_nodes >= EXTRA_ALIASES * (ROOT_COUNT + 1),
        "metered delta must include each added alias inspection for every nonmatching root"
    );
    assert_eq!(many_aliases.selection.retained, baseline.selection.retained);

    // Leave enough room for the added declarations, but less than the many-roots alias scan.
    let maximum = baseline_nodes + EXTRA_ALIASES * ROOT_COUNT / 2;
    let tracker = BudgetTracker::new(budget(maximum));
    let mut limited = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let error = many_aliases_projection
        .select_metered(&roots, ReferencedTypes::Include, &mut limited)
        .unwrap_err();
    assert_native_limit(
        match error {
            SourceSelectionError::Resource(error)
            | SourceSelectionError::Kernel(super::SelectionError::Resource(error)) => error,
            other => panic!("root alias scan crossed the boundary with {other:?}"),
        },
        ResourcePhase::Emission,
    );
    assert!(limited.nodes() <= maximum);

    // The first alias points at this root. Later, distinct routes do not prefix it, so the
    // scan stops immediately and the selected closure stays unchanged.
    let mut baseline_alias_meter = SelectionMeter::unbounded();
    let baseline_alias = baseline_projection
        .select_metered(
            &["budget.PublicItem"],
            ReferencedTypes::Include,
            &mut baseline_alias_meter,
        )
        .expect("baseline public alias root selects successfully");
    let mut many_aliases_alias_meter = SelectionMeter::unbounded();
    let many_aliases_alias = many_aliases_projection
        .select_metered(
            &["budget.PublicItem"],
            ReferencedTypes::Include,
            &mut many_aliases_alias_meter,
        )
        .expect("public alias root selects successfully with many aliases");
    assert_eq!(
        many_aliases_alias.selection.retained,
        baseline_alias.selection.retained
    );
}

#[test]
fn deep_cycle_has_finite_witness_and_exact_closure_boundary() {
    const COUNT: usize = 4097;
    let mut nodes = vec![Node {
        symbol: "budget".to_owned(),
        enabled: true,
        edges: vec![Edge {
            kind: EdgeKind::ScopeMember,
            target: "budget.n0".to_owned(),
        }],
    }];
    for index in 0..COUNT {
        let symbol = format!("budget.n{index}");
        let target = if index == COUNT - 1 {
            String::from("budget.n0")
        } else {
            format!("budget.n{}", index + 1)
        };
        nodes.push(Node {
            symbol,
            enabled: true,
            edges: vec![
                Edge {
                    kind: EdgeKind::Owner,
                    target: String::from("budget"),
                },
                Edge {
                    kind: EdgeKind::TypeReference,
                    target,
                },
            ],
        });
    }

    let mut graph_meter = SelectionMeter::unbounded();
    let graph = Graph::new_metered(&mut nodes, &mut graph_meter)
        .expect("deep-cycle graph builds within the unbounded meter");
    let mut unbounded = SelectionMeter::unbounded();
    let selection = graph
        .select_metered(
            vec![String::from("budget.n0")],
            ReferencedTypes::Include,
            &mut unbounded,
        )
        .expect("deep-cycle root selects the full closure");
    let required = unbounded.nodes();
    assert!(required > COUNT);
    let mut witness_meter = SelectionMeter::unbounded();
    let witness = selection
        .reason_chain_metered(&format!("budget.n{}", COUNT - 1), &mut witness_meter)
        .expect("deep-cycle witness query succeeds")
        .expect("deep-cycle predecessor witness exists");
    assert_eq!(witness.len(), COUNT);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    graph
        .select_metered(
            vec![String::from("budget.n0")],
            ReferencedTypes::Include,
            &mut exact,
        )
        .expect("deep-cycle closure fits its measured exact budget");
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let error = graph
        .select_metered(
            vec![String::from("budget.n0")],
            ReferencedTypes::Include,
            &mut below,
        )
        .unwrap_err();
    assert_native_limit(
        match error {
            super::SelectionError::Resource(error) => error,
            other => panic!("closure crossed the boundary with {other:?}"),
        },
        ResourcePhase::Emission,
    );
}

#[test]
fn wide_alias_inventory_rejects_before_materializing_an_over_limit_copy() {
    let mut schema = schema();
    schema.modules[0]
        .imports
        .extend((0..4097).map(|index| ImportIr {
            origin: "budget.Item".to_owned(),
            target: format!("budget.Alias{index}"),
        }));
    let cfg = Config::default();
    let mut unbounded = SelectionMeter::unbounded();
    let expected = run_inventory(&schema, &cfg, &mut unbounded)
        .expect("wide alias fixture inventory builds without a limit");
    let required = unbounded.nodes();
    assert!(required > 4097);
    for maximum in [0, required - 1, required] {
        let tracker = BudgetTracker::new(budget(maximum));
        let mut meter = SelectionMeter::new(&tracker, ResourcePhase::Validation);
        let actual = run_inventory(&schema, &cfg, &mut meter);
        if maximum == required {
            assert_eq!(
                actual.expect("inventory fits the exact node limit"),
                expected
            );
        } else {
            assert_native_limit(actual.unwrap_err(), ResourcePhase::Validation);
            assert!(meter.nodes() <= maximum);
        }
    }
}
