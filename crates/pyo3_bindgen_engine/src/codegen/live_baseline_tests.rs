use super::*;
use crate::{
    annotation::{AnnotationForm, AnnotationObservation, AnnotationOutcome, PropertyTypeOrigin},
    bounded_consumer,
};
use pyo3::types::PyAnyMethods;
use std::{ffi::CString, fs, process::Command, sync::Mutex};

const INHERITED_SCOPE: &str =
    include_str!("../../tests/fixtures/selection/live_inherited_scope.py");
const INHERITED_SCOPE_CONSUMER: &str =
    include_str!("../../tests/fixtures/selection/live_inherited_scope_consumer.rs");
const MIXED_OWNER_PROPERTY: &str =
    include_str!("../../tests/fixtures/selection/live_mixed_owner_property.py");

static INHERITED_SCOPE_TEST_LOCK: Mutex<()> = Mutex::new(());

fn live_config(deduplicate: bool) -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: true,
        generate_provenance: false,
        deduplicate_inherited_members: deduplicate,
        ..Config::default()
    }
}

fn execute_fixture(source: &str, module_name: &str) {
    crate::live_operation::with_attached(
        crate::live_operation::LivePolicy::from_config(&Config::default()),
        |py| {
            let source = CString::new(source).expect("fixture source has no NUL");
            let module_name = CString::new(module_name).expect("fixture name has no NUL");
            pyo3::types::PyModule::from_code(
                py,
                source.as_c_str(),
                module_name.as_c_str(),
                module_name.as_c_str(),
            )?;
            Ok(())
        },
    )
    .expect("live baseline fixture must install");
}

fn reset_owner_reads() {
    crate::live_operation::with_attached(
        crate::live_operation::LivePolicy::from_config(&Config::default()),
        |py| {
            py.import("live_baseline_pkg")?
                .call_method0("reset_owner_reads")?;
            Ok(())
        },
    )
    .expect("live baseline fixture must reset its owner counter");
}

fn owner_read_count() -> usize {
    crate::live_operation::with_attached(
        crate::live_operation::LivePolicy::from_config(&Config::default()),
        |py| {
            Ok(py
                .import("live_baseline_pkg")?
                .getattr("owner_reads")?
                .len()?)
        },
    )
    .expect("live baseline fixture owner counter must be readable")
}

fn register_inherited_scope(config: Config, with_analysis: bool) -> Codegen {
    execute_fixture(INHERITED_SCOPE, "live_inherited_scope_setup");
    reset_owner_reads();
    let codegen = Codegen::new(config);
    let codegen = if with_analysis {
        codegen
            .with_analysis()
            .expect("analysis activation must precede live registration")
    } else {
        codegen
    };
    codegen
        .module_names(["live_baseline_pkg.a", "live_baseline_pkg.b"])
        .expect("inherited-scope modules must register")
}

fn run_inherited_scope_consumer(artifact: &crate::RustArtifact, flat_dispatch: bool) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate(if flat_dispatch {
        "selection-live-flat-baseline"
    } else {
        "selection-live-adaptive-baseline"
    })
    .expect("consumer directory must be allocated exclusively");
    let source = consumer.path().join("src");
    fs::create_dir(&source).expect("consumer source directory must be created");
    fs::write(source.join("bindings.rs"), artifact.contents())
        .expect("generated bindings must be written");
    fs::write(source.join("setup.py"), INHERITED_SCOPE)
        .expect("Python setup fixture must be written");
    fs::write(source.join("main.rs"), INHERITED_SCOPE_CONSUMER)
        .expect("consumer source must be written");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            r#"[package]
name = "pyo3_bindgen_selection_live_baseline_consumer"
version = "0.0.0"
edition = "2024"
rust-version = "1.85"
publish = false

[workspace]

[features]
flat = []

[dependencies]
pyo3 = {{ version = "={}", default-features = false, features = ["auto-initialize"] }}
"#,
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .expect("consumer manifest must be written");

    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    if flat_dispatch {
        command.args(["--features", "flat"]);
    }
    let output = consumer
        .run(&mut command, bounded_consumer::CARGO_COMMAND_TIMEOUT)
        .unwrap_or_else(|error| panic!("live baseline consumer did not complete: {error}"));
    assert!(
        output.status.success(),
        "live baseline consumer failed: {}\n{}",
        output.stdout,
        output.stderr
    );
}

#[test]
fn live_flat_and_adaptive_baselines_keep_owner_scope_and_bound_dispatch() {
    let _test_lock = INHERITED_SCOPE_TEST_LOCK
        .lock()
        .expect("inherited-scope tests must serialize fixture installation");
    let flat = register_inherited_scope(live_config(false), true);
    assert_eq!(
        flat.annotation_facts
            .member_owner("live_baseline_pkg.b.B.foo"),
        Some("live_baseline_pkg.a.A.foo")
    );
    assert_eq!(
        flat.annotation_facts
            .member_owner("live_baseline_pkg.b.B.bar"),
        Some("live_baseline_pkg.b.B.bar")
    );
    let flat_reads = owner_read_count();
    let flat_generated = flat
        .generate_artifact_with_analysis()
        .expect("explicit flat baseline must generate");
    assert_eq!(
        owner_read_count(),
        flat_reads,
        "terminal analysis must consume retained owner facts without another Python read"
    );
    let flat_rust = flat_generated.generated().artifact.contents();
    assert!(
        flat_rust.contains("fn foo"),
        "flat output must retain the bound B.foo method:\n{flat_rust}"
    );
    assert!(
        flat_rust.contains("fn bar"),
        "flat output must retain B.bar:\n{flat_rust}"
    );
    // The consumer's independent typed calls pin ordinary flat lookup: inherited foo is called
    // through B and resolves its annotation in B's local namespace; bar is B.Item.
    run_inherited_scope_consumer(&flat_generated.generated().artifact, true);

    let adaptive = register_inherited_scope(live_config(true), false);
    assert_eq!(
        adaptive
            .annotation_facts
            .member_owner("live_baseline_pkg.b.B.foo"),
        Some("live_baseline_pkg.a.A.foo")
    );
    assert_eq!(
        adaptive
            .annotation_facts
            .member_owner("live_baseline_pkg.b.B.bar"),
        Some("live_baseline_pkg.b.B.bar")
    );
    let adaptive_reads = owner_read_count();
    let adaptive_generated = adaptive
        .generate_artifact_with_analysis()
        .expect("adaptive baseline must generate");
    assert_eq!(
        owner_read_count(),
        adaptive_reads,
        "adaptive terminal analysis must not reacquire owners"
    );
    let adaptive_rust = adaptive_generated.generated().artifact.contents();
    match adaptive_generated.analysis().selected_model() {
        "deduplicated" => assert!(
            adaptive_rust.contains("pub trait AMethods"),
            "deduplicated output must expose A's inherited trait scope:\n{adaptive_rust}"
        ),
        "flat" | "single" => assert!(
            adaptive_rust.contains("fn foo"),
            "flat adaptive output must retain the bound foo method:\n{adaptive_rust}"
        ),
        model => panic!("unexpected baseline model {model:?}"),
    }
    run_inherited_scope_consumer(
        &adaptive_generated.generated().artifact,
        adaptive_generated.analysis().selected_model() != "deduplicated",
    );
}

#[test]
fn late_flat_analysis_rejects_without_an_extra_owner_read() {
    let _test_lock = INHERITED_SCOPE_TEST_LOCK
        .lock()
        .expect("inherited-scope tests must serialize fixture installation");
    let codegen = register_inherited_scope(live_config(false), false);
    let reads_after_registration = owner_read_count();
    let error = codegen
        .with_analysis()
        .expect_err("late flat analysis activation must be rejected");
    assert!(
        error
            .to_string()
            .contains("with_analysis must precede source registration"),
        "unexpected late activation error: {error}"
    );
    assert_eq!(
        owner_read_count(),
        reads_after_registration,
        "late activation must not repeat owner acquisition"
    );
}

#[test]
fn mixed_owner_property_fixture_retains_accessor_types_but_one_owner_identity() {
    execute_fixture(MIXED_OWNER_PROPERTY, "live_mixed_owner_property_setup");
    let codegen = Codegen::new(live_config(false))
        .with_analysis()
        .expect("property analysis activation must precede registration")
        .module_names([
            "live_baseline_property_pkg.a",
            "live_baseline_property_pkg.b",
        ])
        .expect("mixed-owner property modules must register");
    assert_eq!(
        codegen
            .annotation_facts
            .member_owner("live_baseline_property_pkg.b.B.value"),
        Some("live_baseline_property_pkg.b.B.value"),
        "baseline ownership observation is one member owner for a mixed accessor"
    );
    let property = codegen
        .annotation_facts
        .get_property("live_baseline_property_pkg.b.B.value")
        .expect("mixed-owner property observations must be retained");
    assert_eq!(
        property.source_member,
        "live_baseline_property_pkg.b.B.value"
    );
    assert_eq!(property.getter_origin, PropertyTypeOrigin::Annotation);
    assert_eq!(property.setter_origin, PropertyTypeOrigin::Annotation);
    assert!(property.has_getter);
    assert!(property.has_setter);
    let AnnotationObservation::Declared {
        form: getter_form,
        spelling: getter_spelling,
        outcome: getter_outcome,
        ..
    } = &property.getter
    else {
        panic!("mixed-owner getter annotation must be observed");
    };
    let AnnotationObservation::Declared {
        form: setter_form,
        spelling: setter_spelling,
        outcome: setter_outcome,
        ..
    } = &property.setter
    else {
        panic!("mixed-owner setter annotation must be observed");
    };
    assert_eq!(*getter_form, AnnotationForm::Text);
    assert_eq!(*setter_form, AnnotationForm::Text);
    assert_eq!(getter_spelling.as_deref(), Some("Item"));
    assert_eq!(setter_spelling.as_deref(), Some("Item"));
    assert_eq!(*getter_outcome, AnnotationOutcome::Parsed);
    assert_eq!(*setter_outcome, AnnotationOutcome::Parsed);

    let generated = codegen
        .generate_artifact_with_analysis()
        .expect("mixed-owner property baseline must generate");
    let rust = generated.generated().artifact.contents();
    assert!(rust.contains("fn value"), "getter missing:\n{rust}");
    assert!(rust.contains("fn set_value"), "setter missing:\n{rust}");
    // The legacy property lowerer receives B's local namespace for both accessors. The
    // retained facts expose only one B.value owner, so this baseline records the bounded
    // mixed-owner limitation before selected projection can reject or refine it.
    assert!(
        !rust.contains("PyResult<super::a::Item>"),
        "flat mixed-owner baseline must not invent a distinct A getter scope:\n{rust}"
    );
    assert!(
        rust.contains("p_value: &Item"),
        "setter must retain B.Item scope:\n{rust}"
    );
}
