//! Independent external-IR proof for canonical type observations through real emission.

use super::{EmissionPolicy, PlanEmission, TokenStreamMetadata, generation};
use crate::bounded_consumer;
use crate::external_ir::ExternalIrState;
use crate::normalized::{self, AcquisitionFacts, NormalizationInput, NormalizedPlan};
use crate::resource::BudgetTracker;
use crate::syntax::common::function_definition::{MemberLocation, SignatureResult};
use crate::typing::into_rs::{ReferenceTarget, Resolution};
use pyo3::ffi::Py_IsInitialized;
use std::collections::BTreeSet;
use std::process::Command;
use std::{env, fs};

fn fixture() -> crate::SchemaIr {
    serde_json::from_str(include_str!(
        "../../tests/fixtures/selection/references.json"
    ))
    .expect("reference selection fixture must be valid schema IR")
}

fn generate() -> PlanEmission {
    let cfg = crate::Config {
        generate_dependencies: false,
        generate_preludes: false,
        ..crate::Config::default()
    };
    let finish = ExternalIrState::register(None, fixture())
        .finish(&cfg)
        .expect("reference fixture external IR must finish registration");
    assert_eq!(finish.validation_lowering_passes, 1);
    let candidates = normalized::normalize(
        NormalizationInput {
            acquisition: AcquisitionFacts::external_ir(vec!["reference_fixture".into()], None)
                .with_annotations(finish.annotations),
            config: cfg,
            modules: finish.modules,
            dependency_diagnostics: vec![],
            live_parents: vec![],
        },
        &BudgetTracker::new(crate::GenerationBudget::default()),
    )
    .expect("reference fixture must normalize successfully");
    let candidate = &candidates;
    let plan = NormalizedPlan::build(candidate.graph(), candidate.config(), None)
        .expect("reference fixture plan must build");
    let aliases = plan
        .all_types()
        .iter()
        .filter(|binding| binding.python_path.to_py().starts_with("pkg.exports."))
        .map(|binding| (binding.python_path.to_py(), binding.definition.to_py()))
        .collect::<BTreeSet<_>>();
    assert!(aliases.contains(&("pkg.exports.PublicItem".into(), "pkg.a.Item".into())));
    assert!(aliases.contains(&("pkg.exports.public.Item".into(), "pkg.a.Item".into())));
    generation::emit_plan(
        &plan,
        &EmissionPolicy::new(TokenStreamMetadata::Included)
            .with_operation_id("op:reference_fixture"),
    )
    .expect("reference fixture must emit successfully")
}

fn local_reference(resolution: &Resolution) -> (String, String) {
    let reference = resolution
        .reference
        .as_ref()
        .expect("named resolution must contain reference facts");
    let ReferenceTarget::Local(definition) = &reference.target else {
        panic!("expected local reference: {reference:?}");
    };
    (
        definition.to_py(),
        reference
            .scope
            .as_ref()
            .expect("local reference must retain its declaring scope")
            .to_py(),
    )
}

#[test]
fn selection_observations_use_real_aliases_and_inherited_annotation_scopes() {
    let emitted = generate();
    let mut seen = BTreeSet::new();
    for module in &emitted.decisions.modules {
        for observed in &module.signatures {
            // Legacy signature observations retain the declaring member for an
            // inherited forwarder. Its concrete destination is in locations.
            let member = if observed.locations.iter().any(|location| {
                matches!(location, MemberLocation::Inherent { class, delegate: Some(_) } if class == "D")
            }) {
                assert_eq!(observed.bound_member.to_py(), "pkg.a.A.foo");
                "pkg.b.D.foo".to_owned()
            } else {
                observed.bound_member.to_py()
            };
            let expected = match member.as_str() {
                "pkg.a.A.foo" | "pkg.b.D.foo" => ("pkg.a.Item", "pkg.a"),
                "pkg.b.B.bar" | "pkg.b.C.foo" => ("pkg.b.Item", "pkg.b"),
                "pkg.exports.echo" | "pkg.exports.via_module" => ("pkg.a.Item", "pkg.exports"),
                _ => continue,
            };
            assert_eq!(observed.signature.parameters.len(), 1);
            let parameter = &observed.signature.parameters[0].1.decision.resolution;
            let SignatureResult::Lowered(result) = &observed.signature.result else {
                panic!("expected typed result for {member}");
            };
            for resolution in [parameter, &result.decision.resolution] {
                assert_eq!(
                    local_reference(resolution),
                    (expected.0.into(), expected.1.into()),
                    "reference for {member}"
                );
                let export = resolution
                    .reference
                    .as_ref()
                    .expect("observed resolution must retain its reference")
                    .via_export
                    .as_ref()
                    .map(|path| path.to_py());
                assert_eq!(
                    export.as_deref(),
                    match member.as_str() {
                        "pkg.exports.echo" => Some("pkg.exports.PublicItem"),
                        "pkg.exports.via_module" => Some("pkg.exports.public"),
                        _ => None,
                    },
                    "Rust alias dependency for {member}"
                );
            }
            seen.insert(member);
        }
    }
    assert_eq!(
        seen,
        [
            "pkg.a.A.foo",
            "pkg.b.B.bar",
            "pkg.b.C.foo",
            "pkg.b.D.foo",
            "pkg.exports.echo",
            "pkg.exports.via_module"
        ]
        .map(str::to_owned)
        .into_iter()
        .collect()
    );
}

#[test]
fn selection_observation_consumers_run_without_initializing_generation_python() {
    const CHILD: &str = "PYO3_BINDGEN_REFERENCE_CONSUMER_CHILD";
    if env::var_os(CHILD).is_none() {
        let mut directory = bounded_consumer::OwnedTempDir::allocate("reference_child")
            .expect("reference child temp directory must be allocated");
        let mut command =
            Command::new(env::current_exe().expect("current test executable must be available"));
        command.args([
            "--exact",
            "emission::reference_tests::selection_observation_consumers_run_without_initializing_generation_python",
            "--nocapture",
        ]).env(CHILD, "1");
        let output = directory
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .expect("reference child process must complete within its timeout");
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
    let emitted = generate();
    let artifact = crate::RustArtifact::from_tokens(emitted.generated.tokens)
        .expect("reference consumer artifact must be created");
    // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("reference_consumer")
        .expect("reference consumer temp directory must be allocated");
    fs::create_dir(consumer.path().join("src"))
        .expect("reference consumer source directory must be created");
    fs::write(consumer.path().join("src/bindings.rs"), artifact.as_ref())
        .expect("generated reference bindings must be written");
    fs::write(
        consumer.path().join("src/main.rs"),
        include_str!("../../tests/fixtures/selection/reference_consumer.rs"),
    )
    .expect("reference consumer main fixture must be written");
    fs::write(
        consumer.path().join("src/setup.py"),
        include_str!("../../tests/fixtures/selection/references.py"),
    )
    .expect("reference consumer Python fixture must be written");
    for edition in ["2021", "2024"] {
        fs::write(consumer.path().join("Cargo.toml"), format!(
            "[package]\nname = \"reference_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={}\", features = [\"auto-initialize\"] }}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION"),
        )).expect("reference consumer manifest must be written");
        let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .expect("reference consumer must run within its timeout");
        assert!(
            output.status.success(),
            "edition {edition}: {}\n{}",
            output.stdout,
            output.stderr
        );
    }
    // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
}
