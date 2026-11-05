//! Selected fixpoint render work and its unchanged ordered budget interactions.

use super::{ReferencedTypes, SelectionOptions};
use crate::resource::meter_trace;
use crate::{Codegen, Config, GenerationBudget, GenerationOptions, SchemaIr};
use std::collections::BTreeSet;
use std::fmt::Write as _;

const CHAIN: &str = include_str!("../../tests/fixtures/selection/chain.json");
const RETENTION: &str = include_str!("../../tests/fixtures/selection/retention.json");
const REFERENCES: &str = include_str!("../../tests/fixtures/selection/references.json");
const LITERAL_HELPERS: &str = include_str!("../../tests/fixtures/selection/literal_helpers.json");

const RETENTION_ROOTS: &[&str] = &[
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
const REFERENCE_ROOTS: &[&str] = &[
    "pkg.b.D.foo",
    "pkg.b.B.bar",
    "pkg.exports.echo",
    "pkg.exports.via_module",
];
const LITERAL_HELPER_ROOTS: &[&str] = &[
    "literal_helpers.choose",
    "literal_helpers.Box.value",
    "literal_helpers.Kind.next",
];

#[derive(Clone)]
struct Case {
    name: &'static str,
    schema: &'static str,
    roots: &'static [&'static str],
    referenced: ReferencedTypes,
    options: GenerationOptions,
    no_forwarders: bool,
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (name, schema, roots) in [
        ("chain", CHAIN, &["chain.Base.foo"][..]),
        ("retention", RETENTION, RETENTION_ROOTS),
        ("references", REFERENCES, REFERENCE_ROOTS),
    ] {
        for referenced in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            for (variant, options, no_forwarders) in [
                ("plain", GenerationOptions::new(), false),
                (
                    "builders",
                    GenerationOptions::new().with_call_builders(true),
                    false,
                ),
                (
                    "families",
                    GenerationOptions::new()
                        .with_call_builders(true)
                        .with_literal_unions(true)
                        .with_overloads(true),
                    false,
                ),
                (
                    "async",
                    GenerationOptions::new().with_async_adapters(true),
                    false,
                ),
                ("no_forwarders", GenerationOptions::new(), true),
            ] {
                let leaked: &'static str =
                    Box::leak(format!("{name}-{referenced:?}-{variant}").into_boxed_str());
                cases.push(Case {
                    name: leaked,
                    schema,
                    roots,
                    referenced,
                    options,
                    no_forwarders,
                });
            }
        }
    }
    cases.push(Case {
        name: "literal-helpers",
        schema: LITERAL_HELPERS,
        roots: LITERAL_HELPER_ROOTS,
        referenced: ReferencedTypes::Include,
        options: GenerationOptions::new().with_literal_unions(true),
        no_forwarders: false,
    });
    cases
}

/// Deterministic generation outcome: artifact, manifest, and report, or the exact error.
fn run(case: &Case, budget: GenerationBudget) -> (String, Vec<String>) {
    meter_trace::capture(|| {
        let schema: SchemaIr = serde_json::from_str(case.schema).unwrap();
        let cfg = Config {
            generate_inherent_forwarders: !case.no_forwarders,
            ..Config::default()
        };
        let result = Codegen::new(cfg)
            .with_budget(budget)
            .with_generation_options(case.options.clone())
            .with_selection(
                SelectionOptions::new(case.roots.iter().copied())
                    .with_referenced_types(case.referenced),
            )
            .and_then(|codegen| codegen.modules_from_ir(schema))
            .and_then(Codegen::generate_artifact_with_selection);
        match result {
            Ok(output) => format!(
                "ok\n{}\n{}\n{:?}",
                output.generated().artifact.contents(),
                output.manifest_artifact().contents(),
                output.generated().report,
            ),
            Err(error) => format!("err {error:?}"),
        }
    })
}

fn model_node_limits(trace: &[String]) -> BTreeSet<usize> {
    let mut limits = BTreeSet::from([0]);
    for event in trace {
        let Some(observed) = event.strip_prefix("budget.check ModelNodes ") else {
            continue;
        };
        let observed: usize = observed.rsplit(' ').next().unwrap().parse().unwrap();
        limits.insert(observed.saturating_sub(1));
        limits.insert(observed);
    }
    limits
}

/// Which failing prefixes a transcript replays.
#[derive(Clone, Copy)]
struct Sweep {
    exhaustive: bool,
    /// Points kept at each end of a long sweep.
    edge: usize,
    /// Interior stride; `None` keeps about sixteen interior points.
    stride: Option<usize>,
}

/// The recorded evidence sweep: every prefix, or both ends plus every 17th point.
const RECORDED: Sweep = Sweep {
    exhaustive: false,
    edge: 64,
    stride: Some(17),
};

/// Keep every point of a short sweep; sample long sweeps at both ends and a stride.
fn sampled<T: Copy>(points: impl IntoIterator<Item = T>, sweep: Sweep) -> Vec<T> {
    let points = points.into_iter().collect::<Vec<_>>();
    if sweep.exhaustive || points.len() <= 4 * sweep.edge {
        return points;
    }
    let last = points.len() - 1;
    let stride = sweep.stride.unwrap_or_else(|| points.len().div_ceil(16));
    points
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            *index < sweep.edge || last - *index < sweep.edge || index % stride == 0
        })
        .map(|(_, point)| *point)
        .collect()
}

/// Outcomes across failing model-node prefixes and injected checkpoint failures.
fn transcript(case: &Case, sweep: Sweep) -> String {
    let (outcome, trace) = run(case, GenerationBudget::default());
    let mut transcript = format!("{outcome}\n--- trace\n{}\n", trace.join("\n"));
    for limit in sampled(model_node_limits(&trace), sweep) {
        let (outcome, _) = run(
            case,
            GenerationBudget {
                max_model_nodes: limit,
                ..GenerationBudget::default()
            },
        );
        writeln!(transcript, "--- nodes {limit}\n{outcome}").unwrap();
    }
    let walls = trace
        .iter()
        .filter(|event| event.starts_with("budget.wall "))
        .count();
    let rss = trace
        .iter()
        .filter(|event| event.starts_with("budget.rss "))
        .count();
    for ordinal in sampled(1..=walls, sweep) {
        meter_trace::inject_wall_failure(Some(ordinal));
        let (outcome, injected) = run(case, GenerationBudget::default());
        meter_trace::inject_wall_failure(None);
        writeln!(
            transcript,
            "--- wall {ordinal}\n{outcome}\n{}",
            injected.len()
        )
        .unwrap();
    }
    for ordinal in sampled(1..=rss, sweep) {
        meter_trace::inject_rss_unavailable(Some(ordinal));
        let (outcome, injected) = run(case, GenerationBudget::default());
        meter_trace::inject_rss_unavailable(None);
        writeln!(
            transcript,
            "--- rss {ordinal}\n{outcome}\n{}",
            injected.len()
        )
        .unwrap();
    }
    transcript
}

/// The shadow chain needs four fixpoint rounds; each retained class renders once.
#[test]
fn chain_fixpoint_renders_each_retained_class_once() {
    let case = cases().swap_remove(0);
    assert_eq!(case.name, "chain-Include-plain");
    crate::emission::SELECTED_ROUNDS.with(|rounds| rounds.set(0));
    crate::syntax::class::CLASS_RENDERS.with(|renders| renders.set(0));
    let (outcome, _) = run(&case, GenerationBudget::default());
    assert!(outcome.starts_with("ok\n"), "{outcome}");
    for class in ["Base", "C1", "C2", "C3"] {
        assert!(outcome.contains(&format!("pub struct {class} ")), "{class}");
    }
    let rounds = crate::emission::SELECTED_ROUNDS.with(std::cell::Cell::get);
    let renders = crate::syntax::class::CLASS_RENDERS.with(std::cell::Cell::get);
    assert_eq!(
        (rounds, renders),
        (4, 4),
        "rounds and retained class renders"
    );
}

/// A selected literal-union callable retains its helper when its return type
/// expands the closure in a later selection round.
#[test]
fn literal_union_helper_survives_later_selection_round() {
    let case = cases()
        .into_iter()
        .find(|case| case.name == "literal-helpers")
        .unwrap();
    crate::emission::SELECTED_ROUNDS.with(|rounds| rounds.set(0));
    let (outcome, _) = run(&case, GenerationBudget::default());
    assert!(outcome.starts_with("ok\n"), "{outcome}");
    assert!(outcome.contains("pub struct Kind "), "{outcome}");
    assert_eq!(
        outcome.matches("pub enum Pyo3BindgenLiteralUnion").count(),
        1,
        "expected one complete literal helper definition: {outcome}"
    );
    assert!(outcome.contains("FromPyObject"), "{outcome}");
    assert!(outcome.contains("IntoPyObject"), "{outcome}");
    let rounds = crate::emission::SELECTED_ROUNDS.with(std::cell::Cell::get);
    assert!(
        rounds >= 2,
        "fixture must exercise multiple rounds; got {rounds}"
    );
}

/// A helper-bearing function or property is lowered again on each round, but only its
/// first lowering is charged: later rounds are cache hits, exactly as they are when the
/// same members carry no helper. The fixture runs three rounds, so charging refreshes
/// instead of first lowerings would change the count. Member charges are one unit; the
/// helper definition itself is charged `1 + variants` and is excluded.
#[test]
fn literal_union_refresh_keeps_cache_hit_metering() {
    let enabled = cases()
        .into_iter()
        .find(|case| case.name == "literal-helpers")
        .unwrap();
    let disabled = Case {
        options: GenerationOptions::new(),
        ..enabled
    };
    let charges = |case: &Case| {
        crate::emission::SELECTED_ROUNDS.with(|rounds| rounds.set(0));
        let (outcome, trace) = run(case, GenerationBudget::default());
        assert!(outcome.starts_with("ok\n"), "{outcome}");
        let rounds = crate::emission::SELECTED_ROUNDS.with(std::cell::Cell::get);
        assert!(rounds >= 3, "fixture must run three rounds; got {rounds}");
        trace
            .iter()
            .filter(|event| *event == "accounting.charge 1")
            .count()
    };
    let enabled_charges = charges(&enabled);
    assert!(enabled_charges > 0);
    assert_eq!(enabled_charges, charges(&disabled));
}

/// Reusing an unchanged class render changes no outcome and no budget interaction:
/// artifacts, manifests, reports, errors, and the ordered charges, visits, and
/// checkpoints of both meters are identical with reuse disabled.
#[test]
fn class_render_reuse_preserves_outcomes_and_budget_interactions() {
    let sweep = Sweep {
        exhaustive: false,
        edge: 4,
        stride: None,
    };
    let mut reused = 0;
    for case in cases() {
        crate::syntax::class::CLASS_RENDERS.with(|renders| renders.set(0));
        let memoized = transcript(&case, sweep);
        let memoized_renders = crate::syntax::class::CLASS_RENDERS.with(std::cell::Cell::get);
        crate::syntax::selected::CLASS_RENDER_MEMO.with(|memo| memo.set(false));
        crate::syntax::class::CLASS_RENDERS.with(|renders| renders.set(0));
        let rendered = transcript(&case, sweep);
        let all_renders = crate::syntax::class::CLASS_RENDERS.with(std::cell::Cell::get);
        crate::syntax::selected::CLASS_RENDER_MEMO.with(|memo| memo.set(true));
        assert!(
            memoized.contains("\nbudget.check ModelNodes Emission "),
            "{}",
            case.name
        );
        assert!(memoized.contains("\n--- nodes "), "{}", case.name);
        assert!(memoized == rendered, "{} transcripts differ", case.name);
        assert!(memoized_renders <= all_renders, "{}", case.name);
        reused += all_renders - memoized_renders;
    }
    assert!(reused > 0, "no class render was reused");
}

/// Write every case transcript into `PYO3_BINDGEN_SEL4_TRACE_DIR`.
#[test]
#[ignore = "records evidence transcripts into PYO3_BINDGEN_SEL4_TRACE_DIR"]
fn selected_budget_transcripts_can_be_recorded() {
    let directory = std::env::var_os("PYO3_BINDGEN_SEL4_TRACE_DIR")
        .expect("PYO3_BINDGEN_SEL4_TRACE_DIR names the transcript directory");
    for case in cases() {
        let sweep = Sweep {
            exhaustive: case.name.starts_with("chain-"),
            ..RECORDED
        };
        std::fs::write(
            std::path::Path::new(&directory).join(format!("{}.txt", case.name)),
            transcript(&case, sweep),
        )
        .unwrap();
    }
}
