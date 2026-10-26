use pyo3_bindgen_engine::{
    Codegen, GenerationReport, GenerationReportDocument, ModuleIr, SchemaIr,
};
use serde_json::Value;
use std::collections::BTreeSet;

fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("schema object")
        .keys()
        .map(String::as_str)
        .collect()
}

fn checked_report_schema() -> Value {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../schemas/generation_report.json"
    )))
    .expect("checked report schema is JSON")
}

#[test]
fn checked_report_schema_tracks_the_serialized_dto() {
    let schema = checked_report_schema();
    assert_eq!(
        schema["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );

    let generated = Codegen::default()
        .modules_from_ir(SchemaIr {
            modules: vec![ModuleIr {
                name: "report_schema".to_owned(),
                docstring: None,
                is_package: false,
                classes: vec![],
                enums: vec![],
                functions: vec![],
                properties: vec![],
                submodules: vec![],
                prelude: vec![],
                imports: vec![],
                type_vars: vec![],
            }],
        })
        .expect("report schema fixture must register")
        .generate_with_report()
        .expect("report schema fixture must generate");
    let report = serde_json::to_value(generated.report).expect("generated report must serialize");

    assert_eq!(
        keys(&report),
        keys(&schema["properties"]),
        "serialized report keys must match the checked schema properties"
    );
    assert_eq!(
        report["complete"], true,
        "generated report must be complete"
    );
    let operation_id = report["operation_id"]
        .as_str()
        .expect("generated report operation ID must be a string");
    assert!(
        operation_id.starts_with("op:fnv1a64:"),
        "report operation ID must use the FNV-1a format: {operation_id}"
    );
    assert_eq!(
        operation_id.len(),
        "op:fnv1a64:".len() + 16,
        "report operation ID must contain a 64-bit hash"
    );

    let required = schema["required"]
        .as_array()
        .expect("checked schema required field list must be an array")
        .iter()
        .map(|item| {
            item.as_str()
                .expect("required schema field must be a string")
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        required,
        BTreeSet::from(["diagnostics", "generator", "modules", "outputs", "python",]),
        "the checked schema must require the report's stable core fields"
    );
    assert!(
        schema["properties"]["operation_id"]["pattern"]
            .as_str()
            .expect("operation ID schema pattern must be a string")
            .contains("unavailable"),
        "schema must allow the unavailable operation-ID form"
    );
    assert_eq!(
        serde_json::to_value(GenerationReport::empty()).expect("empty report must serialize")["complete"],
        false,
        "an empty report must not claim complete generation"
    );
}

#[test]
fn serialized_report_document_extensions_validate_with_draft_2020_12() {
    let mut document = GenerationReportDocument::new(GenerationReport::empty());
    document.extensions.insert(
        "future_field".to_owned(),
        serde_json::json!({"producer": "fixture", "revision": 2}),
    );
    let serialized = serde_json::to_value(document).expect("report document should serialize");
    let validator = jsonschema::draft202012::new(&checked_report_schema())
        .expect("checked report schema should compile independently");

    assert!(
        validator.is_valid(&serialized),
        "serialized report extension must validate: {serialized}"
    );
}

#[test]
fn observed_analysis_report_identity_validates_without_accepting_future_versions() {
    let schema: SchemaIr =
        serde_json::from_str(r#"{"modules":[{"name":"analyzed_report","is_package":false}]}"#)
            .expect("analysis report fixture must parse");
    let analyzed = Codegen::default()
        .modules_from_ir(schema)
        .expect("analysis report fixture must register")
        .generate_artifact_with_analysis()
        .expect("analysis report fixture must generate");
    let mut report =
        serde_json::to_value(&analyzed.generated().report).expect("analysis report must serialize");
    let validator = jsonschema::draft202012::new(&checked_report_schema())
        .expect("checked report schema must compile");
    assert!(
        validator.is_valid(&report),
        "observed analysis report must satisfy the checked schema: {report}"
    );
    assert!(
        report["operation_id"]
            .as_str()
            .expect("analysis report operation ID must be a string")
            .starts_with("op:"),
        "analysis report must use the canonical operation identity"
    );
    for invalid in [
        "op-bad:fnv1a64:0123456789abcdef",
        "fnv1a64:0123456789abcdef",
        "op:fnv1a64:0123456789ABCDEf",
        "op:fnv1a64:0",
    ] {
        report["operation_id"] = Value::String(invalid.into());
        assert!(!validator.is_valid(&report), "accepted {invalid}");
    }
}

#[test]
fn hand_authored_report_corpus_matches_the_checked_schema() {
    let validator = jsonschema::draft202012::new(&checked_report_schema())
        .expect("checked report schema should compile independently");
    let cases = [
        (
            "valid_populated_report",
            include_str!("fixtures/report_schema/valid_populated_report.json"),
            true,
        ),
        (
            "valid_root_extension",
            include_str!("fixtures/report_schema/valid_root_extension.json"),
            true,
        ),
        (
            "invalid_nested_generator_extension",
            include_str!("fixtures/report_schema/invalid_nested_generator_extension.json"),
            false,
        ),
        (
            "invalid_nested_module_extension",
            include_str!("fixtures/report_schema/invalid_nested_module_extension.json"),
            false,
        ),
    ];

    for (name, raw, expected_valid) in cases {
        let instance: Value = serde_json::from_str(raw).expect("report fixture is JSON");
        assert_eq!(
            validator.is_valid(&instance),
            expected_valid,
            "report corpus case {name} has an unexpected schema result"
        );
    }
}
