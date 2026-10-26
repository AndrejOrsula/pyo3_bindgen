//! End-to-end live candidate proof.
//!
//! These consumers are generated from the real Python modules registered by `Codegen`. The
//! observer records both canonical candidate artifacts before adaptive selection; no candidate is
//! reconstructed from a capture or selected by a test double.

use super::*;
use crate::bounded_consumer::{self, OwnedTempDir};
use crate::emission::{EmittedBindings, candidate_observation};
use crate::{Codegen, Config, GenerationBudget, GenerationOptions, RustArtifact};
use pyo3::types::PyModule;
use std::ffi::CString;
use std::fs;
use std::process::Command;
use std::sync::Mutex;

const LIVE_CANDIDATES_SOURCE: &str =
    include_str!("../../tests/fixtures/selection/live_candidates.py");
const SMALL_CONSUMER: &str =
    include_str!("../../tests/fixtures/selection/live_candidates_small_consumer.rs");
const SHADOW_CONSUMER: &str =
    include_str!("../../tests/fixtures/selection/live_candidates_shadow_consumer.rs");
const BROAD_CONSUMER: &str =
    include_str!("../../tests/fixtures/selection/live_candidates_broad_consumer.rs");

static LIVE_CANDIDATE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
struct CandidateCase {
    name: &'static str,
    roots: &'static [&'static str],
    consumer: &'static str,
}

struct ConsumerRun<'a> {
    edition: &'a str,
    typed: bool,
    builders: bool,
    deduplicated: bool,
    label: &'a str,
}

const SMALL_ROOTS: &[&str] = &["live_candidates_pkg.b.B.bar"];
const SHADOW_ROOTS: &[&str] = &["live_candidates_pkg.a.A.foo", "live_candidates_pkg.b.B.bar"];
const BROAD_ROOTS: &[&str] = &[
    "live_candidates_pkg.a.A",
    "live_candidates_pkg.b.B",
    "live_candidates_pkg.b.C",
    "live_candidates_pkg.b.D",
    "live_candidates_pkg.b.E",
    "live_candidates_pkg.a.A.foo",
    "live_candidates_pkg.a.A.make_item",
    "live_candidates_pkg.a.A.class_item",
    "live_candidates_pkg.b.B.bar",
    "live_candidates_pkg.b.B.__call__",
    "live_candidates_pkg.b.B.class_item",
    "live_candidates_pkg.b.B.item_field",
    "live_candidates_pkg.b.B.value",
    "live_candidates_pkg.api.echo",
    "live_candidates_pkg.api.via_module",
    "live_candidates_pkg.api.optional",
    "live_candidates_pkg.b.B.inherited_00",
    "live_candidates_pkg.b.B.inherited_01",
    "live_candidates_pkg.b.B.inherited_02",
    "live_candidates_pkg.b.B.inherited_03",
    "live_candidates_pkg.b.B.inherited_04",
    "live_candidates_pkg.b.B.inherited_05",
    "live_candidates_pkg.b.B.inherited_06",
    "live_candidates_pkg.b.B.inherited_07",
    "live_candidates_pkg.b.B.inherited_08",
    "live_candidates_pkg.b.B.inherited_09",
    "live_candidates_pkg.b.B.inherited_10",
    "live_candidates_pkg.b.B.inherited_11",
    "live_candidates_pkg.b.B.inherited_12",
    "live_candidates_pkg.b.B.inherited_13",
    "live_candidates_pkg.b.B.inherited_14",
    "live_candidates_pkg.b.B.inherited_15",
    "live_candidates_pkg.b.B.inherited_16",
    "live_candidates_pkg.b.B.inherited_17",
    "live_candidates_pkg.b.B.inherited_18",
    "live_candidates_pkg.b.B.inherited_19",
    "live_candidates_pkg.b.B.inherited_20",
    "live_candidates_pkg.b.B.inherited_21",
    "live_candidates_pkg.b.B.inherited_22",
    "live_candidates_pkg.b.B.inherited_23",
];

const CASES: &[CandidateCase] = &[
    CandidateCase {
        name: "small-selection",
        roots: SMALL_ROOTS,
        consumer: SMALL_CONSUMER,
    },
    CandidateCase {
        name: "shadow-closure",
        roots: SHADOW_ROOTS,
        consumer: SHADOW_CONSUMER,
    },
    CandidateCase {
        name: "broad-selection",
        roots: BROAD_ROOTS,
        consumer: BROAD_CONSUMER,
    },
];

fn live_config(deduplicate: bool) -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: true,
        generate_provenance: false,
        generate_preludes: false,
        deduplicate_inherited_members: deduplicate,
        ..Config::default()
    }
}

fn install_fixture() {
    crate::live_operation::with_attached(
        crate::live_operation::LivePolicy::from_config(&Config::default()),
        |py| {
            let source =
                CString::new(LIVE_CANDIDATES_SOURCE).expect("live candidate fixture has no NUL");
            PyModule::from_code(
                py,
                source.as_c_str(),
                c"live_candidates_setup.py",
                c"live_candidates_setup",
            )?;
            Ok(())
        },
    )
    .expect("live candidate fixture must install");
}

fn register(
    roots: &[&str],
    referenced_types: ReferencedTypes,
    deduplicate: bool,
    builders: bool,
) -> crate::Result<Codegen> {
    install_fixture();
    Codegen::new(live_config(deduplicate))
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_live_selection(roots, referenced_types)?
        .module_names([
            "live_candidates_pkg.a",
            "live_candidates_pkg.b",
            "live_candidates_pkg.api",
        ])
}

fn generate(
    case: CandidateCase,
    referenced_types: ReferencedTypes,
    deduplicate: bool,
    builders: bool,
) -> crate::Result<EmittedBindings> {
    register(case.roots, referenced_types, deduplicate, builders)?.generate_selected_fixture()
}

fn register_with_budget(
    roots: &[&str],
    referenced_types: ReferencedTypes,
    deduplicate: bool,
    builders: bool,
    budget: GenerationBudget,
) -> crate::Result<Codegen> {
    install_fixture();
    Codegen::new(live_config(deduplicate))
        .with_budget(budget)
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_live_selection(roots, referenced_types)?
        .module_names([
            "live_candidates_pkg.a",
            "live_candidates_pkg.b",
            "live_candidates_pkg.api",
        ])
}

fn observed<'a>(
    observations: &'a [candidate_observation::CandidateObservation],
    model: &str,
) -> &'a candidate_observation::CandidateOutput {
    let mut matches = observations
        .iter()
        .filter(|observation| observation.model == model);
    let observation = matches.next().unwrap_or_else(|| {
        panic!(
            "candidate model {model:?} was not observed; got {:?}",
            observations
                .iter()
                .map(|observation| observation.model)
                .collect::<Vec<_>>()
        )
    });
    assert!(
        matches.next().is_none(),
        "candidate model {model:?} was observed twice"
    );
    observation
        .result
        .as_ref()
        .unwrap_or_else(|error| panic!("candidate model {model:?} failed: {error}"))
}

fn write_manifest(consumer: &OwnedTempDir, edition: &str) {
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            r#"[package]
name = "pyo3_bindgen_live_candidate_consumer"
version = "0.0.0"
edition = "{edition}"
rust-version = "1.85"
publish = false

[workspace]

[features]
typed = []
builders = []
deduplicated = []

[dependencies]
pyo3 = {{ version = "={}", default-features = false, features = ["auto-initialize"] }}
"#,
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .expect("consumer manifest must be writable");
}

fn run_consumer(
    consumer: &mut OwnedTempDir,
    artifact: &RustArtifact,
    setup: &str,
    program: &str,
    run: ConsumerRun<'_>,
) {
    fs::write(consumer.path().join("src/bindings.rs"), artifact.contents())
        .expect("generated bindings must be writable");
    fs::write(consumer.path().join("src/setup.py"), setup)
        .expect("consumer Python setup must be writable");
    fs::write(consumer.path().join("src/main.rs"), program)
        .expect("consumer Rust source must be writable");
    write_manifest(consumer, run.edition);

    let mut command = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    if run.typed {
        command.args(["--features", "typed"]);
    }
    if run.builders {
        command.args(["--features", "builders"]);
    }
    if run.deduplicated {
        command.args(["--features", "deduplicated"]);
    }
    let output = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("{}: consumer command failed: {error}", run.label));
    assert!(
        output.status.success(),
        "{}: consumer failed\nstdout:\n{}\nstderr:\n{}",
        run.label,
        output.stdout,
        output.stderr
    );
}

fn assert_selected_matches_winner(
    emitted: &EmittedBindings,
    observations: &[candidate_observation::CandidateObservation],
    expected_model: &str,
) {
    let winner = observed(observations, expected_model);
    assert_eq!(emitted.selected_model, expected_model);
    assert_eq!(emitted.artifact.len(), winner.artifact.len());
    assert_eq!(emitted.artifact.contents(), winner.artifact.contents());
    assert_eq!(emitted.selection, winner.selection);
    assert_eq!(
        serde_json::to_value(&emitted.generated.report).expect("selected report serializes"),
        serde_json::to_value(&winner.report).expect("winner report serializes"),
    );
}

fn assert_shadow_closure(candidate: &candidate_observation::CandidateOutput, retained: bool) {
    let selection = candidate
        .selection
        .as_ref()
        .expect("live candidate must retain its source selection");
    let shadow = "live_candidates_pkg.b.B.foo";
    assert!(
        !SHADOW_ROOTS.contains(&shadow),
        "shadow witness must not root the overriding member"
    );
    assert_eq!(
        selection.selection.retained.contains_key(shadow),
        retained,
        "B.foo retained state must follow the candidate shadow closure"
    );
    if retained {
        assert!(
            selection.selection.causes.iter().any(|(visit, cause)| {
                visit.symbol == shadow
                    && matches!(
                        cause,
                        Cause::Dependency {
                            kind: EdgeKind::Shadow,
                            ..
                        }
                    )
            }),
            "B.foo must be retained through a mandatory shadow edge"
        );
    }
}

#[test]
fn live_hierarchy_is_default_and_flat_remains_an_explicit_opt_out() {
    let _test_lock = LIVE_CANDIDATE_TEST_LOCK
        .lock()
        .expect("live candidate tests must serialize fixture installation");
    let mut consumer = OwnedTempDir::allocate("selection-live-candidates")
        .expect("consumer directory must be allocated exclusively");
    fs::create_dir(consumer.path().join("src")).expect("consumer source directory must exist");

    for case in CASES {
        for referenced_types in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            for builders in [false, true] {
                let (adaptive_result, observations) = candidate_observation::observe(|| {
                    generate(*case, referenced_types, true, builders)
                });
                let adaptive = adaptive_result.unwrap_or_else(|error| {
                    panic!(
                        "{} default generation failed for {referenced_types:?}, builders={builders}: {error}",
                        case.name
                    )
                });
                let deduplicated = observed(&observations, "deduplicated");
                assert_eq!(
                    observations.len(),
                    1,
                    "default live generation should emit only the required hierarchy"
                );
                if case.name == "shadow-closure" {
                    assert_shadow_closure(deduplicated, true);
                }
                assert_selected_matches_winner(&adaptive, &observations, "deduplicated");
                assert_eq!(adaptive.canonical_renders, 1);
                assert_eq!(adaptive.module_tree_clones, 0);
                semantic_tests::assert_manifest_artifact(&adaptive);
                let semantic = adaptive
                    .semantic
                    .as_ref()
                    .expect("adaptive selection returns a semantic manifest");
                assert_eq!(semantic.selected_model, "deduplicated");
                let has_supertrait_contract = semantic.interfaces.iter().any(|item| {
                    item.kind == "trait"
                        && item.path.ends_with("Methods")
                        && !item.supertraits.is_empty()
                });
                assert!(
                    has_supertrait_contract,
                    "generated interfaces omitted the inherited methods contract for the shadowed class"
                );
                let wrapper = semantic
                    .wrappers
                    .iter()
                    .find(|wrapper| wrapper.python_path == "live_candidates_pkg.b.B")
                    .expect("shadowed class is present in the semantic hierarchy");
                assert!(
                    wrapper
                        .direct_bases
                        .iter()
                        .any(|base| base == "live_candidates_pkg.a.A"),
                    "expected live_candidates_pkg.b.B to inherit live_candidates_pkg.a.A; found {:?}",
                    wrapper.direct_bases
                );
                assert_eq!(wrapper.hierarchy_complete, Some(true));

                let explicit_flat = generate(*case, referenced_types, false, builders)
                    .unwrap_or_else(|error| {
                        panic!(
                            "{} explicit flat generation failed for {referenced_types:?}, builders={builders}: {error}",
                            case.name
                        )
                    });
                assert_eq!(explicit_flat.selected_model, "flat");
                assert_eq!(explicit_flat.canonical_renders, 1);
                assert_eq!(explicit_flat.module_tree_clones, 0);
                semantic_tests::assert_manifest_artifact(&explicit_flat);

                for edition in ["2021", "2024"] {
                    let label = format!(
                        "{} deduplicated {referenced_types:?} builders={builders} edition={edition}",
                        case.name
                    );
                    run_consumer(
                        &mut consumer,
                        &deduplicated.artifact,
                        LIVE_CANDIDATES_SOURCE,
                        case.consumer,
                        ConsumerRun {
                            edition,
                            typed: referenced_types == ReferencedTypes::Include,
                            builders,
                            deduplicated: true,
                            label: &label,
                        },
                    );

                    let label = format!(
                        "{} explicit-flat {referenced_types:?} builders={builders} edition={edition}",
                        case.name
                    );
                    run_consumer(
                        &mut consumer,
                        &explicit_flat.artifact,
                        LIVE_CANDIDATES_SOURCE,
                        case.consumer,
                        ConsumerRun {
                            edition,
                            typed: referenced_types == ReferencedTypes::Include,
                            builders,
                            deduplicated: false,
                            label: &label,
                        },
                    );
                }
            }
        }
    }
}

#[test]
fn live_analysis_and_output_budget_keep_the_hierarchy_context() {
    let _test_lock = LIVE_CANDIDATE_TEST_LOCK
        .lock()
        .expect("live candidate tests must serialize fixture installation");
    let broad_case = CASES
        .iter()
        .copied()
        .find(|case| case.name == "broad-selection")
        .expect("broad candidate case must be registered");

    let (adaptive_result, observations) = candidate_observation::observe(|| {
        generate(broad_case, ReferencedTypes::Include, true, true)
    });
    let adaptive = adaptive_result.expect("broad candidate baseline must generate");
    let deduplicated = observed(&observations, "deduplicated");
    assert_eq!(observations.len(), 1);
    assert_eq!(adaptive.selected_model, "deduplicated");
    assert_eq!(adaptive.canonical_renders, 1);
    assert_eq!(adaptive.module_tree_clones, 0);

    let analyzed = register(broad_case.roots, ReferencedTypes::Include, true, true)
        .expect("analysis registration must succeed")
        .generate_artifact_with_analysis()
        .expect("selected analysis finalizer must succeed");
    assert_eq!(
        analyzed.analysis().selected_model(),
        adaptive.selected_model,
        "analysis must consume the same selected request"
    );
    assert_eq!(
        analyzed.generated().artifact.contents(),
        adaptive.artifact.contents(),
        "analysis finalizer must retain the adaptive winner bytes"
    );
    assert_eq!(
        analyzed.generated().work.canonical_renders,
        1,
        "analysis must render the required hierarchy once"
    );
    assert_eq!(analyzed.generated().work.module_tree_clones, 0);
    assert_eq!(
        analyzed.generated().report.operation_id.as_deref(),
        Some(analyzed.analysis().operation_id()),
        "report and analysis must share the selected operation identity"
    );
    let mut analyzed_report = analyzed.generated().report.clone();
    analyzed_report
        .operation_id
        .clone_from(&adaptive.generated.report.operation_id);
    assert_eq!(
        serde_json::to_value(analyzed_report).expect("analysis report serializes"),
        serde_json::to_value(&adaptive.generated.report).expect("adaptive report serializes"),
        "ordinary analysis finalization must preserve winner report diagnostics"
    );
    let acquired_modules = analyzed
        .generated()
        .report
        .modules
        .iter()
        .map(|module| module.name.as_str())
        .collect::<Vec<_>>();
    for module in [
        "live_candidates_pkg.a",
        "live_candidates_pkg.b",
        "live_candidates_pkg.api",
    ] {
        assert!(
            acquired_modules.contains(&module),
            "selected report lost acquired module diagnostics for {module}: {acquired_modules:?}"
        );
    }

    let bounded = register_with_budget(
        broad_case.roots,
        ReferencedTypes::Include,
        true,
        true,
        GenerationBudget {
            max_output_bytes: deduplicated.artifact.len(),
            ..GenerationBudget::default()
        },
    )
    .expect("bounded registration must succeed");
    let (bounded_result, bounded_observations) =
        candidate_observation::observe(|| bounded.generate_selected_fixture());
    let bounded = bounded_result.expect("one candidate fitting the output budget must survive");
    let bounded_deduplicated = bounded_observations
        .iter()
        .find(|observation| observation.model == "deduplicated")
        .expect("bounded deduplicated candidate must be observed");
    assert_eq!(bounded_observations.len(), 1);
    let bounded_output = bounded_deduplicated
        .result
        .as_ref()
        .expect("exact output budget must admit the deduplicated candidate");
    assert_eq!(bounded_output.artifact.len(), deduplicated.artifact.len());
    assert_eq!(bounded.selected_model, "deduplicated");
    assert_eq!(
        bounded.artifact.contents(),
        deduplicated.artifact.contents()
    );

    let too_small = register_with_budget(
        broad_case.roots,
        ReferencedTypes::Include,
        true,
        true,
        GenerationBudget {
            max_output_bytes: deduplicated.artifact.len() - 1,
            ..GenerationBudget::default()
        },
    )
    .expect("under-budget registration must succeed");
    let (too_small_result, too_small_observations) =
        candidate_observation::observe(|| too_small.generate_selected_fixture());
    assert!(
        too_small_result.is_err(),
        "one byte below output size must fail"
    );
    assert_eq!(too_small_observations.len(), 1);
    assert!(
        too_small_observations[0].result.is_err(),
        "candidate observer must record the over-budget generation failure"
    );
}
