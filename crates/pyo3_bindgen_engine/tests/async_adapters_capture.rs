#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::capture::{
    CaptureFailureKind, CaptureLossReason, CaptureOptions, CaptureOutput,
};
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationBudget, GenerationOptions,
};
use serde_json::{Value, json};

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn safe_source() -> &'static str {
    "
async def no_result():
    return 1

async def explicit_none() -> None:
    return None

class Box:
    @property
    async def value(self) -> int:
        return 42
"
}

fn capture(source: &str, async_adapters: bool, allow_partial: bool) -> CaptureOutput {
    Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(async_adapters))
        .with_capture(CaptureOptions::default().with_allow_partial(allow_partial))
        .unwrap()
        .module_from_str(source, "capture_async_adapters")
        .unwrap()
        .capture()
        .unwrap()
}

fn async_validator() -> jsonschema::Validator {
    jsonschema::options()
        .build(&serde_json::from_str(include_str!("../../../schemas/async.json")).unwrap())
        .unwrap()
}

#[test]
fn live_capture_emits_schema_bound_awaited_returns_and_replays_helpers() {
    let captured = capture(safe_source(), true, true);
    assert!(
        !captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| loss.reason() == CaptureLossReason::AsyncSemantics),
        "losses: {:?}",
        captured.manifest().assessment().losses()
    );

    let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
    let capture_extension = &envelope["extensions"]["pyo3_bindgen.capture"];
    let async_extension = &envelope["extensions"]["pyo3_bindgen.async"];
    async_validator().validate(async_extension).unwrap();
    assert_eq!(
        async_extension["schema"], capture_extension["schema"],
        "async metadata must bind to the captured schema"
    );
    assert_eq!(
        async_extension["callables"],
        json!([
            {
                "path": "capture_async_adapters.Box.value",
                "role": "getter",
                "kind": "coroutine",
                "awaited_return": "builtins.int"
            },
            {
                "path": "capture_async_adapters.explicit_none",
                "role": "callable",
                "kind": "coroutine",
                "awaited_return": "None"
            },
            {
                "path": "capture_async_adapters.no_result",
                "role": "callable",
                "kind": "coroutine",
                "awaited_return": null
            }
        ])
    );

    let module = &captured.schema().modules[0];
    assert_eq!(
        module.functions[0].return_type, "typing.Any",
        "capture must preserve the unawaited callable return type"
    );
    assert_eq!(
        module.classes[0].properties[0].py_type, "typing.Any",
        "capture must preserve the unawaited property type"
    );
    let extension_json = serde_json::to_vec(&envelope["extensions"]).unwrap();
    let metadata =
        ExternalIrMetadata::from_extensions_json(captured.schema(), &extension_json).unwrap();
    let replay = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate()
        .unwrap()
        .to_string();
    assert!(
        replay.contains("no_result_task"),
        "replay must emit no-result adapter"
    );
    assert!(
        replay.contains("explicit_none_task"),
        "replay must emit explicit-None adapter"
    );
    assert!(
        replay.contains("value_task"),
        "replay must emit async getter adapter"
    );
}

#[test]
fn disabled_capture_keeps_baseline_bytes_and_reset_discards_async_extension() {
    let baseline = capture(safe_source(), false, true);
    let enabled_then_reset = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(safe_source(), "capture_async_adapters")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_async_adapters(false))
        .capture()
        .unwrap();

    assert_eq!(
        enabled_then_reset.artifact().bytes(),
        baseline.artifact().bytes()
    );
    assert_eq!(
        enabled_then_reset.raw_sha256(),
        baseline.raw_sha256(),
        "reset capture must restore the baseline raw digest"
    );
    let envelope: Value = serde_json::from_slice(enabled_then_reset.artifact().bytes()).unwrap();
    assert!(
        envelope["extensions"].get("pyo3_bindgen.async").is_none(),
        "reset capture must remove the async metadata extension"
    );
}

#[test]
fn unrepresentable_awaited_annotation_is_a_loss_and_never_becomes_absent() {
    let source = r#"
async def no_result():
    return 1

async def opaque():
    return None

opaque.__annotations__ = {"return": object()}
"#;
    let strict = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(CaptureOptions::default())
        .unwrap()
        .module_from_str(source, "capture_async_opaque")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(
        strict.kind(),
        CaptureFailureKind::Incomplete,
        "strict capture must reject the unrepresentable awaited annotation"
    );
    assert!(strict.assessment().unwrap().losses().iter().any(|loss| {
        loss.symbol() == "capture_async_opaque.opaque"
            && loss.reason() == CaptureLossReason::AnnotationUnavailable
    }));

    let partial = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source, "capture_async_opaque")
        .unwrap()
        .capture()
        .unwrap();
    let envelope: Value = serde_json::from_slice(partial.artifact().bytes()).unwrap();
    let records = envelope["extensions"]["pyo3_bindgen.async"]["callables"]
        .as_array()
        .unwrap();
    assert_eq!(
        records.len(),
        1,
        "only the representable callable is recorded"
    );
    assert_eq!(
        records[0]["path"], "capture_async_opaque.no_result",
        "partial capture must retain the representable callable"
    );
    assert_eq!(
        records[0]["awaited_return"],
        Value::Null,
        "missing awaited annotation must remain explicit null metadata"
    );
    assert!(
        partial.manifest().assessment().losses().iter().any(|loss| {
            loss.symbol() == "capture_async_opaque.opaque"
                && loss.reason() == CaptureLossReason::AnnotationUnavailable
        }),
        "partial capture must report the opaque awaited annotation as a loss"
    );
}

#[test]
fn async_capture_obeys_model_and_envelope_byte_budgets() {
    let model_limited = Codegen::new(config())
        .with_budget(GenerationBudget {
            max_model_nodes: 2,
            ..GenerationBudget::default()
        })
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(safe_source(), "capture_async_adapters")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(
        model_limited.code(),
        "resource_limit_exceeded",
        "async capture must enforce the model-node budget"
    );

    let complete = capture(safe_source(), true, true);
    let byte_limited = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(
            CaptureOptions::default()
                .with_allow_partial(true)
                .with_max_bytes(complete.artifact().len() - 1),
        )
        .unwrap()
        .module_from_str(safe_source(), "capture_async_adapters")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(
        byte_limited.code(),
        "capture_byte_limit_exceeded",
        "async capture must enforce the envelope byte budget"
    );
}
