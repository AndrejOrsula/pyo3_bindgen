use super::{
    Edge, EdgeKind, Graph, Node, ReferencedTypes,
    meter::{SelectionMeter, SelectionResourceError},
    source::{SourceInventory, SourceProjectionError, SourceSelectionError},
};
use crate::{
    Config, GenerationBudget, PyBindgenError,
    annotation::AnnotationFacts,
    resource::{BudgetTracker, ResourceKind, ResourceLimitExceeded, ResourcePhase},
    schema::{
        ClassIr, FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, ParameterIr,
        ParameterKindIr, SchemaIr,
    },
    schema_validation::validate_schema,
    syntax::{IrSchemaAnnotations, Module, Path},
};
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
        .unwrap()
}

fn run_inventory(
    schema: &SchemaIr,
    cfg: &Config,
    meter: &mut SelectionMeter<'_>,
) -> Result<SourceInventory, SelectionResourceError> {
    let validated = validate_schema(schema, cfg).unwrap();
    SourceInventory::from_validated_metered(validated, meter)
}

fn prepared() -> (Config, SourceInventory, Vec<Module>) {
    let cfg = Config::default();
    let schema = schema();
    let mut capture_meter = SelectionMeter::unbounded();
    let inventory = run_inventory(&schema, &cfg, &mut capture_meter).unwrap();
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
    run_inventory(&schema, &cfg, &mut unbounded).unwrap();
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    run_inventory(&schema, &cfg, &mut exact).unwrap();
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Validation);
    let error = run_inventory(&schema, &cfg, &mut below).unwrap_err();
    assert_native_limit(error, ResourcePhase::Validation);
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
        true,
    );
    selection.record_hierarchy(
        Path::from_py("budget.Item"),
        vec![Path::from_py("budget.Base")],
        vec![Path::from_py("budget.Base")],
        std::collections::BTreeMap::from([(String::from("run"), Path::from_py("budget.Item.run"))]),
    );

    let mut unbounded = SelectionMeter::unbounded();
    SourceInventory::from_live_metered(&modules, &facts, &mut unbounded)
        .unwrap()
        .expect("live inventory");
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Normalization);
    SourceInventory::from_live_metered(&modules, &facts, &mut exact)
        .unwrap()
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
    projection(&inventory, &modules, &cfg, &mut unbounded).unwrap();
    let required = unbounded.nodes();
    assert!(required > 0);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    projection(&inventory, &modules, &cfg, &mut exact).unwrap();
    assert_eq!(exact.nodes(), required);

    let tracker = BudgetTracker::new(budget(required - 1));
    let mut below = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    let error = match projection(&inventory, &modules, &cfg, &mut below) {
        Err(error) => error,
        Ok(_) => panic!("projection crossed the boundary without a resource error"),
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
    let projection = projection(&inventory, &modules, &cfg, &mut projection_meter).unwrap();

    let mut unbounded = SelectionMeter::unbounded();
    let duplicate = projection
        .select_metered(
            &["budget.PublicItem", "budget.PublicItem"],
            ReferencedTypes::Include,
            &mut unbounded,
        )
        .unwrap();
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
        .unwrap()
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
        .unwrap();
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
            SourceSelectionError::Resource(error) => error,
            SourceSelectionError::Kernel(super::SelectionError::Resource(error)) => error,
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
            .unwrap()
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
    let graph = Graph::new_metered(&mut nodes, &mut graph_meter).unwrap();
    let mut unbounded = SelectionMeter::unbounded();
    let selection = graph
        .select_metered(
            vec![String::from("budget.n0")],
            ReferencedTypes::Include,
            &mut unbounded,
        )
        .unwrap();
    let required = unbounded.nodes();
    assert!(required > COUNT);
    let mut witness_meter = SelectionMeter::unbounded();
    let witness = selection
        .reason_chain_metered(&format!("budget.n{}", COUNT - 1), &mut witness_meter)
        .unwrap()
        .unwrap();
    assert_eq!(witness.len(), COUNT);

    let tracker = BudgetTracker::new(budget(required));
    let mut exact = SelectionMeter::new(&tracker, ResourcePhase::Emission);
    graph
        .select_metered(
            vec![String::from("budget.n0")],
            ReferencedTypes::Include,
            &mut exact,
        )
        .unwrap();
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
    let expected = run_inventory(&schema, &cfg, &mut unbounded).unwrap();
    let required = unbounded.nodes();
    assert!(required > 4097);
    for maximum in [0, required - 1, required] {
        let tracker = BudgetTracker::new(budget(maximum));
        let mut meter = SelectionMeter::new(&tracker, ResourcePhase::Validation);
        let actual = run_inventory(&schema, &cfg, &mut meter);
        if maximum == required {
            assert_eq!(actual.unwrap(), expected);
        } else {
            assert_native_limit(actual.unwrap_err(), ResourcePhase::Validation);
            assert!(meter.nodes() <= maximum);
        }
    }
}
