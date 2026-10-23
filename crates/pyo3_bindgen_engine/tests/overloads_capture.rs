#![allow(clippy::unwrap_used)]
use pyo3::{exceptions::PyModuleNotFoundError, types::PyAnyMethods};
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationBudget, GenerationOptions, PyBindgenError,
    capture::{CaptureLossReason, CaptureOptions},
};
use serde_json::{Value, json};
use std::fmt::Write as _;

fn runtime_overload_provider_available() -> pyo3::PyResult<bool> {
    pyo3::Python::initialize();
    pyo3::Python::attach(|py| -> pyo3::PyResult<bool> {
        let typing = py.import("typing")?;
        match typing.getattr("get_overloads") {
            Ok(provider) if !provider.is_none() => return Ok(true),
            Ok(_) => {}
            Err(error) if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {}
            Err(error) => return Err(error),
        }

        let extensions = match py.import("typing_extensions") {
            Ok(module) => module,
            Err(error) if error.is_instance_of::<PyModuleNotFoundError>(py) => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(extensions
            .getattr("get_overloads")
            .is_ok_and(|provider| provider.is_callable())
            && extensions
                .getattr("overload")
                .is_ok_and(|overload| overload.is_callable()))
    })
}

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn source() -> &'static str {
    "
from typing import overload

@overload
def choose(value: int, label=None) -> int: ...

@overload
def choose(value: str, label=None) -> str: ...

def choose(value, label=None):
    return value

class Box:
    def __init__(self):
        pass

    @overload
    def convert(self, value: int) -> int: ...

    @overload
    def convert(self, value: str) -> str: ...

    def convert(self, value):
        return value

    @overload
    @classmethod
    def build(cls, value: int) -> int: ...

    @overload
    @classmethod
    def build(cls, value: str) -> str: ...

    @classmethod
    def build(cls, value):
        return value
"
}

fn capture(
    overloads: bool,
    disable_after_registration: bool,
) -> pyo3_bindgen_engine::capture::CaptureOutput {
    let codegen = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_overloads(overloads))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source(), "capture_overloads")
        .unwrap();
    let codegen = if disable_after_registration {
        codegen.with_generation_options(GenerationOptions::new().with_overloads(false))
    } else {
        codegen
    };
    codegen.capture().unwrap()
}

fn overload_validator() -> jsonschema::Validator {
    jsonschema::options()
        .build(&serde_json::from_str(include_str!("../../../schemas/overloads.json")).unwrap())
        .unwrap()
}

#[test]
fn live_capture_retains_correlated_function_and_method_groups_for_replay() {
    let captured =
        match Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_overloads(true))
            .with_capture(CaptureOptions::default())
            .unwrap()
            .module_from_str(source(), "capture_overloads")
            .unwrap()
            .capture()
        {
            Ok(captured) => captured,
            Err(failure) => {
                #[cfg(Py_3_14)]
                panic!("CPython 3.14 has typing.get_overloads: {failure}");
                #[cfg(not(Py_3_14))]
                {
                    assert_eq!(failure.code(), "capture_incomplete");
                    assert!(
                        failure.assessment().unwrap().losses().iter().any(|loss| {
                            loss.reason() == CaptureLossReason::OverloadsUnavailable
                        })
                    );
                    return;
                }
            }
        };
    assert!(captured.manifest().assessment().complete());
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
    let extension = &envelope["extensions"]["pyo3_bindgen.overloads"];
    overload_validator().validate(extension).unwrap();
    assert_eq!(
        extension["schema_identity"],
        envelope["extensions"]["pyo3_bindgen.capture"]["schema"]
    );
    let groups = extension["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3);
    assert_eq!(
        groups
            .iter()
            .map(|group| group["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "capture_overloads.Box.build",
            "capture_overloads.Box.convert",
            "capture_overloads.choose",
        ]
    );
    let choose = groups
        .iter()
        .find(|group| group["path"] == "capture_overloads.choose")
        .unwrap();
    assert_eq!(choose["kind"], "Function");
    assert_eq!(choose["signatures"].as_array().unwrap().len(), 2);
    assert_eq!(
        choose["signatures"][0]["parameters"][0]["annotation"],
        "int"
    );
    assert_eq!(choose["signatures"][0]["parameters"][1]["annotation"], "");
    assert_eq!(
        choose["signatures"][0]["parameters"][1]["has_default"],
        true
    );
    assert_eq!(choose["signatures"][0]["return_type"], "int");
    assert_eq!(choose["signatures"][1]["return_type"], "str");

    let widget = groups
        .iter()
        .find(|group| group["path"] == "capture_overloads.Box.convert")
        .unwrap();
    assert_eq!(
        widget["kind"],
        json!({"Method": {"method_type": "Instance"}})
    );
    assert_eq!(widget["signatures"][0]["parameters"][0]["name"], "self");
    let classmethod = groups
        .iter()
        .find(|group| group["path"] == "capture_overloads.Box.build")
        .unwrap();
    assert_eq!(
        classmethod["kind"],
        json!({"Method": {"method_type": "Class"}})
    );
    assert_eq!(
        classmethod["signatures"][0]["parameters"][0]["name"],
        "value"
    );

    let extensions = serde_json::to_vec(&envelope["extensions"]).unwrap();
    let metadata = ExternalIrMetadata::from_extensions_json(captured.schema(), &extensions)
        .expect("captured extension is associated with its schema");
    let replay = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate()
        .unwrap()
        .to_string();
    assert!(replay.contains("choose_overload_1"));
    assert!(replay.contains("choose_overload_2"));
    assert!(replay.contains("convert_overload_1"));
    assert!(replay.contains("convert_overload_2"));
    assert!(replay.contains("build_overload_1"));
    assert!(replay.contains("build_overload_2"));
    let first = replay.find("choose_overload_1").unwrap();
    let second = replay.find("choose_overload_2").unwrap();
    assert!(first < second);
    assert!(replay[first..second].contains("PyResult < :: core :: primitive :: i64 >"));
    assert!(replay[second..].contains("PyResult < :: std :: string :: String >"));
}

#[test]
fn disabling_overloads_before_capture_discards_extension_and_matches_baseline() {
    let baseline = capture(false, false);
    let disabled_after_registration = capture(true, true);
    assert_eq!(
        disabled_after_registration.artifact().bytes(),
        baseline.artifact().bytes()
    );
    assert_eq!(
        disabled_after_registration.raw_sha256(),
        baseline.raw_sha256()
    );
}

#[test]
fn enabling_overloads_after_registration_fails_until_reset_off() {
    let baseline = capture(false, false);
    let late_enabled = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source(), "capture_overloads")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_overloads(true));

    let failure = late_enabled.clone().capture().unwrap_err();
    assert!(
        failure
            .to_string()
            .contains("overload inspection must be enabled before source registration")
    );

    let reset = late_enabled
        .with_generation_options(GenerationOptions::new().with_overloads(false))
        .capture()
        .unwrap();
    assert_eq!(reset.artifact().bytes(), baseline.artifact().bytes());
}

#[test]
fn unrepresentable_live_overload_group_keeps_a_capture_loss() {
    let mut source = String::from("from typing import overload\n");
    for index in 0..65 {
        writeln!(
            source,
            "@overload\ndef many(value: int, marker_{index}: int = 0) -> int: ..."
        )
        .unwrap();
    }
    source.push_str("def many(value, marker=0): return value\n");
    let partial = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(&source, "capture_overloads_loss")
        .unwrap()
        .capture()
        .unwrap();
    assert!(partial.manifest().assessment().losses().iter().any(|loss| {
        matches!(
            loss.reason(),
            CaptureLossReason::Overloads
                | CaptureLossReason::OverloadsUnavailable
                | CaptureLossReason::OverloadsUnreadable
        )
    }));
}

#[test]
fn overload_capture_distinguishes_none_absent_and_unrenderable_annotations() {
    let source = r#"
import typing as _typing
from typing import overload

@overload
def nullable(value: int) -> int: ...

@overload
def nullable(value): ...

def nullable(value): return value

if hasattr(_typing, "get_overloads"):
    _typing.get_overloads(nullable)[0].__annotations__ = {"value": None, "return": int}

@overload
def opaque(value: int) -> int: ...

@overload
def opaque(value: str) -> str: ...

def opaque(value): return value

if hasattr(_typing, "get_overloads"):
    _typing.get_overloads(opaque)[0].__annotations__ = {"value": object(), "return": int}
"#;
    let captured = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source, "capture_overload_annotation_forms")
        .unwrap()
        .capture()
        .unwrap();

    #[cfg(not(Py_3_14))]
    {
        assert!(
            captured
                .manifest()
                .assessment()
                .losses()
                .iter()
                .any(|loss| { loss.reason() == CaptureLossReason::OverloadsUnavailable })
        );
    }

    #[cfg(Py_3_14)]
    {
        let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
        let extension = &envelope["extensions"]["pyo3_bindgen.overloads"];
        overload_validator().validate(extension).unwrap();
        let groups = extension["groups"].as_array().unwrap();
        let nullable = groups
            .iter()
            .find(|group| group["path"] == "capture_overload_annotation_forms.nullable")
            .unwrap();
        assert_eq!(nullable["signatures"].as_array().unwrap().len(), 2);
        assert_eq!(
            nullable["signatures"][0]["parameters"][0]["annotation"],
            "None"
        );
        assert_eq!(nullable["signatures"][1]["parameters"][0]["annotation"], "");
        assert!(
            groups
                .iter()
                .all(|group| group["path"] != "capture_overload_annotation_forms.opaque"),
            "opaque source group was serialized: {groups:?}"
        );
        assert!(
            captured
                .manifest()
                .assessment()
                .losses()
                .iter()
                .any(|loss| loss.reason() == CaptureLossReason::Overloads)
        );
    }
}

#[test]
fn runtime_builtin_overload_spelling_survives_a_same_module_type_shadow_on_replay() {
    fn source(annotation: &str) -> String {
        format!(
            r#"
import builtins as _builtins
import typing as _typing

_overload = _typing.overload
_get_overloads = getattr(_typing, "get_overloads", None)
if _get_overloads is None:
    try:
        import typing_extensions as _typing_extensions
    except ModuleNotFoundError:
        pass
    else:
        _extension_get_overloads = getattr(_typing_extensions, "get_overloads", None)
        _extension_overload = getattr(_typing_extensions, "overload", None)
        if callable(_extension_get_overloads) and callable(_extension_overload):
            _get_overloads = _extension_get_overloads
            _overload = _extension_overload

class int:
    pass
    def __init__(self): pass

@_overload
def choose(value: _builtins.int) -> _builtins.int: ...

@_overload
def choose(value: _builtins.str) -> _builtins.str: ...

def choose(value): return value

if _get_overloads is not None:
    _get_overloads(choose)[0].__annotations__ = {{"value": {annotation}, "return": {annotation}}}
"#
        )
    }

    let provider_available = runtime_overload_provider_available().unwrap();

    let capture_source = |annotation: &str| {
        pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
            py.import("sys")?
                .getattr("modules")?
                .call_method1("pop", ("capture_overload_shadow", py.None()))?;
            Ok(())
        })
        .unwrap();
        Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_overloads(true))
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .unwrap()
            .module_from_str(&source(annotation), "capture_overload_shadow")
            .unwrap()
            .capture()
            .unwrap()
    };
    let builtin = capture_source("_builtins.int");
    let ambiguous = capture_source("\"int\"");
    let builtin_envelope: Value = serde_json::from_slice(builtin.artifact().bytes()).unwrap();
    let ambiguous_envelope: Value = serde_json::from_slice(ambiguous.artifact().bytes()).unwrap();
    let builtin_extension = &builtin_envelope["extensions"]["pyo3_bindgen.overloads"];
    if !provider_available {
        assert!(
            builtin
                .manifest()
                .assessment()
                .losses()
                .iter()
                .any(|loss| loss.reason() == CaptureLossReason::OverloadsUnavailable),
            "fixture has neither typing nor typing_extensions.get_overloads; capture must report OverloadsUnavailable"
        );
        if let Some(groups) = builtin_extension["groups"].as_array() {
            assert!(
                groups
                    .iter()
                    .all(|group| group["path"] != "capture_overload_shadow.choose"),
                "overload facts were captured without an inspection provider: {groups:?}"
            );
        }
        return;
    }
    assert!(
        builtin_extension.is_object(),
        "overload inspection provider exists but no overload extension was captured: {builtin_extension}"
    );
    overload_validator().validate(builtin_extension).unwrap();
    let groups = builtin_extension["groups"].as_array().unwrap();
    let builtin_choose = groups
        .iter()
        .find(|group| group["path"] == "capture_overload_shadow.choose")
        .expect("provider-backed capture omitted the overload group");
    assert_eq!(
        builtin_choose["signatures"][0]["parameters"][0]["annotation"],
        "builtins.int"
    );
    let ambiguous_choose = ambiguous_envelope["extensions"]["pyo3_bindgen.overloads"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["path"] == "capture_overload_shadow.choose")
        .unwrap();
    assert_eq!(
        ambiguous_choose["signatures"][0]["parameters"][0]["annotation"],
        "int"
    );
    assert_ne!(builtin.raw_sha256(), ambiguous.raw_sha256());
    assert_eq!(
        builtin.schema().modules[0].classes[0].name,
        "capture_overload_shadow.int"
    );

    let replay = |captured: &pyo3_bindgen_engine::capture::CaptureOutput| {
        let extension_json = serde_json::to_vec(
            &serde_json::from_slice::<Value>(captured.artifact().bytes()).unwrap()["extensions"],
        )
        .unwrap();
        let metadata =
            ExternalIrMetadata::from_extensions_json(captured.schema(), &extension_json).unwrap();
        Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_overloads(true))
            .with_external_ir_metadata(metadata)
            .unwrap()
            .modules_from_ir(captured.schema().clone())
            .unwrap()
            .generate()
            .unwrap()
            .to_string()
    };
    let builtin_replay = replay(&builtin);
    let ambiguous_replay = replay(&ambiguous);
    let overload = builtin_replay.find("choose_overload_1").unwrap();
    let next = builtin_replay.find("choose_overload_2").unwrap();
    let builtin_signature = &builtin_replay[overload..next];
    let builtin_signature = builtin_signature.split_once(" {").unwrap().0;
    assert!(builtin_signature.contains("i64"), "{builtin_signature}");
    assert!(
        !builtin_signature.contains("capture_overload_shadow"),
        "{builtin_signature}"
    );
    assert_ne!(builtin_replay, ambiguous_replay);
    let overload = ambiguous_replay.find("choose_overload_1").unwrap();
    let next = ambiguous_replay.find("choose_overload_2").unwrap();
    let ambiguous_signature = ambiguous_replay[overload..next].split_once(" {").unwrap().0;
    assert!(
        ambiguous_signature.contains("p_value : & int"),
        "{ambiguous_signature}"
    );
}

#[test]
fn overload_capture_respects_envelope_byte_limit() {
    let failure = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_capture(
            CaptureOptions::default()
                .with_allow_partial(true)
                .with_max_bytes(256),
        )
        .unwrap()
        .module_from_str(source(), "capture_overloads_limit")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(failure.code(), "capture_byte_limit_exceeded");
}

#[test]
fn overload_metadata_counts_against_capture_model_budget() {
    let failure = Codegen::new(config())
        .with_budget(GenerationBudget {
            max_model_nodes: 8,
            ..GenerationBudget::default()
        })
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source(), "capture_overloads_model_limit")
        .unwrap()
        .capture()
        .unwrap_err();
    assert!(matches!(
        failure.error(),
        Some(PyBindgenError::ResourceLimitExceeded(_))
    ));
}
