//! Public generation boundaries for metadata accounting and terminal diagnostics.

use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationBudget, GenerationOptions, MetadataFamily,
    MetadataStatus, PyBindgenError, ResourceKind, ResourcePhase, SchemaIr,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn identity(schema: &SchemaIr) -> Value {
    let bytes = serde_json::to_vec(schema).expect("serialize the schema identity");
    json!({
        "algorithm": "pyo3_bindgen.schema_ir.serde_json",
        "sha256": format!("{:x}", Sha256::digest(&bytes)),
        "bytes": bytes.len()
    })
}

fn metadata(schema: &SchemaIr, extensions: Value) -> ExternalIrMetadata {
    ExternalIrMetadata::from_extensions_json(
        schema,
        &serde_json::to_vec(&extensions).expect("serialize extension metadata"),
    )
    .expect("associate extension metadata with the schema")
}

fn diagnostics(report: &pyo3_bindgen_engine::GenerationReport, code: &str) -> Vec<String> {
    report
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == code)
        .map(|diagnostic| diagnostic.message.clone())
        .collect()
}

#[test]
fn nested_owner_nodes_are_charged_once_with_or_without_metadata() {
    type Row = (&'static str, Option<ExternalIrMetadata>);

    let mut classes = vec![json!({"name": "owner_budget.Outer"})];
    classes.extend((0..8).map(|index| json!({"name": format!("owner_budget.Outer.Inner{index}")})));
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{"name": "owner_budget", "is_package": false, "classes": classes}]
    }))
    .expect("parse the nested owner schema");
    let recognized = metadata(
        &schema,
        json!({
            "pyo3_bindgen.nested_classes": {
                "schema_identity": identity(&schema),
                "owners": (0..8).map(|index| json!({
                    "class_path": format!("owner_budget.Outer.Inner{index}"),
                    "owner_class_path": "owner_budget.Outer"
                })).collect::<Vec<_>>()
            }
        }),
    );
    assert_eq!(
        recognized.status(MetadataFamily::NestedClasses),
        MetadataStatus::Recognized
    );
    let absent = metadata(&schema, json!({}));
    // Root + module + nine classes = 11 raw nodes; eight owner records make 19.
    // This is above the lowered graph size, so validation owns the rejection.
    let rows: [Row; 3] = [
        ("no metadata", None),
        ("absent family", Some(absent)),
        ("recognized family", Some(recognized)),
    ];
    for (label, metadata) in rows {
        for limit in [18, 19] {
            let mut codegen = Codegen::new(config())
                .with_generation_options(GenerationOptions::new().with_nested_classes(true))
                .with_budget(GenerationBudget {
                    max_model_nodes: limit,
                    ..GenerationBudget::default()
                });
            if let Some(metadata) = &metadata {
                codegen = codegen
                    .with_external_ir_metadata(metadata.clone())
                    .expect("attach owner metadata");
            }
            let result = codegen
                .modules_from_ir(schema.clone())
                .expect("register nested schema")
                .generate_artifact_with_report();
            if limit == 18 {
                let error = result
                    .expect_err("all eight owner records must count against the validation budget");
                assert!(
                    matches!(error, PyBindgenError::ResourceLimitExceeded(ref detail)
                    if detail.kind == ResourceKind::ModelNodes && detail.phase == ResourcePhase::Validation
                        && detail.observed == 19 && detail.limit == 18),
                    "{label}: {error}"
                );
            } else {
                let generated = result.unwrap_or_else(|error| {
                    panic!("{label}: inclusive owner budget must pass: {error}")
                });
                assert!(
                    generated.artifact.as_ref().contains("pub struct Inner7"),
                    "{label}: {}",
                    generated.artifact.as_ref()
                );
                assert_eq!(
                    diagnostics(&generated.report, "nested_metadata_unconsumed"),
                    Vec::<String>::new(),
                    "{label}"
                );
            }
        }
    }
}

#[test]
fn nested_metadata_warnings_require_a_present_disabled_family() {
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{"name": "flat_metadata", "is_package": false,
            "functions": [{"name": "flat_metadata.answer", "kind": "Function", "return_type": "int"}]}]
    })).expect("parse flat metadata schema");
    for present in [false, true] {
        let extensions = if present {
            json!({"pyo3_bindgen.nested_classes": {
                "schema_identity": identity(&schema), "owners": []
            }})
        } else {
            json!({})
        };
        let metadata = metadata(&schema, extensions);
        assert_eq!(
            metadata.status(MetadataFamily::NestedClasses),
            if present {
                MetadataStatus::Recognized
            } else {
                MetadataStatus::Absent
            }
        );
        for enabled in [false, true] {
            let generated = Codegen::new(config())
                .with_generation_options(GenerationOptions::new().with_nested_classes(enabled))
                .with_external_ir_metadata(metadata.clone())
                .expect("attach flat metadata")
                .modules_from_ir(schema.clone())
                .expect("register flat metadata schema")
                .generate_artifact_with_report()
                .expect("flat metadata must generate");
            assert!(generated.artifact.as_ref().contains("pub fn answer"));
            let expected = if present && !enabled {
                vec!["nested-class metadata was not consumed because nested classes are disabled (status Recognized)".to_owned()]
            } else {
                Vec::new()
            };
            assert_eq!(
                diagnostics(&generated.report, "nested_metadata_unconsumed"),
                expected,
                "present={present}, enabled={enabled}"
            );
        }
    }
}

#[test]
fn empty_recognized_overload_metadata_has_no_unconsumed_warning() {
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{"name": "empty_overloads", "is_package": false,
            "functions": [{"name": "empty_overloads.answer", "kind": "Function", "return_type": "int"}]}]
    })).expect("parse empty overload schema");
    let metadata = metadata(
        &schema,
        json!({"pyo3_bindgen.overloads": {
            "schema_identity": identity(&schema), "groups": []
        }}),
    );
    assert_eq!(
        metadata.status(MetadataFamily::Overloads),
        MetadataStatus::Recognized
    );
    let generated = Codegen::new(config())
        .with_external_ir_metadata(metadata)
        .expect("attach empty overload metadata")
        .modules_from_ir(schema)
        .expect("register empty overload schema")
        .generate_artifact_with_report()
        .expect("empty overload groups must generate");
    assert!(generated.artifact.as_ref().contains("pub fn answer"));
    assert_eq!(
        diagnostics(&generated.report, "overload_unconsumed"),
        Vec::<String>::new()
    );
}

#[test]
fn flag_value_members_count_toward_the_normalized_node_budget() {
    let source =
        "import enum\nclass Bits(enum.IntFlag):\n    READ = 1\n    WRITE = 2\n    BOTH = 3\n";
    // Seven normalized graph nodes plus the three retained enum-value members.
    for limit in [9, 10] {
        let result = Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_flag_enum_values(true))
            .with_budget(GenerationBudget {
                max_model_nodes: limit,
                ..GenerationBudget::default()
            })
            .module_from_str(source, "flag_budget")
            .expect("acquire flag values")
            .generate_artifact_with_report();
        if limit == 9 {
            let error = result.expect_err("enum-value members must count toward the node budget");
            assert!(
                matches!(error, PyBindgenError::ResourceLimitExceeded(ref detail)
                if detail.kind == ResourceKind::ModelNodes && detail.phase == ResourcePhase::Normalization
                    && detail.observed == 10 && detail.limit == 9),
                "{error}"
            );
        } else {
            let generated = result.expect("the inclusive enum-value node budget must pass");
            assert!(generated.artifact.as_ref().contains("pub struct Bits"));
        }
    }
}

#[test]
fn strict_completeness_rejects_discovery_failure_in_an_unemitted_dotted_module() {
    use pyo3_bindgen_engine::selection::SelectionOptions;

    let make_codegen = |strict| {
        Codegen::new(Config::builder()
            .traverse_submodules(false).generate_dependencies(false)
            .strict_completeness(strict).generate_provenance(false).build())
            .with_selection(SelectionOptions::new(["strict_visible.answer"]))
            .expect("select the visible root callable")
            .module_from_str("def answer() -> int:\n    return 42\n", "strict_visible")
            .expect("register the visible root")
            .module_from_str("class _BrokenPath:\n    def __iter__(self):\n        raise RuntimeError('hidden discovery failed')\n__path__ = _BrokenPath()\ndef hidden() -> int:\n    return 0\n", "xml.pyo3_bindgen_strict_hidden")
            .expect("register an explicitly requested dotted module with broken package discovery")
    };
    let generated = make_codegen(false)
        .generate_artifact_with_report()
        .expect("best effort retains the visible selected function");
    assert!(generated.artifact.as_ref().contains("pub fn answer"));
    let error = make_codegen(true).generate_artifact_with_report().expect_err("strict completeness must include discovery in the normalized graph, even outside the emitted traversal");
    assert!(
        error.to_string().contains("strict completeness failed"),
        "{error}"
    );
}
