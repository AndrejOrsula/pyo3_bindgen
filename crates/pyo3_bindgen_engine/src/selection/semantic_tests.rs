//! Independent terminal contracts for private semantic qualification.

use super::ReferencedTypes;
use crate::emission::EmittedBindings;
use crate::{Codegen, Config, GenerationOptions};
use pyo3::ffi::Py_IsInitialized;
use std::collections::{BTreeMap, BTreeSet};
use std::env;

pub(super) fn assert_manifest_artifact(emitted: &EmittedBindings) {
    use sha2::{Digest, Sha256};

    let manifest = emitted.semantic.as_ref().expect("selected semantic result");
    assert_eq!(manifest.selected_model, emitted.selected_model);
    assert_eq!(manifest.operation_id, emitted.generated.report.operation_id);
    assert_eq!(manifest.rust.bytes, emitted.artifact.len());
    assert_eq!(
        manifest.rust.sha256,
        format!("{:x}", Sha256::digest(emitted.artifact.bytes()))
    );
    let causes = manifest
        .selection
        .causes
        .iter()
        .map(|cause| ((cause.symbol.as_str(), cause.extent.as_str()), cause))
        .collect::<BTreeMap<_, _>>();
    for cause in &manifest.selection.causes {
        let mut current = cause;
        let mut visited = BTreeSet::new();
        while let Some(from) = current.from.as_deref() {
            assert!(
                visited.insert((current.symbol.as_str(), current.extent.as_str())),
                "cyclic semantic witness"
            );
            current = causes[&(
                from,
                current.from_extent.as_deref().expect("predecessor extent"),
            )];
        }
        assert_eq!(current.cause, "root");
        assert!(current.from_extent.is_none());
    }

    assert_eq!(
        serde_json::to_vec(manifest).unwrap(),
        *emitted
            .semantic_bytes
            .as_ref()
            .expect("bounded semantic bytes")
    );
    assert_eq!(
        manifest.acquisition.complete,
        emitted.generated.report.complete
    );
}

fn config() -> Config {
    Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        generate_preludes: false,
        deduplicate_inherited_members: false,
        ..Config::default()
    }
}

fn live(roots: &[&str], policy: ReferencedTypes, builders: bool) -> EmittedBindings {
    Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_live_selection(roots, policy)
        .unwrap()
        .module_from_str(
            "class Item: pass\ndef first(value: 'Item') -> 'Item': return value\ndef second() -> int: return 2\n",
            "fx_semantic_identity",
        )
        .unwrap()
        .generate_selected_fixture()
        .unwrap()
}

#[test]
fn selection_alone_uses_distinct_canonical_identity() {
    for builders in [false, true] {
        let first = live(
            &["fx_semantic_identity.first"],
            ReferencedTypes::Include,
            builders,
        );
        let second = live(
            &["fx_semantic_identity.second"],
            ReferencedTypes::Include,
            builders,
        );
        let dynamic = live(
            &["fx_semantic_identity.first"],
            ReferencedTypes::Dynamic,
            builders,
        );
        let id = first
            .generated
            .report
            .operation_id
            .as_deref()
            .expect("selected generation assigns an operation identity");
        assert!(id.starts_with("op:"), "selection identity: {id}");
        assert_ne!(
            first.generated.report.operation_id,
            second.generated.report.operation_id
        );
        assert_ne!(
            first.generated.report.operation_id,
            dynamic.generated.report.operation_id
        );
        let both = live(
            &["fx_semantic_identity.first", "fx_semantic_identity.second"],
            ReferencedTypes::Include,
            builders,
        );
        let permuted = live(
            &[
                "fx_semantic_identity.second",
                "fx_semantic_identity.first",
                "fx_semantic_identity.second",
            ],
            ReferencedTypes::Include,
            builders,
        );
        assert_eq!(
            both.generated.report.operation_id,
            permuted.generated.report.operation_id
        );
        assert_eq!(both.artifact.contents(), permuted.artifact.contents());
        assert_eq!(both.semantic, permuted.semantic);
        assert_eq!(both.semantic_bytes, permuted.semantic_bytes);
        for emitted in [&first, &second, &dynamic, &both, &permuted] {
            assert_manifest_artifact(emitted);
            assert_eq!(
                emitted.semantic.as_ref().unwrap().requested.call_builders,
                builders
            );
        }
        let include_precision = first.semantic.as_ref().unwrap().precision.as_ref().unwrap();
        assert_eq!(include_precision.affected_positions, 0);
        let dynamic_precision = dynamic
            .semantic
            .as_ref()
            .unwrap()
            .precision
            .as_ref()
            .unwrap();
        assert_eq!(dynamic_precision.affected_positions, 2);
        assert_eq!(dynamic_precision.omitted_targets, 1);
    }
}

fn ir(schema: crate::SchemaIr, cfg: Config, roots: &[&str], builders: bool) -> EmittedBindings {
    Codegen::new(cfg)
        .with_generation_options(GenerationOptions::new().with_call_builders(builders))
        .with_live_selection(roots, ReferencedTypes::Include)
        .unwrap()
        .modules_from_ir(schema)
        .unwrap()
        .generate_selected_fixture()
        .unwrap()
}

#[test]
fn selected_semantic_terminal_enforces_the_inclusive_model_boundary() {
    use crate::resource::{ResourceKind, ResourcePhase};
    use crate::{GenerationBudget, PyBindgenError};
    let schema: crate::SchemaIr = serde_json::from_value(serde_json::json!({"modules":[{
        "name":"semantic_budget", "is_package":false,
        "functions":[{"name":"semantic_budget.answer", "kind":"Function", "return_type":"int"}]
    }]}))
    .unwrap();
    let generate = |limit| -> crate::Result<EmittedBindings> {
        Codegen::new(config())
            .with_budget(GenerationBudget {
                max_model_nodes: limit,
                max_peak_rss_delta_bytes: None,
                ..GenerationBudget::default()
            })
            .with_live_selection(&["semantic_budget.answer"], ReferencedTypes::Include)?
            .modules_from_ir(schema.clone())?
            .generate_selected_fixture()
    };
    let baseline = generate(100_000).unwrap();
    let (mut below, mut accepted) = (0, 100_000);
    while accepted - below > 1 {
        let middle = below + (accepted - below) / 2;
        match generate(middle) {
            Ok(_) => accepted = middle,
            Err(PyBindgenError::ResourceLimitExceeded(error))
                if error.kind == ResourceKind::ModelNodes =>
            {
                below = middle;
            }
            Err(error) => panic!("unexpected boundary error: {error}"),
        }
    }
    let exact = generate(accepted).unwrap();
    assert_eq!(exact.artifact.bytes(), baseline.artifact.bytes());
    assert_eq!(exact.semantic, baseline.semantic);
    assert_eq!(exact.semantic_bytes, baseline.semantic_bytes);
    assert!(
        matches!(generate(accepted - 1), Err(PyBindgenError::ResourceLimitExceeded(error))
        if error.kind == ResourceKind::ModelNodes && error.phase == ResourcePhase::Emission
            && error.limit == (accepted - 1) as u128)
    );
    assert!(
        matches!(generate(0), Err(PyBindgenError::ResourceLimitExceeded(error))
        if error.kind == ResourceKind::ModelNodes)
    );
}

#[test]
fn manifest_uses_qualified_selected_wrappers_and_exact_alias_exports() {
    let emitted = ir(
        serde_json::from_str(include_str!(
            "../../tests/fixtures/selection/references.json"
        ))
        .unwrap(),
        Config {
            traverse_submodules: true,
            ..config()
        },
        &["pkg.exports.echo"],
        false,
    );
    assert_manifest_artifact(&emitted);
    let manifest = emitted.semantic.as_ref().unwrap();
    let wrappers = manifest
        .wrappers
        .iter()
        .map(|entry| entry.python_path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(wrappers, ["pkg.a.Item"]);
    assert_eq!(
        manifest.wrappers[0].rust_path.as_deref(),
        Some("pkg::a::Item")
    );
    assert!(
        manifest
            .exports
            .iter()
            .any(|entry| entry.origin == "pkg.a.Item" && entry.target == "pkg.exports.PublicItem")
    );
    assert!(manifest.interfaces.iter().any(|entry| {
        entry.path == "pkg::exports::echo"
            && entry
                .signature
                .as_deref()
                .is_some_and(|value| value.contains("Python < '_ >"))
    }));
}

#[test]
fn manifest_records_allocated_builder_collisions_without_class_false_positives() {
    let emitted = ir(
        serde_json::from_str(include_str!(
            "../../tests/fixtures/call_builders/names.json"
        ))
        .unwrap(),
        config(),
        &["builder_names"],
        true,
    );
    assert_manifest_artifact(&emitted);
    let manifest = emitted.semantic.as_ref().unwrap();
    let paths = manifest
        .builders
        .iter()
        .map(|builder| builder.path.as_str())
        .collect::<Vec<_>>();
    assert!(paths.contains(&"builder_names::genCall1"), "{paths:?}");
    assert!(
        paths.contains(&"builder_names::Carrier_valueCall1"),
        "{paths:?}"
    );
    assert!(!paths.contains(&"builder_names::genCall"));
    assert!(!paths.contains(&"builder_names::Carrier_valueCall"));
    let builder = manifest
        .builders
        .iter()
        .find(|builder| builder.path == "builder_names::genCall1")
        .unwrap();
    assert!(
        builder
            .entry_functions
            .iter()
            .any(|entry| entry.contains("gen_builder1"))
    );
    assert!(
        builder
            .setters
            .iter()
            .any(|entry| entry.contains("with_type"))
    );
    assert!(
        builder
            .setters
            .iter()
            .any(|entry| entry.contains("with_p_type"))
    );
    let method = manifest
        .callables
        .iter()
        .find(|callable| callable.python_path == "builder_names.Carrier.value")
        .unwrap();
    let argument = method
        .parameters
        .iter()
        .find(|parameter| parameter.python_name == "type")
        .unwrap();
    assert!(argument.has_default);
    assert_eq!(argument.rust_name.as_deref(), Some("p_type"));
}

#[test]
fn selected_builder_collisions_compile_and_run_in_both_editions() {
    use crate::bounded_consumer::{self, OwnedTempDir};
    use std::fs;
    use std::process::Command;

    let cfg = Config {
        generate_properties: false,
        ..config()
    };
    let external = ir(
        serde_json::from_str(include_str!(
            "../../tests/fixtures/call_builders/names.json"
        ))
        .unwrap(),
        cfg.clone(),
        &["builder_names"],
        true,
    );
    let live = Codegen::new(cfg)
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .with_live_selection(&["builder_names"], ReferencedTypes::Include)
        .unwrap()
        .module_from_str(
            include_str!("../../tests/fixtures/call_builders/names.py"),
            "builder_names",
        )
        .unwrap()
        .generate_selected_fixture()
        .unwrap();
    for emitted in [&external, &live] {
        assert_manifest_artifact(emitted);
    }
    let mut consumer = OwnedTempDir::allocate("semantic_builder_names").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/ir.rs"), external.artifact.bytes()).unwrap();
    fs::write(consumer.path().join("src/live.rs"), live.artifact.bytes()).unwrap();
    fs::write(
        consumer.path().join("src/main.rs"),
        include_str!("../../tests/fixtures/call_builders/names_consumer.rs"),
    )
    .unwrap();
    for edition in ["2021", "2024"] {
        fs::write(consumer.path().join("Cargo.toml"), format!(
            "[package]\nname = \"semantic_builder_names\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={}\", features = [\"auto-initialize\"] }}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION"),
        )).unwrap();
        let mut command = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.status.success(),
            "edition {edition}: {}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(result.stdout.contains("PASS: helper collisions"));
    }
}

#[test]
fn requested_builder_policy_survives_a_surface_without_callables() {
    let emitted = ir(
        serde_json::from_value(serde_json::json!({"modules":[{
            "name":"empty_builder_surface", "is_package":false,
            "classes":[{"name":"empty_builder_surface.Empty"}]
        }]}))
        .unwrap(),
        config(),
        &["empty_builder_surface.Empty"],
        true,
    );
    let manifest = emitted.semantic.unwrap();
    assert!(manifest.requested.call_builders);
    assert_eq!((manifest.builders).len(), 0);
}

#[test]
fn manifest_preserves_python_calling_requirements_and_callable_categories() {
    let emitted = ir(
        serde_json::from_str(include_str!(
            "../../tests/fixtures/call_builders/schema.json"
        ))
        .unwrap(),
        config(),
        &["builder_probe"],
        true,
    );
    assert_manifest_artifact(&emitted);
    let manifest = emitted.semantic.as_ref().unwrap();
    for (member, expected) in [
        ("__init__", "constructor"),
        ("__call__", "callable"),
        ("read", "instance_method"),
        ("static", "static_method"),
        ("kind", "class_method"),
    ] {
        let path = format!("builder_probe.Receiver.{member}");
        let callable = manifest
            .callables
            .iter()
            .find(|callable| callable.python_path == path)
            .unwrap();
        assert_eq!(callable.kind, expected, "{path}");
    }
    let shape = manifest
        .callables
        .iter()
        .find(|callable| callable.python_path == "builder_probe.shape")
        .unwrap();
    let facts = shape
        .parameters
        .iter()
        .map(|p| (p.python_name.as_str(), p.kind.as_str(), p.has_default))
        .collect::<Vec<_>>();
    assert_eq!(
        facts,
        [
            ("first", "PositionalOnly", true),
            ("second", "PositionalOnly", true),
            ("named", "PositionalOrKeyword", true),
            ("args", "VarPositional", false),
            ("required", "KeywordOnly", false),
            ("option", "KeywordOnly", true),
            ("kwargs", "VarKeyword", false),
        ]
    );
    let builder = manifest
        .builders
        .iter()
        .find(|entry| entry.python_path == "builder_probe.shape")
        .unwrap();
    assert_eq!(
        builder
            .parameters
            .iter()
            .filter(|parameter| parameter.required)
            .map(|parameter| parameter.python_name.as_str())
            .collect::<Vec<_>>(),
        ["required"]
    );
    assert!(
        builder
            .parameters
            .iter()
            .any(|parameter| parameter.python_name == "first" && parameter.has_default)
    );
    assert_eq!(builder.class, None);
    assert_ne!((builder.dispatcher).len(), 0);
}

#[test]
fn manifest_type_aliases_retain_the_python_identity_and_allocated_rust_name() {
    let schema = serde_json::from_value(serde_json::json!({"modules":[{
        "name":"semantic_aliases", "is_package":false,
        "type_vars":["semantic_aliases.type", "semantic_aliases.T"]
    }]}))
    .unwrap();
    let emitted = ir(schema, config(), &["semantic_aliases"], false);
    assert_manifest_artifact(&emitted);
    let aliases = &emitted.semantic.as_ref().unwrap().aliases;
    assert!(aliases.iter().any(|alias| alias.python_path.as_deref()
        == Some("semantic_aliases.type")
        && alias.path == "semantic_aliases::r#type"));
    assert!(aliases.iter().any(
        |alias| alias.python_path.as_deref() == Some("semantic_aliases.T")
            && alias.path == "semantic_aliases::T"
    ));
}

#[test]
fn manifest_keeps_same_named_enums_and_builders_in_their_modules() {
    let modules = [("semantic_names", "1"), ("semantic_names.child", "2")]
        .into_iter().map(|(module, value)| serde_json::json!({
            "name": module, "is_package": module == "semantic_names",
            "enums": [{"name": format!("{module}.Value"), "kind":"IntEnum", "variants":[
                {"py_name":"ONE", "value_repr":value}
            ]}],
            "classes": [{"name":format!("{module}.Carrier"), "methods":[{
                "name":format!("{module}.Carrier.read"),
                "kind":{"Method":{"method_type":"Instance"}},
                "params":[{"name":"self", "kind":"PositionalOrKeyword", "annotation":"", "has_default":false}],
                "return_type":"int"
            }]}]
        })).collect::<Vec<_>>();
    let emitted = ir(
        serde_json::from_value(serde_json::json!({"modules":modules})).unwrap(),
        Config {
            traverse_submodules: true,
            ..config()
        },
        &["semantic_names"],
        true,
    );
    assert_manifest_artifact(&emitted);
    let manifest = emitted.semantic.unwrap();
    for (module, discriminant) in [("semantic_names", "1"), ("semantic_names.child", "2")] {
        let rust_module = module.replace('.', "::");
        let enumeration = manifest
            .enums
            .iter()
            .find(|entry| entry.python_path == format!("{module}.Value"))
            .unwrap();
        assert_eq!(
            enumeration.rust_path.as_deref(),
            Some(format!("{rust_module}::Value").as_str())
        );
        assert_eq!(
            enumeration.variants[0].discriminant.as_deref(),
            Some(discriminant)
        );
        let builder = manifest
            .builders
            .iter()
            .find(|entry| entry.python_path == format!("{module}.Carrier.read"))
            .unwrap();
        assert_eq!(builder.path, format!("{rust_module}::Carrier_readCall"));
        assert!(
            builder
                .call
                .as_ref()
                .unwrap()
                .starts_with(&format!("{rust_module}::Carrier_readCall <"))
        );
        assert_eq!(
            builder.entry_functions,
            [
                format!("{rust_module}::Carrier::read_builder"),
                format!("{rust_module}::CarrierMethods::read_builder"),
            ]
        );
        assert_eq!(builder.class.as_deref(), Some("Carrier"));
    }
}

#[test]
fn manifest_keeps_same_named_property_owners_separate() {
    let schema = serde_json::from_value(serde_json::json!({"modules":[{
        "name":"semantic_properties", "is_package":false,
        "classes":[
            {"name":"semantic_properties.Left", "properties":[
                {"name":"value", "py_type":"int", "readonly":true}
            ]},
            {"name":"semantic_properties.Right", "properties":[
                {"name":"value", "py_type":"str", "readonly":false}
            ]}
        ]
    }]}))
    .unwrap();
    let emitted = ir(schema, config(), &["semantic_properties"], false);
    let manifest = emitted.semantic.unwrap();
    let left = manifest
        .properties
        .iter()
        .find(|entry| entry.python_path == "semantic_properties.Left.value")
        .unwrap();
    let right = manifest
        .properties
        .iter()
        .find(|entry| entry.python_path == "semantic_properties.Right.value")
        .unwrap();
    assert!(left.getters.first().unwrap().contains("Left"));
    assert!(right.getters.first().unwrap().contains("Right"));
    assert_ne!(left.getters, right.getters);
    assert!(!left.mutable && left.setters.is_empty());
    assert!(right.mutable && right.setters.first().unwrap().contains("Right"));
}

#[test]
fn manifest_preserves_enum_source_flags_and_actual_lowering() {
    let schema = serde_json::from_value(serde_json::json!({"modules": [{
        "name": "semantic_enums", "is_package": false,
        "enums": [
            {"name":"semantic_enums.Plain", "kind":"Enum", "variants":[
                {"py_name":"A", "value_repr":"'a'"}, {"py_name":"B", "value_repr":"'b'"}
            ]},
            {"name":"semantic_enums.Signed", "kind":"IntEnum", "variants":[
                {"py_name":"NEG", "value_repr":"-1"}, {"py_name":"TWO", "value_repr":"2"}
            ], "aliases":[{"py_name":"ALSO_TWO", "target_py_name":"TWO", "value_repr":"2"}]},
            {"name":"semantic_enums.Unsigned", "kind":"IntEnum", "variants":[
                {"py_name":"MAX", "value_repr":"18446744073709551615"}
            ]},
            {"name":"semantic_enums.Loose", "kind":"IntEnum", "variants":[
                {"py_name":"A", "value_repr":"unknown"}
            ]},
            {"name":"semantic_enums.String", "kind":"StrEnum", "string_backed":true, "variants":[
                {"py_name":"A", "value_repr":"'a'"}
            ]},
            {"name":"semantic_enums.Mirror", "kind":"IntEnum", "is_flag":true, "is_open":true, "plain_mirror":true, "variants":[
                {"py_name":"A", "value_repr":"1"}, {"py_name":"B", "value_repr":"2"}
            ]},
            {"name":"semantic_enums.Fallback", "kind":"Enum", "variants":[
                {"py_name":"red", "value_repr":"1"}, {"py_name":"RED", "value_repr":"2"}
            ]}
        ],
        "properties": [
            {"name":"semantic_enums.readonly", "py_type":"int", "readonly":true},
            {"name":"semantic_enums.mutable", "py_type":"int", "setter_type":"str", "readonly":false}
        ]
    }]})).unwrap();
    let emitted = ir(
        schema,
        Config {
            enum_ir_class_fallback: true,
            ..config()
        },
        &["semantic_enums"],
        false,
    );
    assert_manifest_artifact(&emitted);
    let manifest = emitted.semantic.as_ref().unwrap();
    assert_eq!(manifest.enums.len(), 7);
    let enumeration = |name: &str| {
        manifest
            .enums
            .iter()
            .find(|entry| entry.python_path == format!("semantic_enums.{name}"))
            .unwrap()
    };
    for name in [
        "Plain", "Signed", "Unsigned", "Loose", "String", "Mirror", "Fallback",
    ] {
        let entry = enumeration(name);
        assert_eq!(
            entry.rust_path.as_deref(),
            Some(format!("semantic_enums::{name}").as_str())
        );
        assert!(entry.source.is_some(), "missing raw IR facts for {name}");
    }
    let signed = enumeration("Signed");
    assert_eq!(signed.repr.as_deref(), Some("i64"));
    assert!(signed.ordered);
    assert_eq!(signed.aliases[0].python_name, "ALSO_TWO");
    assert_eq!(signed.aliases[0].target_python_name, "TWO");
    assert_eq!(enumeration("Unsigned").repr.as_deref(), Some("u64"));
    assert!(enumeration("Loose").repr.is_none());
    assert!(!enumeration("Loose").ordered);
    assert_eq!(enumeration("String").string_backed, Some(true));
    let mirror = enumeration("Mirror");
    assert_eq!(mirror.value_semantics, "named_enum");
    let source = mirror.source.as_ref().unwrap();
    assert!(source.is_flag && source.is_open && source.plain_mirror);
    assert_eq!(enumeration("Fallback").value_semantics, "class_wrapper");
    let readonly = manifest
        .properties
        .iter()
        .find(|entry| entry.python_path == "semantic_enums.readonly")
        .unwrap();
    assert!(!readonly.getters.is_empty() && readonly.setters.is_empty() && !readonly.mutable);
    let mutable = manifest
        .properties
        .iter()
        .find(|entry| entry.python_path == "semantic_enums.mutable")
        .unwrap();
    assert!(!mutable.getters.is_empty() && !mutable.setters.is_empty() && mutable.mutable);
}

#[test]
fn manifest_live_flags_keep_value_semantics_and_unknown_ir_facts() {
    for raw in [false, true] {
        let mut cfg = config();
        if raw {
            cfg.enum_raw_fallback_paths = vec!["semantic_live_flags.Bits".to_owned()];
            // The wrapper-only policy does not request enum descriptors whose live
            // annotation scopes are unavailable without further introspection.
            cfg.generate_properties = false;
            cfg.generate_functions = false;
        }
        let emitted = Codegen::new(cfg)
            .with_live_selection(&["semantic_live_flags.Bits"], ReferencedTypes::Include)
            .unwrap()
            .module_from_str(
                "from enum import IntFlag\nclass Bits(IntFlag):\n    READ = 1\n    WRITE = 2\n",
                "semantic_live_flags",
            )
            .unwrap()
            .generate_selected_fixture()
            .unwrap();
        assert_manifest_artifact(&emitted);
        let enumeration = &emitted.semantic.as_ref().unwrap().enums[0];
        assert_eq!(
            enumeration.value_semantics,
            if raw {
                "class_wrapper"
            } else {
                "flag_value_newtype"
            }
        );
        if !raw {
            assert_eq!(enumeration.kind, "IntFlag");
        }
        assert_eq!(
            enumeration.rust_path.as_deref(),
            Some("semantic_live_flags::Bits")
        );
        assert!(enumeration.source.is_none());
    }
}

#[test]
fn selected_ir_terminal_preserves_python_free_generation_and_consumer_behavior() {
    use crate::bounded_consumer;
    use std::fs;
    use std::process::Command;

    const CHILD: &str = "PYO3_BINDGEN_SEMANTIC_IR_CHILD";
    if env::var_os(CHILD).is_none() {
        let mut directory = bounded_consumer::OwnedTempDir::allocate("semantic_ir_child").unwrap();
        let mut command = Command::new(env::current_exe().unwrap());
        command.args([
            "--exact",
            "selection::semantic_tests::selected_ir_terminal_preserves_python_free_generation_and_consumer_behavior",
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
    let roots = [
        "pkg.b.D.foo",
        "pkg.b.B.bar",
        "pkg.exports.echo",
        "pkg.exports.via_module",
    ];
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("semantic_ir_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(
        consumer.path().join("src/main.rs"),
        include_str!("../../tests/fixtures/selection/selected_reference_consumer.rs"),
    )
    .unwrap();
    fs::write(
        consumer.path().join("src/setup.py"),
        include_str!("../../tests/fixtures/selection/references.py"),
    )
    .unwrap();
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        for builders in [false, true] {
            let schema = serde_json::from_str(include_str!(
                "../../tests/fixtures/selection/references.json"
            ))
            .unwrap();
            let emitted = Codegen::new(Config {
                traverse_submodules: true,
                deduplicate_inherited_members: true,
                ..config()
            })
            .with_generation_options(GenerationOptions::new().with_call_builders(builders))
            .with_live_selection(&roots, policy)
            .unwrap()
            .modules_from_ir(schema)
            .unwrap()
            .generate_selected_fixture()
            .unwrap();
            // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
            assert_eq!(unsafe { Py_IsInitialized() }, 0);
            assert_eq!(emitted.validation_lowering_passes, 1);
            assert_eq!(emitted.canonical_renders, 1);
            assert!(emitted.selection.is_some());
            assert_manifest_artifact(&emitted);
            fs::write(
                consumer.path().join("src/bindings.rs"),
                emitted.artifact.contents(),
            )
            .unwrap();
            for edition in ["2021", "2024"] {
                fs::write(consumer.path().join("Cargo.toml"), format!(
                    "[package]\nname = \"semantic_ir_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[features]\ntyped = []\nbuilders = []\ncoexisting = []\n\n[dependencies]\npyo3 = {{ version = \"={}\", features = [\"auto-initialize\"] }}\n",
                    env!("PYO3_BINDGEN_PYO3_VERSION"),
                )).unwrap();
                let mut command =
                    Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
                command
                    .args(["run", "--offline", "--quiet"])
                    .current_dir(consumer.path())
                    .env("CARGO_TARGET_DIR", consumer.path().join("target"));
                if policy == ReferencedTypes::Include {
                    command.args(["--features", "typed"]);
                }
                if builders {
                    command.args(["--features", "builders"]);
                }
                let output = consumer
                    .run(&mut command, bounded_consumer::cargo_command_timeout())
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{policy:?}; {builders}; {edition}\n{}\n{}",
                    output.stdout,
                    output.stderr
                );
            }
        }
    }
    // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
}
