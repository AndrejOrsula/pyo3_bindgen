#![allow(clippy::unwrap_used)]
use pyo3::ffi::Py_IsInitialized;
use pyo3_bindgen_engine::analysis::{AnalysisOutputOptions, PrecisionPolicy};
use pyo3_bindgen_engine::selection::{
    ProducerAssessment, ReferencedTypes, SelectionOptions, SelectionOutputOptions,
};
use pyo3_bindgen_engine::{Codegen, SchemaIr};
use serde_json::{Value, json};

fn generator() -> Codegen {
    let schema: SchemaIr = serde_json::from_value(json!({"modules":[{
        "name":"selected", "is_package":false,
        "classes":[{"name":"selected.Item"}],
        "functions":[{"name":"selected.keep","kind":"Function","return_type":"selected.Item"}]
    }]}))
    .unwrap();
    Codegen::default()
        .with_selection(
            SelectionOptions::new(["selected.keep"])
                .with_referenced_types(ReferencedTypes::Dynamic),
        )
        .unwrap()
        .modules_from_ir(schema)
        .unwrap()
}

#[test]
fn combined_output_preserves_semantics_and_analysis_bytes_without_python() {
    assert_eq!(
        // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
        unsafe { Py_IsInitialized() },
        0,
        "external-IR output must not initialize Python"
    );
    let standalone = generator().generate_artifact_with_selection().unwrap();
    let analysis = generator()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let bundle = generator()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_analysis(AnalysisOutputOptions::default()),
        )
        .unwrap();
    assert_eq!(
        // SAFETY: `Py_IsInitialized` is a read-only CPython query with no pointer arguments.
        unsafe { Py_IsInitialized() },
        0,
        "external-IR output must not initialize Python"
    );
    assert_eq!(
        bundle.selected().generated().artifact.bytes(),
        standalone.generated().artifact.bytes()
    );
    assert_eq!(
        bundle.selected().generated().report,
        standalone.generated().report
    );
    assert_eq!(
        bundle.analysis_artifact().unwrap().bytes(),
        analysis.sidecar().bytes()
    );
    assert_eq!(
        standalone.manifest().producer(),
        Some(&ProducerAssessment::default())
    );
    let current: Value =
        serde_json::from_slice(bundle.selected().manifest_artifact().bytes()).unwrap();
    let original: Value = serde_json::from_slice(standalone.manifest_artifact().bytes()).unwrap();
    assert_eq!(current["producer"]["status"], "not_supplied");
    assert_eq!(current, original);
    let (_, explanations, assessment, sidecar) = bundle.into_parts();
    assert!(explanations.is_some() && assessment.is_none() && sidecar.is_some());
}

#[test]
fn producer_assessments_are_separate_bounded_and_wire_validated() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../schemas/semantic_manifest.json")).unwrap();
    let validator = jsonschema::validator_for(&wire).unwrap();
    let assessments = [
        ProducerAssessment::default(),
        ProducerAssessment::absent(),
        ProducerAssessment::invalid(),
        ProducerAssessment::schema_mismatch(),
        ProducerAssessment::recognized(false, true, "ab".repeat(32)).unwrap(),
        ProducerAssessment::recognized(true, false, "cd".repeat(32)).unwrap(),
        ProducerAssessment::recognized(true, true, "ef".repeat(32)).unwrap(),
    ];
    let mut identity = None;
    for assessment in assessments {
        let output = generator()
            .generate_artifact_with_selection_output(
                SelectionOutputOptions::default().with_producer(assessment.clone()),
            )
            .unwrap();
        assert!(output.selected().manifest().complete());
        assert_eq!(output.selected().manifest().producer(), Some(&assessment));
        assert!(output.analysis().is_none() && output.analysis_artifact().is_none());
        let operation = output.selected().generated().report.operation_id.clone();
        if let Some(expected) = &identity {
            assert_eq!(&operation, expected);
        } else {
            identity = Some(operation);
        }
        let value: Value =
            serde_json::from_slice(output.selected().manifest_artifact().bytes()).unwrap();
        validator.validate(&value).unwrap();
        let mut bad = value.clone();
        bad["producer"]["unexpected"] = json!(1);
        assert!(!validator.is_valid(&bad));
        let mut bad = value;
        bad["producer"]["source_complete"] = if assessment.status() == "recognized" {
            Value::Null
        } else {
            json!(true)
        };
        assert!(!validator.is_valid(&bad));
    }
    for digest in [
        String::new(),
        "ff".repeat(31),
        "FF".repeat(32),
        "gg".repeat(32),
    ] {
        assert!(ProducerAssessment::recognized(true, true, digest).is_err());
    }
}

#[test]
fn precision_and_analysis_bounds_reject_the_entire_bundle() {
    let failure = generator()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_precision(PrecisionPolicy::new(0)),
        )
        .unwrap_err();
    assert_eq!(failure.code(), "precision_limit_exceeded");
    assert!(failure.precision_failure().is_some());
    assert_eq!((failure.report().outputs).len(), 0);
    let failure = generator()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default()
                .with_analysis(AnalysisOutputOptions::default().with_max_bytes(0)),
        )
        .unwrap_err();
    assert_eq!(failure.code(), "analysis_byte_limit_exceeded");
    assert_eq!(failure.analysis_byte_limit_exceeded().unwrap().limit(), 0);
    let accepted = generator()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_precision(PrecisionPolicy::new(1)),
        )
        .unwrap();
    assert!(accepted.assessment().is_some());
    assert!(accepted.analysis_artifact().is_none());
    let failure = Codegen::default()
        .generate_artifact_with_selection_output(SelectionOutputOptions::default())
        .unwrap_err();
    assert!(
        failure
            .generation_error()
            .unwrap()
            .to_string()
            .contains("requires with_selection")
    );
}
#[test]
fn short_ir_callables_keep_each_owner_and_inherited_parameter_observations() {
    let schema = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "short_calls",
            "is_package": false,
            "classes": [
                {
                    "name": "short_calls.A",
                    "methods": [{
                        "name": "keep",
                        "kind": { "Method": { "method_type": "Instance" } },
                        "params": [
                            { "name": "self", "kind": "PositionalOrKeyword" },
                            {
                                "name": "value",
                                "kind": "PositionalOrKeyword",
                                "annotation": "int",
                                "has_default": true
                            }
                        ],
                        "return_type": "int"
                    }]
                },
                {
                    "name": "short_calls.B",
                    "methods": [{
                        "name": "keep",
                        "kind": { "Method": { "method_type": "Instance" } },
                        "params": [
                            { "name": "self", "kind": "PositionalOrKeyword" },
                            {
                                "name": "value",
                                "kind": "PositionalOrKeyword",
                                "annotation": "str"
                            },
                            {
                                "name": "extra",
                                "kind": "KeywordOnly",
                                "annotation": "str"
                            }
                        ],
                        "return_type": "str"
                    }]
                },
                {
                    "name": "short_calls.Child",
                    "base_classes": ["short_calls.A"]
                }
            ]
        }]
    }))
    .unwrap();
    let output = Codegen::default()
        .with_selection(SelectionOptions::new(["short_calls"]))
        .unwrap()
        .with_generation_options(
            pyo3_bindgen_engine::GenerationOptions::default().with_call_builders(true),
        )
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_analysis(AnalysisOutputOptions::default()),
        )
        .unwrap();
    let manifest: Value =
        serde_json::from_slice(output.selected().manifest_artifact().bytes()).unwrap();
    for (name, count, default) in [
        ("short_calls.A.keep", 2, true),
        ("short_calls.B.keep", 3, false),
    ] {
        let callable = manifest["callables"]
            .as_array()
            .unwrap()
            .iter()
            .find(|callable| callable["python_path"] == name)
            .unwrap();
        assert_eq!(
            callable["parameters"].as_array().unwrap().len(),
            count,
            "{name}"
        );
        assert_eq!(callable["parameters"][1]["has_default"], default, "{name}");
    }
    let child = manifest["wrappers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|wrapper| wrapper["python_path"] == "short_calls.Child")
        .unwrap();
    assert_eq!(child["direct_bases"], serde_json::json!(["short_calls.A"]));
}
