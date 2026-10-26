use pyo3_bindgen_engine::comparison::{self, ComparisonOptions, FailurePolicy, Manifest};
use pyo3_bindgen_engine::selection::{SelectionOptions, SelectionOutputOptions};
use pyo3_bindgen_engine::{Codegen, GenerationOptions, SchemaIr};
use serde_json::{Value, json};

const IR: &str = r#"{"modules":[{"name":"family_probe","is_package":false,
  "functions":[{"name":"family_probe.explicit","kind":"Function","params":[
    {"name":"value","kind":"PositionalOrKeyword","annotation":"None"}],"return_type":"None"}]}]}"#;

fn codegen(enabled: bool) -> Codegen {
    let schema: SchemaIr = serde_json::from_str(IR).expect("valid probe schema");
    Codegen::default()
        .with_selection(SelectionOptions::new(["family_probe.explicit"]))
        .expect("selection before acquisition")
        .with_generation_options(GenerationOptions::new().with_explicit_none(enabled))
        .modules_from_ir(schema)
        .expect("external IR source")
}

fn validate(value: &Value, schema: &str) {
    let schema: Value = serde_json::from_str(schema).expect("schema JSON");
    assert!(
        jsonschema::validator_for(&schema)
            .expect("schema compiles")
            .is_valid(value),
        "document violates its independent wire schema: {value}"
    );
}

fn manifest_schema() -> &'static str {
    include_str!("../../../schemas/semantic_manifest.json")
}

fn read(value: &Value) -> Manifest {
    Manifest::from_slice(
        &serde_json::to_vec(value).expect("manifest JSON"),
        &ComparisonOptions::default(),
    )
    .expect("closed semantic manifest")
}

#[test]
fn selected_type_family_uses_manifest_in_memory_and_coordinated_outputs() {
    let legacy = codegen(false).generate_artifact_with_selection().unwrap();
    let legacy_json: Value = serde_json::from_slice(legacy.manifest_artifact().bytes()).unwrap();
    assert!(
        legacy_json["requested"].get("type_families").is_none(),
        "empty type_families must be omitted: {legacy_json}"
    );
    validate(&legacy_json, manifest_schema());

    let selected = codegen(true).generate_artifact_with_selection().unwrap();
    let selected_json: Value =
        serde_json::from_slice(selected.manifest_artifact().bytes()).unwrap();
    assert_eq!(
        selected_json["requested"]["type_families"]["explicit_none"],
        1
    );
    assert_eq!(
        selected_json["producer"]["status"], "not_supplied",
        "selected manifest: {selected_json}"
    );
    assert!(
        selected_json["producer"]["source_complete"].is_null(),
        "selected manifest: {selected_json}"
    );
    validate(&selected_json, manifest_schema());

    let coordinated = codegen(true)
        .generate_artifact_with_selection_output(SelectionOutputOptions::default())
        .unwrap();
    let coordinated_json: Value =
        serde_json::from_slice(coordinated.selected().manifest_artifact().bytes()).unwrap();
    assert_eq!(
        coordinated_json["requested"]["type_families"]["explicit_none"],
        1
    );
    validate(&coordinated_json, manifest_schema());
}

#[test]
fn comparison_validates_and_rejects_family_policy_changes() {
    let enabled = codegen(true).generate_artifact_with_selection().unwrap();
    let manifest: Value = serde_json::from_slice(enabled.manifest_artifact().bytes()).unwrap();
    let mut changed = manifest.clone();
    changed["generator_version"] = "test-version-change".into();
    let accepted = comparison::compare(
        &read(&manifest),
        &read(&changed),
        &ComparisonOptions::default(),
    )
    .unwrap();
    let accepted_json: Value =
        serde_json::from_slice(accepted.json(FailurePolicy::None).unwrap().bytes()).unwrap();
    validate(
        &accepted_json,
        include_str!("../../../schemas/semantic_comparison.json"),
    );

    let mut other_family_policy = changed.clone();
    other_family_policy["requested"]["type_families"] = json!({"future.family": 9});
    assert_eq!(
        comparison::compare(
            &read(&manifest),
            &read(&other_family_policy),
            &ComparisonOptions::default()
        )
        .unwrap_err()
        .code(),
        "comparison_incompatible"
    );

    let legacy = codegen(false)
        .generate_artifact_with_selection_output(SelectionOutputOptions::default())
        .unwrap();
    let old: Value = serde_json::from_slice(legacy.selected().manifest_artifact().bytes()).unwrap();
    let mut new = old.clone();
    new["interfaces"][0]["docs"] = json!(["changed documentation"]);
    let warning =
        comparison::compare(&read(&old), &read(&new), &ComparisonOptions::default()).unwrap();
    assert!(
        !FailurePolicy::Review.rejects(&warning),
        "review policy rejected a documentation change: {warning:?}"
    );
    assert!(
        FailurePolicy::Any.rejects(&warning),
        "any-failure policy accepted a documentation change: {warning:?}"
    );
    let legacy_json: Value =
        serde_json::from_slice(warning.json(FailurePolicy::Review).unwrap().bytes()).unwrap();
    validate(
        &legacy_json,
        include_str!("../../../schemas/semantic_comparison.json"),
    );
}

#[test]
fn reader_requires_matching_fields_and_positive_registry_levels() {
    let selected = codegen(true).generate_artifact_with_selection().unwrap();
    let value: Value = serde_json::from_slice(selected.manifest_artifact().bytes()).unwrap();
    for mutation in 0..4 {
        let mut invalid = value.clone();
        match mutation {
            0 => invalid["requested"]["type_families"] = json!({}),
            1 => {
                invalid.as_object_mut().unwrap().remove("producer");
            }
            2 => invalid["requested"]["type_families"]["explicit_none"] = 0.into(),
            _ => invalid["requested"]["unknown"] = true.into(),
        }
        assert_eq!(
            Manifest::from_slice(
                &serde_json::to_vec(&invalid).unwrap(),
                &ComparisonOptions::default()
            )
            .unwrap_err()
            .code(),
            "comparison_invalid_manifest"
        );
    }
}
