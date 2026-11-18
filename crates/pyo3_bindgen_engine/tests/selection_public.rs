#![allow(clippy::unwrap_used)]
use pyo3::ffi::Py_IsInitialized;
use pyo3_bindgen_engine::selection::{ReferencedTypes, SelectionOptions};
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions, SchemaIr};
use serde_json::Value;
use sha2::{Digest, Sha256};

fn schema() -> SchemaIr {
    serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "selected",
            "is_package": false,
            "classes": [{ "name": "selected.Item" }],
            "functions": [
                {
                    "name": "selected.keep",
                    "kind": "Function",
                    "params": [{
                        "name": "value",
                        "annotation": "selected.Item",
                        "kind": "PositionalOrKeyword"
                    }],
                    "return_type": "selected.Item"
                },
                {
                    "name": "selected.omit",
                    "kind": "Function",
                    "return_type": "int"
                }
            ]
        }]
    }))
    .unwrap()
}

fn generator() -> Codegen {
    Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .generate_provenance(false)
            .build(),
    )
}

#[test]
fn public_selection_returns_bound_manifest_without_initializing_python() {
    assert_eq!(
        // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
        unsafe { Py_IsInitialized() },
        0,
        "external-IR selection must not initialize Python"
    );
    let output = generator()
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    assert_eq!(
        // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
        unsafe { Py_IsInitialized() },
        0,
        "external-IR selection must not initialize Python"
    );
    let rust = output.generated().artifact.contents();
    assert!(rust.contains("pub fn keep"));
    assert!(!rust.contains("pub fn omit"));
    assert!(rust.contains("struct Item"));
    assert_eq!(output.manifest().roots(), ["selected.keep"]);
    assert_eq!(
        output.manifest().referenced_types(),
        ReferencedTypes::Include
    );
    assert_eq!(
        output.manifest().rust_bytes(),
        output.generated().artifact.len()
    );
    assert_eq!(
        output.manifest().operation_id(),
        output.generated().report.operation_id.as_deref()
    );
    assert!(output.manifest().complete());
    let document: Value = serde_json::from_slice(output.manifest_artifact().bytes()).unwrap();
    validate_manifest(&document);
    assert_eq!(
        output.manifest().rust_sha256(),
        format!("{:x}", Sha256::digest(output.generated().artifact.bytes()))
    );
    assert_eq!(document["rust"]["bytes"], rust.len());
}

#[test]
fn selected_overloads_keep_ordinary_callable_parameters_and_all_rust_surfaces() {
    let schema: SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "selected",
            "is_package": false,
            "functions": [{
                "name": "selected.choose",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "annotation": "int",
                    "kind": "PositionalOrKeyword"
                }],
                "return_type": "int"
            }]
        }]
    }))
    .unwrap();
    let schema_bytes = serde_json::to_vec(&schema).unwrap();
    let extension = serde_json::json!({
        "pyo3_bindgen.overloads": {
            "schema_identity": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": format!("{:x}", Sha256::digest(&schema_bytes)),
                "bytes": schema_bytes.len()
            },
            "groups": [{
                "path": "selected.choose",
                "kind": "Function",
                "signatures": [
                    {
                        "parameters": [{
                            "name": "text",
                            "kind": "positional_or_keyword",
                            "annotation": "str",
                            "has_default": false
                        }],
                        "return_type": "str"
                    },
                    {
                        "parameters": [{
                            "name": "flag",
                            "kind": "positional_or_keyword",
                            "annotation": "bool",
                            "has_default": false
                        }],
                        "return_type": "bool"
                    }
                ]
            }]
        }
    });
    let metadata = pyo3_bindgen_engine::ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extension).unwrap(),
    )
    .unwrap();
    let output = Codegen::new(Config::default())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_external_ir_metadata(metadata)
        .unwrap()
        .with_selection(SelectionOptions::new(["selected.choose"]))
        .unwrap()
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let document: Value = serde_json::from_slice(output.manifest_artifact().bytes()).unwrap();
    let callable = document["callables"]
        .as_array()
        .unwrap()
        .iter()
        .find(|callable| callable["python_path"] == "selected.choose")
        .unwrap();
    // Pin every serialized `PythonParameter` field of the ordinary signature, not of an
    // overload signature.
    assert_eq!(
        callable["parameters"],
        serde_json::json!([{
            "ordinal": 0,
            "original_ordinal": 0,
            "python_name": "value",
            "rust_name": "p_value",
            "kind": "PositionalOrKeyword",
            "has_default": false
        }])
    );
    assert_eq!(callable["rust_paths"].as_array().unwrap().len(), 3);
    assert_eq!(callable["exposures"], serde_json::json!(["module"]));
    assert!(
        callable["rust_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "selected::choose")
    );
    assert!(
        callable["rust_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "selected::choose_overload_1")
    );
    assert!(
        callable["rust_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "selected::choose_overload_2")
    );
}

fn validate_manifest(document: &Value) {
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/semantic_manifest.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors = validator
        .iter_errors(document)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn dynamic_selection_counts_positions_and_keeps_historical_analysis_closed() {
    use pyo3_bindgen_engine::analysis::{AnalysisOutputOptions, PrecisionPolicy};
    let generator = generator()
        .with_selection(
            SelectionOptions::new(["selected.keep"])
                .with_referenced_types(ReferencedTypes::Dynamic),
        )
        .unwrap()
        .modules_from_ir(schema())
        .unwrap();
    let selected = generator
        .clone()
        .generate_artifact_with_selection()
        .unwrap();
    assert_eq!(selected.manifest().affected_positions(), 2);
    assert_eq!(selected.manifest().omitted_targets(), 1);
    assert!(
        !selected
            .generated()
            .artifact
            .contents()
            .contains("struct Item")
    );
    assert!(selected.generated().artifact.contents().contains("PyAny"));
    let document: Value = serde_json::from_slice(selected.manifest_artifact().bytes()).unwrap();
    validate_manifest(&document);
    assert_eq!(
        document["precision"]["fallbacks"].as_array().unwrap().len(),
        2
    );
    let analyzed = generator
        .clone()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert_eq!(
        analyzed.analyzed().generated().artifact.bytes(),
        selected.generated().artifact.bytes()
    );
    assert_eq!(
        analyzed.analyzed().generated().report.operation_id,
        selected.generated().report.operation_id
    );
    let document: Value = serde_json::from_slice(analyzed.sidecar().bytes()).unwrap();
    let historical: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    jsonschema::validator_for(&historical)
        .unwrap()
        .validate(&document)
        .unwrap();
    assert!(!analyzed.sidecar().contents().contains("not_selected"));
    assert!(!analyzed.sidecar().contents().contains("affected_positions"));
    // Historical policy still assesses lowering fallback positions independently.
    let accepted = generator
        .clone()
        .generate_artifact_with_precision(PrecisionPolicy::new(2))
        .unwrap();
    assert_eq!(
        accepted.analyzed().generated().artifact.bytes(),
        selected.generated().artifact.bytes()
    );
    let rejected = generator
        .generate_artifact_with_precision(PrecisionPolicy::new(0))
        .unwrap_err();
    assert_eq!(rejected.code(), "precision_limit_exceeded");
}

#[test]
fn root_permutations_and_duplicates_have_identical_artifacts_manifests_and_identity() {
    for builders in [false, true] {
        let generate = |roots: Vec<&str>| {
            generator()
                .with_generation_options(GenerationOptions::new().with_call_builders(builders))
                .with_selection(SelectionOptions::new(roots))
                .unwrap()
                .modules_from_ir(schema())
                .unwrap()
                .generate_artifact_with_selection()
                .unwrap()
        };
        let first = generate(vec!["selected.keep", "selected.omit"]);
        let second = generate(vec!["selected.omit", "selected.keep", "selected.omit"]);
        assert_eq!(
            first.manifest_artifact().bytes(),
            second.manifest_artifact().bytes()
        );
        assert_eq!(
            first.generated().artifact.bytes(),
            second.generated().artifact.bytes()
        );
        assert_eq!(
            first.generated().report.operation_id,
            second.generated().report.operation_id
        );
        assert!(first.manifest().operation_id().unwrap().starts_with("op:"));
        assert!(!first.manifest_artifact().bytes().ends_with(b"\n"));
        let (generated, manifest, wire) = first.into_parts();
        assert_eq!(manifest.rust_bytes(), generated.artifact.len());
        validate_manifest(&serde_json::from_slice(wire.bytes()).unwrap());
    }
}

#[test]
fn roots_and_activation_fail_explicitly_without_publishing() {
    let error = generator()
        .modules_from_ir(schema())
        .unwrap()
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("must precede source registration")
    );
    let error = generator()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection_detailed()
        .unwrap_err();
    assert!(error.to_string().contains("requires with_selection"));
    for roots in [
        vec![],
        vec![""],
        vec!["selected.*"],
        vec!["selected.no_such_member"],
        vec!["selected::keep"],
    ] {
        let error = generator()
            .with_selection(SelectionOptions::new(roots))
            .unwrap()
            .modules_from_ir(schema())
            .unwrap()
            .generate_artifact_with_selection_detailed()
            .unwrap_err();
        assert!(error.to_string().contains("select"), "{error}");
        assert_eq!((error.report().outputs).len(), 0);
    }
    let error = Codegen::new(Config::builder().generate_functions(false).build())
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection_detailed()
        .unwrap_err();
    assert!(error.to_string().contains("DisabledRoot"), "{error}");
    assert!(
        error
            .report()
            .operation_id
            .as_deref()
            .unwrap()
            .starts_with("op:")
    );
}

#[test]
fn existing_terminals_share_selected_surface_and_keep_generation_without_selection() {
    let ordinary = generator()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(ordinary.artifact.contents().contains("pub fn omit"));
    assert!(
        ordinary
            .report
            .operation_id
            .as_deref()
            .unwrap()
            .starts_with("op:")
    );
    let selected = generator()
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap();
    let plain = selected.clone().generate_artifact_with_report().unwrap();
    let detailed = selected.clone().generate_artifact_with_selection().unwrap();
    assert_eq!(
        plain.artifact.bytes(),
        detailed.generated().artifact.bytes()
    );
    assert_eq!(
        plain.report.operation_id,
        detailed.generated().report.operation_id
    );
    let tokens = selected.generate_with_report().unwrap();
    assert_eq!(tokens.report.operation_id, plain.report.operation_id);
    assert_eq!(
        pyo3_bindgen_engine::RustArtifact::from_tokens(tokens.tokens)
            .unwrap()
            .bytes(),
        plain.artifact.bytes()
    );
}

#[test]
fn ordinary_selected_terminal_keeps_rust_bytes_within_a_tight_output_budget() {
    let baseline = generator()
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let budget = pyo3_bindgen_engine::GenerationBudget {
        max_output_bytes: baseline.artifact.len() + 32,
        ..pyo3_bindgen_engine::GenerationBudget::default()
    };
    let selected = generator()
        .with_budget(budget)
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(selected.artifact.bytes(), baseline.artifact.bytes());
}

#[test]
fn manifest_schema_covers_enums_properties_aliases_and_builders_and_rejects_extensions() {
    let mut input = serde_json::to_value(schema()).unwrap();
    input["modules"][0]["classes"][0]["properties"] = serde_json::json!([
        {"name":"value", "py_type":"int", "readonly":false}
    ]);
    input["modules"][0]["enums"] = serde_json::json!([
        {"name":"selected.Kind", "kind":"IntEnum", "variants":[{"py_name":"FIRST","value_repr":"1"}],
         "aliases":[{"py_name":"ALIAS","target_py_name":"FIRST","value_repr":"1"}]}
    ]);
    input["modules"][0]["imports"] =
        serde_json::json!([{ "origin":"selected.Item", "target":"selected.Alias" }]);
    input["modules"][0]["prelude"] = serde_json::json!(["Item", "keep", "Kind", "Alias"]);
    input["modules"][0]["type_vars"] = serde_json::json!(["selected.T"]);
    let input: SchemaIr = serde_json::from_value(input).unwrap();
    let output = generator()
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .with_selection(SelectionOptions::new(["selected"]))
        .unwrap()
        .modules_from_ir(input)
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let document: Value = serde_json::from_slice(output.manifest_artifact().bytes()).unwrap();
    validate_manifest(&document);
    for field in [
        "enums",
        "properties",
        "wrappers",
        "callables",
        "builders",
        "exports",
        "aliases",
    ] {
        assert!(!document[field].as_array().unwrap().is_empty(), "{field}");
    }
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/semantic_manifest.json")).unwrap();
    let reader = jsonschema::validator_for(&schema).unwrap();
    for target in [
        "",
        "/requested",
        "/rust",
        "/acquisition",
        "/interfaces/0",
        "/enums/0/source",
        "/builders/0",
        "/selection",
        "/precision",
    ] {
        let mut altered = document.clone();
        altered
            .pointer_mut(target)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert("future_extension".into(), true.into());
        assert!(
            reader.validate(&altered).is_err(),
            "accepted unknown field at {target}"
        );
    }
}

#[test]
fn bounded_source_identity_is_part_of_the_manifest_wire_contract() {
    let input = serde_json::to_vec(&schema()).unwrap();
    let identity = format!("sha256:{:x}", Sha256::digest(&input));
    let context = pyo3_bindgen_engine::ExternalIrSourceContext::bounded(
        identity.clone(),
        input.len(),
        input.len(),
        "fixture",
    )
    .unwrap();
    let selected = generator()
        .with_selection(SelectionOptions::new(["selected.keep"]))
        .unwrap()
        .modules_from_ir_with_source_context(schema(), context)
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let document: Value = serde_json::from_slice(selected.manifest_artifact().bytes()).unwrap();
    validate_manifest(&document);
    assert_eq!(document["source"]["transport_sha256"], identity);
    assert_eq!(document["source"]["transport_bytes"], input.len());
}

#[test]
fn public_root_budget_counts_duplicates_before_canonicalization() {
    let budget = pyo3_bindgen_engine::GenerationBudget {
        max_model_nodes: 64,
        ..pyo3_bindgen_engine::GenerationBudget::default()
    };
    let error = generator()
        .with_budget(budget)
        .with_selection(SelectionOptions::new(vec!["selected.keep"; 1000]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap_err();
    assert!(
        matches!(error, pyo3_bindgen_engine::PyBindgenError::ResourceLimitExceeded(ref evidence)
        if evidence.kind == pyo3_bindgen_engine::ResourceKind::ModelNodes && evidence.limit == 64)
    );
}

#[test]
fn selection_replacement_before_registration_and_wire_header_are_stable() {
    let selected = generator()
        .with_selection(SelectionOptions::new(["selected.missing"]))
        .unwrap()
        .with_selection(SelectionOptions::new(["selected.omit"]))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    assert_eq!(selected.manifest().roots(), ["selected.omit"]);
    assert!(
        !selected
            .generated()
            .artifact
            .contents()
            .contains("pub fn keep")
    );
    let wire = selected.manifest_artifact().contents();
    assert!(wire.starts_with("{\"generator_version\":"));
    let mut cursor = 0;
    for field in [
        "requested",
        "selected_model",
        "effective_features",
        "acquisition",
        "producer",
        "source",
        "operation_id",
        "rust",
        "interfaces",
        "wrappers",
        "enums",
        "properties",
        "callables",
        "builders",
        "exports",
        "aliases",
        "selection",
        "precision",
    ] {
        let offset = wire[cursor..].find(&format!("\"{field}\":")).unwrap();
        cursor += offset + field.len() + 3;
    }
    let document: Value = serde_json::from_str(wire).unwrap();
    validate_manifest(&document);
}
