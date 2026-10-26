#[path = "../test_support/generated_text.rs"]
mod generated_text;
use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
    SchemaIr,
};
use serde_json::{Value, json};
use sha2::Sha256;

const IR: &str = r#"{"modules":[{"name":"async_probe","is_package":false,
  "functions":[
    {"name":"async_probe.fetch","kind":"Function","params":[],"return_type":"Any"},
    {"name":"async_probe.fetch_task","kind":"Function","params":[],"return_type":"int"}
  ],
  "classes":[{"name":"async_probe.Owner","base_classes":[],"methods":[
    {"name":"async_probe.Owner.load","kind":{"Method":{"method_type":"Instance"}},
     "params":[{"name":"self","kind":"PositionalOrKeyword","annotation":""}],"return_type":"Any"},
    {"name":"async_probe.Owner.__init__","kind":{"Method":{"method_type":"Constructor"}},
     "params":[{"name":"self","kind":"PositionalOrKeyword","annotation":""}],"return_type":"Any"}
  ],"properties":[
    {"name":"async_probe.Owner.value","py_type":"Any","readonly":true}
  ]},{"name":"async_probe.Item","base_classes":[],"methods":[],"properties":[]}]
}]}"#;

fn schema() -> SchemaIr {
    serde_json::from_str(IR).expect("valid test IR")
}

fn async_metadata(schema: &SchemaIr, fetch_return: &str) -> ExternalIrMetadata {
    use sha2::Digest;
    let schema_bytes = serde_json::to_vec(schema).expect("schema serialization");
    let mut callables = vec![
        json!({"path":"async_probe.fetch","role":"callable","kind":"coroutine","awaited_return":fetch_return}),
        json!({"path":"async_probe.Owner.load","role":"callable","kind":"coroutine","awaited_return":"str"}),
        json!({"path":"async_probe.Owner.__init__","role":"callable","kind":"coroutine","awaited_return":"str"}),
        json!({"path":"async_probe.Owner.value","role":"getter","kind":"coroutine","awaited_return":"None"}),
    ];
    callables.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
    let extensions = json!({
        "pyo3_bindgen.async": {
            "schema": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": format!("{:x}", Sha256::digest(&schema_bytes)),
                "bytes": schema_bytes.len()
            },
            "callables": callables
        }
    });
    ExternalIrMetadata::from_extensions_json(
        schema,
        &serde_json::to_vec(&extensions).expect("extension serialization"),
    )
    .expect("valid async metadata")
}

fn inherited_diamond() -> (SchemaIr, ExternalIrMetadata) {
    use sha2::Digest;
    let schema: SchemaIr = serde_json::from_value(json!({"modules":[{
        "name":"async_diamond","is_package":false,
        "functions":[],"properties":[],"submodules":[],"prelude":[],"imports":[],"type_vars":[],
        "classes":[
            {"name":"async_diamond.D","base_classes":["async_diamond.A","async_diamond.B"],"methods":[],"properties":[]},
            {"name":"async_diamond.A","base_classes":[],"methods":[
                {"name":"async_diamond.A.foo","kind":{"Method":{"method_type":"Instance"}},
                 "params":[{"name":"self","kind":"PositionalOrKeyword","annotation":""}],"return_type":"Any"}
            ],"properties":[]},
            {"name":"async_diamond.B","base_classes":[],"methods":[
                {"name":"async_diamond.B.foo","kind":{"Method":{"method_type":"Instance"}},
                 "params":[{"name":"self","kind":"PositionalOrKeyword","annotation":""}],"return_type":"int"}
            ],"properties":[]},
            {"name":"async_diamond.E","base_classes":["async_diamond.D"],"methods":[],"properties":[]}
        ]
    }]})).expect("valid inherited async diamond IR");
    let schema_bytes = serde_json::to_vec(&schema).expect("schema serialization");
    let extensions = json!({"pyo3_bindgen.async":{
        "schema":{
            "algorithm":"pyo3_bindgen.schema_ir.serde_json",
            "sha256":format!("{:x}",Sha256::digest(&schema_bytes)),
            "bytes":schema_bytes.len()
        },
        "callables":[{"path":"async_diamond.A.foo","role":"callable","kind":"coroutine","awaited_return":"int"}]
    }});
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("extension serialization"),
    )
    .expect("valid async diamond metadata");
    (schema, metadata)
}

#[test]
fn async_constructor_metadata_never_creates_a_task_adapter() {
    let ordinary = codegen(GenerationOptions::new().with_async_adapters(true))
        .generate_artifact_with_report()
        .unwrap();
    let ordinary_rust = ordinary.artifact.contents();
    assert!(!ordinary_rust.contains("new_task"), "{ordinary_rust}");
    assert!(
        generated_text::declares_fn(ordinary_rust, "new"),
        "{ordinary_rust}"
    );
    let constructor_signature = generated_text::after_fn(ordinary_rust, "new")
        .unwrap()
        .split('{')
        .next()
        .unwrap();
    assert!(
        constructor_signature.contains("PyResult"),
        "{constructor_signature}"
    );
    assert!(
        constructor_signature.contains("Self"),
        "{constructor_signature}"
    );
    assert!(
        ordinary
            .report
            .diagnostics
            .iter()
            .any(|diagnostic| { diagnostic.code == "async_constructor_unsupported" }),
        "async constructor metadata must produce its unsupported diagnostic"
    );

    let selected = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_selection(SelectionOptions::new(["async_probe.Owner.__init__"]))
        .unwrap()
        .with_external_ir_metadata(async_metadata(&schema(), "int"))
        .unwrap()
        .modules_from_ir(schema())
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let selected_rust = selected.generated().artifact.contents();
    assert!(!selected_rust.contains("new_task"), "{selected_rust}");
    assert!(
        generated_text::declares_fn(selected_rust, "new"),
        "{selected_rust}"
    );
}

fn codegen(options: GenerationOptions) -> Codegen {
    codegen_with_fetch_return(options, "int")
}

fn codegen_with_fetch_return(options: GenerationOptions, fetch_return: &str) -> Codegen {
    let schema = schema();
    let metadata = async_metadata(&schema, fetch_return);
    assert_eq!(
        metadata.status(MetadataFamily::Async),
        MetadataStatus::Recognized,
        "the fixture metadata must be recognized before generation"
    );
    Codegen::default()
        .with_generation_options(options)
        .with_external_ir_metadata(metadata)
        .expect("metadata must attach before source")
        .modules_from_ir(schema)
        .expect("valid external IR")
}

#[test]
fn async_task_adapters_are_opt_in_and_keep_raw_handle_surface() {
    let baseline = Codegen::default()
        .module_from_ir(schema().modules.remove(0))
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let disabled = codegen(GenerationOptions::new().with_async_adapters(false))
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        disabled.artifact.bytes(),
        baseline.artifact.bytes(),
        "disabled async adapters must preserve baseline generated bytes"
    );
    assert_eq!(
        disabled.report.operation_id, baseline.report.operation_id,
        "disabled async metadata must not affect operation identity"
    );
    assert!(
        !disabled
            .report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "async_metadata_unconsumed"),
        "valid recognized metadata remains silent when adapters are disabled"
    );
    assert!(
        generated_text::declares_fn(disabled.artifact.contents(), "fetch_task"),
        "disabled generation must retain the raw task-like function name"
    );
    assert!(
        !disabled
            .artifact
            .contents()
            .contains("__pyo3_bindgen_async"),
        "disabled generation must omit the async runtime module"
    );

    let enabled = codegen(GenerationOptions::new().with_async_adapters(true))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let rust = enabled.analyzed().generated().artifact.contents();
    assert!(generated_text::declares_fn(rust, "fetch"), "{rust}");
    let raw_fetch_signature = generated_text::after_fn(rust, "fetch")
        .unwrap()
        .split('{')
        .next()
        .unwrap();
    assert!(
        raw_fetch_signature.contains("PyAny"),
        "{raw_fetch_signature}"
    );
    assert!(
        !raw_fetch_signature.contains("i64"),
        "{raw_fetch_signature}"
    );
    assert!(generated_text::declares_fn(rust, "fetch_task"), "{rust}");
    assert!(
        rust.contains("i64"),
        "awaited `int` must map to `i64`: {rust}"
    );
    assert!(generated_text::declares_fn(rust, "load_task"), "{rust}");
    assert!(generated_text::declares_fn(rust, "value_task"), "{rust}");
    assert!(generated_text::declares_fn(rust, "fetch_task1"), "{rust}");
    let sidecar: Value = serde_json::from_slice(enabled.sidecar().bytes()).unwrap();
    assert_eq!(
        sidecar["options"]["type_families"]["async_tasks"], 1,
        "analysis options must record async task adapters"
    );
    assert!(
        sidecar["positions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|position| {
                position["identity"]["symbol"] == "async_probe.fetch"
                    && position["identity"]["position"]["kind"] == "awaited_return"
            }),
        "{sidecar}"
    );
    assert!(
        sidecar["positions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|position| {
                position["identity"]["symbol"] == "async_probe.fetch"
                    && position["identity"]["position"]["kind"] == "return"
            }),
        "analysis sidecar must retain the raw return position: {sidecar}"
    );
}

#[test]
fn awaited_metadata_changes_identity_only_when_async_tasks_are_enabled() {
    let disabled_int =
        codegen_with_fetch_return(GenerationOptions::new().with_async_adapters(false), "int")
            .generate_artifact_with_report()
            .unwrap();
    let disabled_str =
        codegen_with_fetch_return(GenerationOptions::new().with_async_adapters(false), "str")
            .generate_artifact_with_report()
            .unwrap();
    assert_eq!(
        disabled_int.artifact.bytes(),
        disabled_str.artifact.bytes(),
        "awaited return metadata must not affect bytes when adapters are disabled"
    );
    assert_eq!(
        disabled_int.report.operation_id, disabled_str.report.operation_id,
        "awaited return metadata must not affect identity when adapters are disabled"
    );

    let enabled_int =
        codegen_with_fetch_return(GenerationOptions::new().with_async_adapters(true), "int")
            .generate_artifact_with_report()
            .unwrap();
    let enabled_str =
        codegen_with_fetch_return(GenerationOptions::new().with_async_adapters(true), "str")
            .generate_artifact_with_report()
            .unwrap();
    assert_ne!(
        enabled_int.report.operation_id, enabled_str.report.operation_id,
        "awaited return metadata must affect identity when adapters are enabled"
    );
    assert!(
        enabled_int.artifact.contents().contains("i64"),
        "enabled `int` awaited return must emit `i64`"
    );
    assert!(
        enabled_str.artifact.contents().contains("String"),
        "enabled `str` awaited return must emit `String`"
    );
}

#[test]
fn selected_async_task_retains_awaited_result_type_dependencies() {
    let schema = schema();
    let selected = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_selection(SelectionOptions::new(["async_probe.fetch"]))
        .unwrap()
        .with_external_ir_metadata(async_metadata(&schema, "Item"))
        .unwrap()
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let rust = selected.generated().artifact.contents();
    assert!(rust.contains("pub struct Item"), "{rust}");
    assert!(generated_text::declares_fn(rust, "fetch_task1"), "{rust}");
}

#[test]
fn live_selected_async_task_retains_awaited_result_type_dependencies() {
    let source = "
class Item:
    pass

async def fetch() -> Item:
    return Item()
";
    let selected = Codegen::new(Config::builder().build())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_selection(SelectionOptions::new(["live_async_selection.fetch"]))
        .unwrap()
        .module_from_str(source, "live_async_selection")
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let rust = selected.generated().artifact.contents();
    assert!(rust.contains("pub struct Item"), "{rust}");
    assert!(generated_text::declares_fn(rust, "fetch_task"), "{rust}");
}

#[test]
fn inherited_diamond_emits_one_task_adapter_and_analysis_location_per_binding() {
    let (schema, metadata) = inherited_diamond();
    let generated = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let rust = generated.analyzed().generated().artifact.contents();
    let foo_task_count = rust.matches("pub fn foo_task<'py>").count();
    assert_eq!(
        foo_task_count, 3,
        "expected one helper each for A, D, and E: {rust}"
    );

    let sidecar: Value = serde_json::from_slice(generated.sidecar().bytes()).unwrap();
    let derived_awaited_mappings = sidecar["positions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|position| {
            position["identity"]["symbol"] == "async_diamond.A.foo"
                && position["identity"]["position"]["kind"] == "awaited_return"
        })
        .flat_map(|position| position["mappings"].as_array().unwrap())
        .filter(|mapping| {
            mapping["bound_symbol"] == "async_diamond.D.foo"
                || mapping["bound_symbol"] == "async_diamond.E.foo"
        })
        .count();
    assert_eq!(derived_awaited_mappings, 2, "{sidecar}");
}
