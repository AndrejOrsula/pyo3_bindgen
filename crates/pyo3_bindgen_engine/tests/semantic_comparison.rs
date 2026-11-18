#![allow(clippy::unwrap_used)]
use pyo3::Python;
use pyo3::ffi::Py_IsInitialized;
use pyo3::types::PyAnyMethods;
use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::comparison::{self, ComparisonOptions, FailurePolicy, Impact, Manifest};
use pyo3_bindgen_engine::selection::{SelectionOptions, SelectionOutputOptions};
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{env, thread};

const OLD: &str = include_str!("fixtures/semantic_comparison_old.json");
const NEW: &str = include_str!("fixtures/semantic_comparison_new.json");
static WRITER_MANIFEST_LOCK: Mutex<()> = Mutex::new(());

fn fixture() -> Value {
    serde_json::from_str(OLD).unwrap()
}
fn read(value: &Value) -> Manifest {
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/semantic_manifest.json")).unwrap();
    assert!(
        jsonschema::validator_for(&schema).unwrap().is_valid(value),
        "fixture violates independent wire schema"
    );
    Manifest::from_slice(
        &serde_json::to_vec(value).unwrap(),
        &ComparisonOptions::default(),
    )
    .unwrap()
}
fn compare(old: &Value, new: &Value) -> comparison::Comparison {
    comparison::compare(&read(old), &read(new), &ComparisonOptions::default()).unwrap()
}
fn category(result: &comparison::Comparison, name: &str, rust: Impact, python: Impact) {
    assert!(
        result
            .changes()
            .iter()
            .any(|change| change.category() == name
                && change.rust_impact() == rust
                && change.python_impact() == python),
        "missing {name} {rust:?}/{python:?}: {:?}",
        result.changes()
    );
}

fn writer_manifest(source: &str) -> Value {
    let _guard = WRITER_MANIFEST_LOCK.lock().unwrap();
    Python::initialize();
    Python::attach(|py| {
        let modules = py.import("sys").unwrap().getattr("modules").unwrap();
        if modules.contains("comparison_fixture").unwrap() {
            modules.del_item("comparison_fixture").unwrap();
        }
    });
    let selected = Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    })
    .with_selection(SelectionOptions::new(["comparison_fixture"]))
    .unwrap()
    .module_from_str(source, "comparison_fixture")
    .unwrap()
    .generate_artifact_with_selection()
    .unwrap();
    serde_json::from_slice(selected.manifest_artifact().bytes()).unwrap()
}

#[test]
fn independently_authored_equal_length_signature_break_has_no_python_requirement_change() {
    let old = fixture();
    let new: Value = serde_json::from_str(NEW).unwrap();
    assert_eq!(OLD.len(), NEW.len());
    assert_eq!(old["rust"]["bytes"], new["rust"]["bytes"]);
    let result = compare(&old, &new);
    category(&result, "signature", Impact::Breaking, Impact::None);
    assert!(FailurePolicy::Breaking.rejects(&result));
    assert!(!FailurePolicy::None.rejects(&result));
}

#[test]
fn comparison_reader_does_not_initialize_python() {
    const CHILD: &str = "PYO3_BINDGEN_COMPARISON_NO_PYTHON_CHILD";
    if env::var_os(CHILD).is_none() {
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "comparison_reader_does_not_initialize_python",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let _ = child.wait();
                panic!("isolated comparison reader exceeded 10-second timeout");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && stdout.contains("test comparison_reader_does_not_initialize_python ... ok"),
            "isolated comparison reader failed: {stdout}{stderr}"
        );
    } else {
        let manifest = read(&fixture());
        let result =
            comparison::compare(&manifest, &manifest, &ComparisonOptions::default()).unwrap();
        assert_eq!(result.changes(), []);
        assert_eq!(
            // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
            unsafe { Py_IsInitialized() },
            0,
            "manifest comparison must not initialize Python"
        );
    }
}

#[test]
fn default_removal_and_builder_requirements_have_separate_impacts() {
    let old = fixture();
    let mut new = old.clone();
    new["callables"][0]["parameters"][0]["has_default"] = false.into();
    let result = compare(&old, &new);
    category(&result, "default_presence", Impact::None, Impact::Breaking);
    assert!(
        result
            .changes()
            .iter()
            .all(|change| change.rust_impact() == Impact::None)
    );
    let mut old = old;
    old["requested"]["call_builders"] = true.into();
    old["builders"] = json!([{"rust_type":"api::KeepCall", "path":"api::KeepCall", "visibility":"pub", "entry_functions":["api::keep_call"], "setters":["api::KeepCall::value"], "call":"api::KeepCall::call", "exposures":[], "python_path":"api.keep", "source_member":"api.keep", "class":null, "dispatcher":"function", "parameters":[{"python_name":"value", "kind":"PositionalOrKeyword", "has_default":true, "required":false}]}]);
    let mut new = old.clone();
    new["builders"][0]["parameters"][0]["has_default"] = false.into();
    new["builders"][0]["parameters"][0]["required"] = true.into();
    category(
        &compare(&old, &new),
        "builder_requirement",
        Impact::Breaking,
        Impact::Breaking,
    );
}

fn positional_parameter_manifest(kind: &str, with_kwargs: bool) -> Value {
    let mut manifest = fixture();
    manifest["callables"][0]["parameters"][0]["kind"] = kind.into();
    if with_kwargs {
        manifest["callables"][0]["parameters"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "ordinal": 1,
                "original_ordinal": 1,
                "python_name": "kwargs",
                "rust_name": "kwargs",
                "kind": "VarKeyword",
                "has_default": false
            }));
    }
    manifest
}

fn builder_parameter_manifest(kind: &str, with_kwargs: bool) -> Value {
    let mut manifest = fixture();
    manifest["requested"]["call_builders"] = true.into();
    let mut parameters = vec![json!({
        "python_name": "value",
        "kind": kind,
        "has_default": true,
        "required": false
    })];
    if with_kwargs {
        parameters.push(json!({
            "python_name": "kwargs",
            "kind": "VarKeyword",
            "has_default": false,
            "required": false
        }));
    }
    manifest["builders"] = json!([{
        "rust_type": "api::KeepCall",
        "path": "api::KeepCall",
        "visibility": "pub",
        "entry_functions": ["api::keep_call"],
        "setters": ["api::KeepCall::value"],
        "call": "api::KeepCall::call",
        "exposures": [],
        "python_path": "api.keep",
        "source_member": "api.keep",
        "class": null,
        "dispatcher": "function",
        "parameters": parameters
    }]);
    manifest
}

fn parameter_change<'a>(
    result: &'a comparison::Comparison,
    category: &str,
    detail: &str,
) -> &'a comparison::Change {
    result
        .changes()
        .iter()
        .find(|change| change.category() == category && change.detail() == detail)
        .unwrap_or_else(|| {
            panic!(
                "missing {category} change for {detail}: {:?}",
                result.changes()
            )
        })
}

#[test]
fn positional_only_to_keyword_transition_accounts_for_old_var_keyword() {
    let old = positional_parameter_manifest("PositionalOnly", false);
    let new = positional_parameter_manifest("PositionalOrKeyword", false);
    let result = compare(&old, &new);
    let change = parameter_change(&result, "calling_requirements", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Compatible);
    assert!(!FailurePolicy::Breaking.rejects(&result));

    let old = positional_parameter_manifest("PositionalOnly", true);
    let new = positional_parameter_manifest("PositionalOrKeyword", true);
    let result = compare(&old, &new);
    let change = parameter_change(&result, "calling_requirements", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Breaking);
    assert!(FailurePolicy::Breaking.rejects(&result));

    let old = positional_parameter_manifest("PositionalOrKeyword", false);
    let new = positional_parameter_manifest("PositionalOnly", false);
    let result = compare(&old, &new);
    let change = parameter_change(&result, "calling_requirements", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Breaking);
}

#[test]
fn positional_kind_transition_preserves_builder_rust_shape_and_other_impacts() {
    let old = builder_parameter_manifest("PositionalOnly", false);
    let mut new = builder_parameter_manifest("PositionalOrKeyword", false);
    new["builders"][0]["parameters"][0]["has_default"] = false.into();
    new["builders"][0]["parameters"][0]["required"] = true.into();
    let result = compare(&old, &new);
    let kind = parameter_change(&result, "builder_requirement", "value kind");
    assert_eq!(kind.rust_impact(), Impact::None);
    assert_eq!(kind.python_impact(), Impact::Compatible);
    let default = parameter_change(&result, "builder_requirement", "value has_default");
    assert_eq!(default.rust_impact(), Impact::Breaking);
    assert_eq!(default.python_impact(), Impact::Breaking);

    let mut old = builder_parameter_manifest("PositionalOnly", false);
    old["builders"][0]["parameters"][0]["has_default"] = false.into();
    old["builders"][0]["parameters"][0]["required"] = true.into();
    let mut new = builder_parameter_manifest("PositionalOrKeyword", false);
    new["builders"][0]["parameters"][0]["has_default"] = true.into();
    let result = compare(&old, &new);
    let kind = parameter_change(&result, "builder_requirement", "value kind");
    assert_eq!(kind.rust_impact(), Impact::None);
    assert_eq!(kind.python_impact(), Impact::Compatible);
    let optional = parameter_change(&result, "builder_requirement", "value has_default");
    assert_eq!(optional.rust_impact(), Impact::Compatible);
    assert_eq!(optional.python_impact(), Impact::Compatible);

    let old = builder_parameter_manifest("PositionalOnly", true);
    let new = builder_parameter_manifest("PositionalOrKeyword", true);
    let result = compare(&old, &new);
    let change = parameter_change(&result, "builder_requirement", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Breaking);

    let old = builder_parameter_manifest("PositionalOrKeyword", false);
    let new = builder_parameter_manifest("PositionalOnly", false);
    let result = compare(&old, &new);
    let change = parameter_change(&result, "builder_requirement", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Breaking);

    let old = builder_parameter_manifest("PositionalOnly", false);
    let new = builder_parameter_manifest("PositionalOrKeyword", false);
    let result = compare(&old, &new);
    assert!(
        result
            .changes()
            .iter()
            .all(|change| change.rust_impact() != Impact::Breaking),
        "a kind-only builder transition must preserve the Rust interface"
    );
}

#[test]
fn uncertain_positional_kind_transition_requires_python_review() {
    let mut old = positional_parameter_manifest("PositionalOnly", false);
    let mut new = positional_parameter_manifest("PositionalOrKeyword", false);
    old["callables"][0]["signature_readable"] = false.into();
    new["callables"][0]["signature_readable"] = false.into();
    let result = compare(&old, &new);
    let change = parameter_change(&result, "calling_requirements", "value kind");
    assert_eq!(change.rust_impact(), Impact::None);
    assert_eq!(change.python_impact(), Impact::Review);
}

#[test]
fn additions_removals_renames_arguments_and_documentation_are_distinct() {
    let old = fixture();
    let mut new = old.clone();
    new["interfaces"][0]["docs"] = json!(["Updated documentation."]);
    let result = compare(&old, &new);
    category(&result, "documentation", Impact::None, Impact::None);
    assert!(!FailurePolicy::Review.rejects(&result));
    assert!(FailurePolicy::Any.rejects(&result));
    new = old.clone();
    new["interfaces"] = json!([]);
    category(
        &compare(&old, &new),
        "removal",
        Impact::Breaking,
        Impact::None,
    );
    category(
        &compare(&new, &old),
        "addition",
        Impact::Compatible,
        Impact::None,
    );
    new = old.clone();
    new["callables"][0]["rust_paths"] = json!(["api::renamed"]);
    category(
        &compare(&old, &new),
        "rename",
        Impact::Breaking,
        Impact::None,
    );
    new = old.clone();
    new["callables"][0]["parameters"].as_array_mut().unwrap().push(json!({"ordinal":1,"original_ordinal":1,"python_name":"extra","rust_name":"extra","kind":"KeywordOnly","has_default":false}));
    category(
        &compare(&old, &new),
        "required_argument_added",
        Impact::None,
        Impact::Breaking,
    );
    new["callables"][0]["parameters"][1]["has_default"] = true.into();
    category(
        &compare(&old, &new),
        "optional_argument_added",
        Impact::None,
        Impact::Compatible,
    );
}

#[test]
fn closed_enum_growth_wrapper_changes_and_lost_property_writes_are_not_plain_additions() {
    let mut old = fixture();
    old["enums"] = json!([{"python_path":"api.Mode", "rust_path":"api::Mode", "kind":"IntEnum", "string_backed":false,"variants":[{"python_name":"A","rust_name":"A","value_repr":"1","discriminant":"1"}], "aliases":[], "value_semantics":"named_enum", "repr":"i64", "ordered":true, "source":null}]);
    old["wrappers"] = json!([{"python_path":"api.Child", "rust_path":"api::Child", "direct_bases":["api.Base"], "ancestors":["api.Base"], "hierarchy_complete":true,"actual_supertraits":["api::BaseMethods"]}]);
    old["properties"] = json!([{"python_path":"api.Child.value", "getters":["api::Child::value"], "setters":["api::Child::set_value"], "mutable":true,"exposures":[]}]);
    let mut new = old.clone();
    new["enums"][0]["variants"]
        .as_array_mut()
        .unwrap()
        .push(json!({"python_name":"B","rust_name":"B","value_repr":"2","discriminant":"2"}));
    new["wrappers"][0]["actual_supertraits"] = json!([]);
    new["properties"][0]["mutable"] = false.into();
    let result = compare(&old, &new);
    category(&result, "enum_semantics", Impact::Breaking, Impact::Review);
    category(
        &result,
        "wrapper_inheritance",
        Impact::Breaking,
        Impact::Review,
    );
    category(
        &result,
        "property_access",
        Impact::Breaking,
        Impact::Breaking,
    );
}

#[test]
fn precision_loss_and_changed_winners_have_distinct_policy_effects() {
    let old = fixture();
    let mut new = old.clone();
    new["selected_model"] = "flat".into();
    new["generator_version"] = "future".into();
    let observations = compare(&old, &new);
    assert!(!FailurePolicy::Review.rejects(&observations));
    assert!(FailurePolicy::Any.rejects(&observations));
    new["precision"] = json!({"affected_positions":1, "omitted_targets":1, "fallbacks":[{"position":{"symbol":"api.keep","symbol_kind":"function","kind":{"kind":"return"}},"target":"api.Type","reason":"disabled"}]});
    let result = compare(&old, &new);
    category(&result, "precision_loss", Impact::Review, Impact::None);
    assert!(FailurePolicy::Review.rejects(&result));
    assert!(!FailurePolicy::Breaking.rejects(&result));
}

#[test]
fn policy_and_explicit_incompleteness_reject_before_changes() {
    for field in ["config", "roots", "features", "acquisition", "producer"] {
        let old = fixture();
        let mut new = old.clone();
        match field {
            "config" => new["requested"]["config"]["generate_docs"] = false.into(),
            "roots" => new["requested"]["roots"] = json!(["elsewhere"]),
            "features" => new["effective_features"] = json!(["numpy"]),
            "acquisition" => new["acquisition"]["complete"] = false.into(),
            _ => {
                new["producer"] = json!({"status":"recognized","source_complete":true,"representation_complete":false,"schema_sha256":"a".repeat(64)});
            }
        }
        let error = comparison::compare(&read(&old), &read(&new), &ComparisonOptions::default())
            .unwrap_err();
        assert_eq!(
            error.code(),
            if ["acquisition", "producer"].contains(&field) {
                "comparison_incomplete"
            } else {
                "comparison_incompatible"
            }
        );
    }
}

#[test]
fn reader_rejects_malformed_unknown_duplicate_and_inconsistent_inputs() {
    for mutation in 0..8 {
        let mut value = fixture();
        match mutation {
            0 => value["unexpected"] = true.into(),
            1 => value["interfaces"][0]["unexpected"] = true.into(),
            2 => {
                value["interfaces"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("signature");
            }
            3 => value["callables"][0]["parameters"][0]["kind"] = "future".into(),
            4 => value["precision"]["affected_positions"] = 1.into(),
            5 => value["rust"]["sha256"] = "A".repeat(64).into(),
            6 => value["producer"]["source_complete"] = true.into(),
            _ => {
                let item = value["interfaces"][0].clone();
                value["interfaces"].as_array_mut().unwrap().push(item);
            }
        }
        assert!(
            Manifest::from_slice(
                &serde_json::to_vec(&value).unwrap(),
                &ComparisonOptions::default()
            )
            .is_err(),
            "accepted mutation {mutation}"
        );
    }
    let duplicate = OLD.replacen(
        "\"generator_version\": \"0.6.0\"",
        "\"generator_version\": \"0.5.0\", \"generator_version\": \"0.6.0\"",
        1,
    );
    assert!(Manifest::from_slice(duplicate.as_bytes(), &ComparisonOptions::default()).is_err());
    let unknown = OLD.replacen(
        "\"generator_version\": \"0.6.0\"",
        "\"unexpected_field\": 3, \"generator_version\": \"0.6.0\"",
        1,
    );
    assert_eq!(
        Manifest::from_slice(unknown.as_bytes(), &ComparisonOptions::default())
            .unwrap_err()
            .code(),
        "comparison_invalid_manifest"
    );
}

#[test]
fn ordering_and_inclusive_resource_boundaries_are_deterministic() {
    let mut old = fixture();
    old["requested"]["roots"] = json!(["api", "other"]);
    let mut new = old.clone();
    new["requested"]["roots"] = json!(["other", "api"]);
    assert_eq!((compare(&old, &new).changes()).len(), 0);
    let bytes = OLD.as_bytes();
    assert!(
        Manifest::from_slice(
            bytes,
            &ComparisonOptions::default().with_max_input_bytes(bytes.len())
        )
        .is_ok()
    );
    assert_eq!(
        Manifest::from_slice(
            bytes,
            &ComparisonOptions::default().with_max_input_bytes(bytes.len() - 1)
        )
        .unwrap_err()
        .code(),
        "comparison_input_limit"
    );
    assert_eq!(
        Manifest::from_slice(bytes, &ComparisonOptions::default().with_max_nodes(0))
            .unwrap_err()
            .code(),
        "comparison_node_limit"
    );
    let old = read(&fixture());
    let new = read(&serde_json::from_str(NEW).unwrap());
    let result = comparison::compare(&old, &new, &ComparisonOptions::default()).unwrap();
    let length = result.json(FailurePolicy::Breaking).unwrap().bytes().len();
    assert!(
        comparison::compare(
            &old,
            &new,
            &ComparisonOptions::default().with_max_output_bytes(length)
        )
        .is_ok()
    );
    assert_eq!(
        comparison::compare(
            &old,
            &new,
            &ComparisonOptions::default().with_max_output_bytes(length - 1)
        )
        .unwrap_err()
        .code(),
        "comparison_output_limit"
    );
    assert_eq!(
        comparison::compare(
            &old,
            &new,
            &ComparisonOptions::default().with_max_changes(0)
        )
        .unwrap_err()
        .code(),
        "comparison_change_limit"
    );
}

#[test]
fn comparison_reader_accepts_exact_integral_numeric_spellings_only() {
    for token in ["2.0", "2e0", "20e-1"] {
        let input = OLD.replacen("\"bytes\": 200", &format!("\"bytes\": {token}"), 1);
        assert!(
            Manifest::from_slice(input.as_bytes(), &ComparisonOptions::default()).is_ok(),
            "{token}"
        );
    }
    for token in [
        "2.5",
        "2.0000000000000001",
        "-2.0",
        "18446744073709551616.0",
    ] {
        let input = OLD.replacen("\"bytes\": 200", &format!("\"bytes\": {token}"), 1);
        assert!(
            Manifest::from_slice(input.as_bytes(), &ComparisonOptions::default()).is_err(),
            "{token}"
        );
    }
}

#[test]
fn actual_writer_outputs_are_readable_with_builders_and_all_surfaces() {
    let schema: pyo3_bindgen_engine::SchemaIr = serde_json::from_value(json!({"modules":[{"name":"actual","is_package":false,"functions":[{"name":"actual.keep","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"int","has_default":true}],"return_type":"int"}],"enums":[{"name":"actual.Mode","kind":"IntEnum","variants":[{"py_name":"A","value_repr":"1"}]}],"classes":[{"name":"actual.Class","methods":[],"properties":[]}]}]})).unwrap();
    for builders in [false, true] {
        let codegen = || {
            Codegen::default()
                .with_selection(SelectionOptions::new(["actual"]))
                .unwrap()
                .with_generation_options(GenerationOptions::default().with_call_builders(builders))
                .modules_from_ir(schema.clone())
                .unwrap()
        };
        let in_memory = codegen().generate_artifact_with_selection().unwrap();
        let coordinated = codegen()
            .generate_artifact_with_selection_output(SelectionOutputOptions::default())
            .unwrap();
        for bytes in [
            in_memory.manifest_artifact().bytes(),
            coordinated.selected().manifest_artifact().bytes(),
        ] {
            let manifest = Manifest::from_slice(bytes, &ComparisonOptions::default()).unwrap();
            assert_eq!(
                (comparison::compare(&manifest, &manifest, &ComparisonOptions::default())
                    .unwrap()
                    .changes())
                .len(),
                0
            );
        }
    }
}

#[test]
fn unreadable_writer_signatures_make_parameter_changes_uncertain() {
    let readable = writer_manifest("def keep(value):\n    return value\n");
    let unreadable = writer_manifest(
        "def keep(*args, **kwargs):\n    return args, kwargs\nkeep.__signature__ = 'unreadable'\n",
    );
    assert_eq!(readable["callables"][0]["signature_readable"], true);
    assert_eq!(unreadable["callables"][0]["signature_readable"], false);
    assert!(
        unreadable["callables"][0]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .all(|parameter| parameter["kind"] == "synthetic"
                && parameter["original_ordinal"].is_null())
    );

    for (old, new) in [(&readable, &unreadable), (&unreadable, &readable)] {
        let result = compare(old, new);
        category(
            &result,
            "calling_requirements",
            Impact::Review,
            Impact::Review,
        );
        assert!(
            result
                .changes()
                .iter()
                .filter(|change| [
                    "required_argument_added",
                    "optional_argument_added",
                    "argument_removed",
                    "argument_renamed",
                    "default_presence",
                ]
                .contains(&change.category()))
                .all(|change| change.python_impact() != Impact::Breaking),
            "unreadable parameters must not create definite Python breaks: {:?}",
            result.changes()
        );
        assert!(result.changes().iter().any(|change| {
            change.category() == "signature" && change.rust_impact() == Impact::Breaking
        }));
    }
}

#[test]
fn readable_required_argument_addition_remains_python_breaking() {
    let old = writer_manifest("def keep(value):\n    return value\n");
    let new = writer_manifest("def keep(value, extra):\n    return value, extra\n");
    assert_eq!(old["callables"][0]["signature_readable"], true);
    assert_eq!(new["callables"][0]["signature_readable"], true);
    category(
        &compare(&old, &new),
        "required_argument_added",
        Impact::None,
        Impact::Breaking,
    );
}

#[test]
fn retained_ir_and_builder_corpora_roundtrip_through_the_independent_reader() {
    for source in [
        include_str!("fixtures/selection/references.json"),
        include_str!("fixtures/selection/retention.json"),
        include_str!("fixtures/call_builders/schema.json"),
        include_str!("fixtures/call_builders/names.json"),
        include_str!("fixtures/call_builders/hierarchy.json"),
    ] {
        let schema: pyo3_bindgen_engine::SchemaIr = serde_json::from_str(source).unwrap();
        let roots: Vec<_> = schema
            .modules
            .iter()
            .map(|module| module.name.clone())
            .collect();
        for builders in [false, true] {
            let selected = Codegen::default()
                .with_selection(SelectionOptions::new(roots.clone()))
                .unwrap()
                .with_generation_options(GenerationOptions::default().with_call_builders(builders))
                .modules_from_ir(schema.clone())
                .unwrap()
                .generate_artifact_with_selection_output(
                    SelectionOutputOptions::default()
                        .with_analysis(AnalysisOutputOptions::default()),
                )
                .unwrap_or_else(|failure| {
                    panic!("roots={roots:?}, builders={builders}: {failure:?}")
                });
            let manifest = Manifest::from_slice(
                selected.selected().manifest_artifact().bytes(),
                &ComparisonOptions::default(),
            )
            .unwrap();
            assert_eq!(
                (comparison::compare(&manifest, &manifest, &ComparisonOptions::default())
                    .unwrap()
                    .changes())
                .len(),
                0
            );
        }
    }
}

#[test]
fn collection_permutations_and_policy_sets_have_stable_result_bytes() {
    let mut old = fixture();
    let mut second = old["interfaces"][0].clone();
    second["path"] = "api::second".into();
    old["interfaces"].as_array_mut().unwrap().push(second);
    let mut new = old.clone();
    for item in new["interfaces"].as_array_mut().unwrap() {
        item["signature"] = "pub fn altered()".into();
    }
    let first = compare(&old, &new).json(FailurePolicy::Breaking).unwrap();
    old["interfaces"].as_array_mut().unwrap().reverse();
    new["interfaces"].as_array_mut().unwrap().reverse();
    assert_eq!(
        first.bytes(),
        compare(&old, &new)
            .json(FailurePolicy::Breaking)
            .unwrap()
            .bytes()
    );
}
