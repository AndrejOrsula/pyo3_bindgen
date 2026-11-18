#![allow(clippy::unwrap_used)]
use jsonschema::draft202012;
use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::{
    Codegen, Config, GenerationBudget, GenerationOptions, PyBindgenError, ResourceKind, SchemaIr,
};
use std::fmt::Write as _;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

const SOURCE: &str = include_str!("fixtures/call_builders/module.py");
const SCHEMA: &str = include_str!("fixtures/call_builders/schema.json");

fn generator() -> Codegen {
    Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_properties(false)
            .generate_provenance(false)
            .deduplicate_inherited_members(false)
            .build(),
    )
}
fn ir() -> Codegen {
    generator()
        .modules_from_ir(serde_json::from_str::<SchemaIr>(SCHEMA).unwrap())
        .unwrap()
}

#[test]
fn disabled_builders_preserve_default_artifacts_and_identities() {
    let baseline = ir().generate_artifact_with_report().unwrap();
    for options in [
        GenerationOptions::new(),
        GenerationOptions::default(),
        GenerationOptions::new()
            .with_call_builders(true)
            .with_call_builders(false),
    ] {
        assert!(!options.call_builders());
        let actual = ir()
            .with_generation_options(options.clone())
            .generate_artifact_with_report()
            .unwrap();
        assert_eq!(actual.artifact.bytes(), baseline.artifact.bytes());
        assert_eq!(actual.report, baseline.report);
        assert_eq!(actual.work, baseline.work);
        let original = ir()
            .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
            .unwrap();
        let selected = ir()
            .with_generation_options(options)
            .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
            .unwrap();
        assert_eq!(selected.sidecar().bytes(), original.sidecar().bytes());
    }
    let enabled = ir()
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert!(
        enabled
            .analyzed()
            .generated()
            .artifact
            .contents()
            .contains("fn describe_builder")
    );
    assert_ne!(
        enabled.analyzed().generated().artifact.bytes(),
        baseline.artifact.bytes()
    );
    let document: serde_json::Value = serde_json::from_slice(enabled.sidecar().bytes()).unwrap();
    assert_eq!(document["options"]["call_builders"], true);
    assert!(
        enabled
            .analyzed()
            .analysis()
            .operation_id()
            .starts_with("op:fnv1a64:")
    );
    assert_ne!(
        enabled.analyzed().generated().report.operation_id,
        baseline.report.operation_id
    );
    let plain = ir()
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        plain.artifact.bytes(),
        enabled.analyzed().generated().artifact.bytes()
    );
    assert_eq!(
        plain.report.operation_id,
        enabled.analyzed().generated().report.operation_id
    );
    assert_eq!(plain.report.modules, baseline.report.modules);
    let ordinary = ir().generate_artifact_with_analysis().unwrap();
    assert_eq!(
        enabled.analyzed().analysis().positions(),
        ordinary.analysis().positions()
    );
    let validator = draft202012::new(
        &serde_json::from_str::<serde_json::Value>(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schemas/analysis.json"
        )))
        .unwrap(),
    )
    .unwrap();
    assert!(validator.is_valid(&document));
    let mut invalid = document.clone();
    invalid["options"]["call_builders"] = false.into();
    assert!(!validator.is_valid(&invalid));
    let mut invalid = document;
    invalid["options"]["call_builder"] = true.into();
    assert!(!validator.is_valid(&invalid));
    let failure = ir()
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .with_budget(GenerationBudget {
            max_output_bytes: baseline.artifact.len(),
            ..Default::default()
        })
        .generate_artifact_with_report()
        .unwrap_err();
    assert!(
        matches!(&failure, PyBindgenError::ResourceLimitExceeded(limit) if limit.kind == ResourceKind::OutputBytes),
        "expected output-byte budget failure, got {failure:?}"
    );
}

#[test]
fn helper_storage_and_method_counts_grow_linearly_with_optional_parameters() {
    let mut previous_bytes = 0;
    for count in [8, 16, 32] {
        let parameters = (0..count).map(|index| serde_json::json!({"name":format!("value{index}"),"kind":"KeywordOnly","annotation":"int","has_default":true})).collect::<Vec<_>>();
        let schema: SchemaIr = serde_json::from_value(serde_json::json!({"modules":[{"name":"wide","is_package":false,"functions":[{"name":"wide.invoke","kind":"Function","params":parameters,"return_type":"int"}]}]})).unwrap();
        let generated = generator()
            .with_generation_options(GenerationOptions::new().with_call_builders(true))
            .modules_from_ir(schema)
            .unwrap()
            .generate_artifact_with_analysis()
            .unwrap();
        let artifact = &generated.generated().artifact;
        let syntax = syn::parse_file(artifact.contents()).unwrap();
        let items = syntax
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(module) if module.ident == "wide" => Some(
                    &module
                        .content
                        .as_ref()
                        .expect("generated wide module should have inline items")
                        .1,
                ),
                _ => None,
            })
            .expect("generated wide module should be present");
        let helpers = items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Struct(item) => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(helpers.len(), 1);
        assert_eq!(helpers[0].fields.len(), count + 1);
        let methods = items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Impl(item) => Some(&item.items),
                _ => None,
            })
            .flatten()
            .filter(|item| matches!(item, syn::ImplItem::Fn(_)))
            .count();
        assert_eq!(methods, count + 1);
        assert_eq!(generated.analysis().positions().len(), count + 1);
        assert_eq!(generated.generated().report.modules[0].counts.functions, 1);
        assert_eq!(generated.generated().work.validation_lowering_passes, 1);
        assert_eq!(generated.generated().work.normalization_passes, 1);
        assert_eq!(generated.generated().work.canonical_renders, 1);
        if previous_bytes != 0 {
            assert!(
                artifact.len() < previous_bytes * 3,
                "doubling optional arguments must not produce subset combinations"
            );
        }
        previous_bytes = artifact.len();
    }
}

#[test]
fn deduplicated_builder_output_budgets_include_all_builder_bytes() {
    let _fixture = python_fixture::isolate();
    let methods = (0..40).fold(String::new(), |mut methods, index| {
        writeln!(
            methods,
            "    def method_{index}(self, value: int = 1) -> int: return value"
        )
        .unwrap();
        methods
    });
    let source =
        format!("class Base:\n{methods}\nclass Child(Base): pass\nclass Other(Base): pass\n");
    let generate = |deduplicate, limit| {
        Codegen::new(Config {
            deduplicate_inherited_members: deduplicate,
            generate_dependencies: false,
            traverse_submodules: false,
            generate_provenance: false,
            generate_properties: false,
            ..Config::default()
        })
        .with_analysis()
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .with_budget(GenerationBudget {
            max_output_bytes: limit,
            ..Default::default()
        })
        .module_from_str(&source, "builder_adaptive")
        .unwrap()
        .generate_artifact_with_analysis()
    };
    let selected = generate(true, usize::MAX).unwrap();
    let flat = generate(false, usize::MAX).unwrap();
    assert_eq!(selected.analysis().selected_model(), "deduplicated");
    assert_eq!(selected.generated().work.canonical_renders, 1);
    assert_eq!(selected.generated().work.module_tree_clones, 0);
    assert_eq!(flat.generated().work.canonical_renders, 1);
    assert_eq!(flat.generated().work.module_tree_clones, 0);
    assert!(selected.generated().artifact.len() < flat.generated().artifact.len());
    assert!(
        flat.generated()
            .artifact
            .contents()
            .contains("Child_method_0Call")
    );
    let limit = selected.generated().artifact.len();
    assert_eq!(
        generate(true, limit).unwrap().generated().artifact.bytes(),
        selected.generated().artifact.bytes()
    );
    let failure = generate(true, limit - 1).unwrap_err();
    assert!(
        matches!(&failure, PyBindgenError::ResourceLimitExceeded(error) if error.kind == ResourceKind::OutputBytes),
        "expected output-byte budget failure, got {failure:?}"
    );
}

#[test]
fn live_and_ir_builder_consumers_preserve_python_default_and_conversion_semantics() {
    let _fixture = python_fixture::isolate();
    let options = GenerationOptions::new().with_call_builders(true);
    let generated_ir = ir()
        .with_generation_options(options.clone())
        .generate_artifact_with_report()
        .unwrap();
    let generated_live = generator()
        .with_generation_options(options)
        .module_from_str(SOURCE, "builder_probe")
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    run_consumer(
        &[
            ("ir.rs", generated_ir.artifact.bytes()),
            ("live.rs", generated_live.artifact.bytes()),
        ],
        include_str!("fixtures/call_builders/consumer.rs"),
        "PASS: typed live/IR calls",
        &[
            (
                "escape",
                include_str!("fixtures/call_builders/escape.rs"),
                "lifetime may not live long enough",
            ),
            (
                "send",
                include_str!("fixtures/call_builders/send.rs"),
                "cannot be sent between threads safely",
            ),
        ],
    );
}

#[test]
fn inherited_builders_preserve_winners_owner_scopes_and_existing_names() {
    let _fixture = python_fixture::isolate();
    let options = GenerationOptions::new().with_call_builders(true);
    let config = Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_properties(false)
        .generate_provenance(false)
        .build();
    let generated_live = Codegen::new(config.clone())
        .with_generation_options(options.clone())
        .module_from_str(
            include_str!("fixtures/call_builders/hierarchy.py"),
            "builder_setup",
        )
        .unwrap()
        .module_names(["builder_left", "builder_right", "builder_child"])
        .unwrap()
        .generate_artifact_with_analysis()
        .unwrap();
    assert_eq!(generated_live.analysis().selected_model(), "deduplicated");
    let generate_ir = |forwarders| {
        Codegen::new(Config {
            generate_inherent_forwarders: forwarders,
            ..config.clone()
        })
        .with_generation_options(options.clone())
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(include_str!("fixtures/call_builders/hierarchy.json"))
                .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
    };
    let generated_ir = generate_ir(true);
    let trait_only = generate_ir(false);
    run_consumer(
        &[
            ("ir.rs", generated_ir.artifact.bytes()),
            ("live.rs", generated_live.generated().artifact.bytes()),
            ("trait_only.rs", trait_only.artifact.bytes()),
        ],
        include_str!("fixtures/call_builders/hierarchy_consumer.rs"),
        "PASS: inherited builders",
        &[],
    );
}

#[test]
fn helper_collisions_preserve_ordinary_names_and_exact_python_keywords() {
    let _fixture = python_fixture::isolate();
    let options = GenerationOptions::new().with_call_builders(true);
    let generated_ir = generator()
        .with_generation_options(options.clone())
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(include_str!("fixtures/call_builders/names.json"))
                .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let generated_live = generator()
        .with_generation_options(options)
        .module_from_str(
            include_str!("fixtures/call_builders/names.py"),
            "builder_names",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    run_consumer(
        &[
            ("ir.rs", generated_ir.artifact.bytes()),
            ("live.rs", generated_live.artifact.bytes()),
        ],
        include_str!("fixtures/call_builders/names_consumer.rs"),
        "PASS: helper collisions",
        &[],
    );
}

fn run_consumer(
    files: &[(&str, &[u8])],
    main: &str,
    marker: &str,
    negative: &[(&str, &str, &str)],
) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("call_builders_runtime").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    for (name, contents) in files {
        fs::write(consumer.path().join("src").join(name), contents).unwrap();
    }
    fs::write(consumer.path().join("src/main.rs"), main).unwrap();
    if !negative.is_empty() {
        fs::create_dir(consumer.path().join("src/bin")).unwrap();
        for (name, source, _) in negative {
            fs::write(consumer.path().join(format!("src/bin/{name}.rs")), source).unwrap();
        }
    }
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                r#"[package]
name = "pyo3_bindgen_call_builder_consumer"
version = "0.0.0"
edition = "{edition}"
rust-version = "1.85"
publish = false
[workspace]
[dependencies]
pyo3 = {{ version = "={}", default-features = false, features = ["auto-initialize"] }}
"#,
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .unwrap();
        let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args([
                "run",
                "--offline",
                "--quiet",
                "--bin",
                "pyo3_bindgen_call_builder_consumer",
            ])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("builder consumer failed before exit: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} builder consumer failed: {}\n{}",
            output.stdout,
            output.stderr
        );
        assert!(
            output.stdout.contains(marker),
            "edition-{edition} builder consumer missed {marker:?}: {}",
            output.stdout
        );
        for (name, _, expected) in negative {
            let mut command =
                Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
            command
                .args(["check", "--offline", "--locked", "--quiet", "--bin", name])
                .current_dir(consumer.path())
                .env("CARGO_TARGET_DIR", consumer.path().join("target"));
            let output = consumer
                .run(&mut command, bounded_consumer::cargo_command_timeout())
                .unwrap();
            assert!(
                !output.status.success(),
                "edition-{edition} {name} unexpectedly compiled"
            );
            assert!(
                output.stderr.contains(expected),
                "wrong edition-{edition} {name} failure: {}",
                output.stderr
            );
            assert!(
                !output.stderr.contains("error[E043"),
                "unresolved path instead of lifetime/thread rejection: {}",
                output.stderr
            );
        }
    }
}
