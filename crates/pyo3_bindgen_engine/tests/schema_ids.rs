use serde_json::Value;
use std::collections::BTreeSet;

const SCHEMAS: &[(&str, &str)] = &[
    (
        "analysis.json",
        include_str!("../../../schemas/analysis.json"),
    ),
    ("async.json", include_str!("../../../schemas/async.json")),
    (
        "capture.json",
        include_str!("../../../schemas/capture.json"),
    ),
    ("doctor.json", include_str!("../../../schemas/doctor.json")),
    (
        "enum_values.json",
        include_str!("../../../schemas/enum_values.json"),
    ),
    (
        "generation_report.json",
        include_str!("../../../schemas/generation_report.json"),
    ),
    (
        "nested_classes.json",
        include_str!("../../../schemas/nested_classes.json"),
    ),
    (
        "overloads.json",
        include_str!("../../../schemas/overloads.json"),
    ),
    (
        "schema_ir.json",
        include_str!("../../../schemas/schema_ir.json"),
    ),
    (
        "semantic_comparison.json",
        include_str!("../../../schemas/semantic_comparison.json"),
    ),
    (
        "semantic_manifest.json",
        include_str!("../../../schemas/semantic_manifest.json"),
    ),
    ("stub.json", include_str!("../../../schemas/stub.json")),
];

fn collect_refs(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                output.push(reference.to_owned());
            }
            for child in object.values() {
                collect_refs(child, output);
            }
        }
        Value::Array(array) => {
            for child in array {
                collect_refs(child, output);
            }
        }
        _ => {}
    }
}

#[test]
fn every_schema_has_canonical_id_and_project_refs_resolve_by_id() {
    let documents = SCHEMAS
        .iter()
        .map(|(name, source)| (*name, serde_json::from_str::<Value>(source).unwrap()))
        .collect::<Vec<_>>();
    let ids = documents
        .iter()
        .map(|(_, schema)| schema["$id"].as_str().expect("schema $id").to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), SCHEMAS.len(), "schema ids must be unique");

    for (name, schema) in &documents {
        assert_eq!(
            schema["$id"],
            format!("https://github.com/AndrejOrsula/pyo3_bindgen/schemas/{name}"),
            "noncanonical $id in {name}"
        );
        let mut references = Vec::new();
        collect_refs(schema, &mut references);
        for reference in references {
            let document_id = if reference.starts_with('#') {
                schema["$id"].as_str().expect("schema $id")
            } else {
                reference
                    .split_once('#')
                    .map_or(reference.as_str(), |(id, _)| id)
            };
            assert!(
                ids.contains(document_id),
                "unresolved $ref in {name}: {reference}"
            );
        }
    }
}
