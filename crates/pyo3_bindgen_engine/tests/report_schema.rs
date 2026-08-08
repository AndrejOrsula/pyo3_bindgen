use pyo3_bindgen_engine::{Codegen, ModuleIr, SchemaIr};
use std::collections::BTreeSet;

fn keys(value: &serde_json::Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("schema object")
        .keys()
        .map(String::as_str)
        .collect()
}

#[test]
fn checked_report_schema_tracks_the_serialized_dto() {
    let schema: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../schemas/generation_report.json"
    )))
    .expect("checked report schema is JSON");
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
        .unwrap()
        .generate_with_report()
        .unwrap();
    let report = serde_json::to_value(generated.report).unwrap();

    assert_eq!(keys(&report), keys(&schema["properties"]));
    assert_eq!(report["complete"], true);
    let operation_id = report["operation_id"].as_str().unwrap();
    assert!(operation_id.starts_with("op:fnv1a64:"));
    assert_eq!(operation_id.len(), "op:fnv1a64:".len() + 16);

    let required = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        required,
        BTreeSet::from(["diagnostics", "generator", "modules", "outputs", "python",])
    );
    assert!(schema["properties"]["operation_id"]["pattern"]
        .as_str()
        .unwrap()
        .contains("unavailable"));
    assert_eq!(
        serde_json::to_value(pyo3_bindgen_engine::GenerationReport::empty()).unwrap()["complete"],
        false
    );
}
