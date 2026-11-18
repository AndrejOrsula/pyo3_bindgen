#![allow(clippy::unwrap_used)]
use std::collections::BTreeMap;

use pyo3::ffi::Py_IsInitialized;
use pyo3_bindgen_engine::capture::{
    CaptureFailure, CaptureFailureKind, CaptureLossReason, CaptureOptions, CaptureOutput,
};
use pyo3_bindgen_engine::{
    Codegen, Config, GenerationBudget, GenerationOptions, PyBindgenError, ResourceKind, SchemaIr,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::process::Command;
use std::time::Duration;
use std::{env, iter, str};

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

#[cfg(feature = "numpy")]
fn embedded_numpy_available() -> bool {
    use pyo3::prelude::*;

    Python::initialize();
    Python::attach(|py| {
        let importlib_util = py.import("importlib.util").unwrap();
        if importlib_util
            .call_method1("find_spec", ("numpy",))
            .unwrap()
            .is_none()
        {
            return false;
        }
        py.import("numpy")
            .expect("NumPy is installed but cannot be imported by the embedded interpreter");
        true
    })
}

#[cfg(feature = "numpy")]
#[test]
fn typed_numpy_capture_retains_exact_spelling_and_disabled_policy_keeps_default_bytes() {
    if !embedded_numpy_available() {
        eprintln!("skipping typed NumPy capture assertions: embedded Python has no NumPy");
        return;
    }
    let source = "import numpy as np, typing\ndef array(value: typing.List[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]) -> typing.Optional[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]: return None\nclass Box:\n    @property\n    def value(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return np.zeros((2, 2), dtype=np.float32)\n";
    let capture = |typed_numpy: bool, disable_after_registration: bool| {
        let codegen = Codegen::default()
            .with_generation_options(GenerationOptions::new().with_typed_numpy(typed_numpy))
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .unwrap()
            .module_from_str(source, "capture_typed_numpy")
            .unwrap();
        let codegen = if disable_after_registration {
            codegen.with_generation_options(GenerationOptions::new().with_typed_numpy(false))
        } else {
            codegen
        };
        codegen.capture().unwrap()
    };
    let baseline = capture(false, false);
    let disabled_after_normalization = capture(true, true);
    assert_eq!(
        disabled_after_normalization.artifact().bytes(),
        baseline.artifact().bytes()
    );
    assert_eq!(
        disabled_after_normalization.raw_sha256(),
        baseline.raw_sha256()
    );

    let enabled = capture(true, false);
    let canonical = "numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]";
    let module = &enabled.schema().modules[0];
    assert_eq!(
        module.functions[0].return_type,
        format!("Optional[{canonical}]")
    );
    assert_eq!(
        module.functions[0].params[0].annotation,
        format!("list[{canonical}]")
    );
    assert_eq!(module.classes[0].properties[0].py_type, canonical);
    assert!(
        !enabled.manifest().assessment().complete(),
        "partial capture must preserve its existing representation losses"
    );

    let replay = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .modules_from_ir(enabled.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(
        replay
            .artifact
            .contents()
            .contains("PyArray2<::core::primitive::f32>")
    );
    assert!(replay.artifact.contents().contains("Option<"));
    assert!(replay.artifact.contents().contains("&[::pyo3::Bound"));
}

fn empty(options: CaptureOptions) -> Result<CaptureOutput, CaptureFailure> {
    Codegen::new(config())
        .with_capture(options)
        .unwrap()
        .module_from_str("", "capture_empty")
        .unwrap()
        .capture()
}

fn validator() -> jsonschema::Validator {
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = jsonschema::Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/schema_ir.json")).unwrap(),
        )
        .unwrap()
        .add(
            format!("{base}analysis.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/analysis.json")).unwrap(),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(
            &serde_json::from_str::<Value>(include_str!("../../../schemas/capture.json")).unwrap(),
        )
        .unwrap()
}

#[test]
fn capture_public_envelope_is_deterministic_bounded_and_independently_identified() {
    let first = empty(CaptureOptions::default()).unwrap();
    let second = empty(CaptureOptions::default()).unwrap();
    assert_eq!(first.artifact().bytes(), second.artifact().bytes());
    assert_eq!(first.raw_sha256(), second.raw_sha256());
    assert!(first.manifest().assessment().complete());
    assert_eq!((first.manifest().packages()).len(), 0);
    assert!(first.manifest().provenance().is_empty());
    let wire = first.artifact().bytes();
    assert!(wire.ends_with(b"}\n"));
    assert!(!wire[..wire.len() - 1].contains(&b'\n'));
    assert!(wire.starts_with(b"{\"schema\":{\"modules\":["));
    let value: Value = serde_json::from_slice(wire).unwrap();
    validator().validate(&value).unwrap();
    let expected = concat!(
        "{\"modules\":[{\"name\":\"capture_empty\",\"docstring\":null,\"is_package\":false,",
        "\"classes\":[],\"enums\":[],\"functions\":[],\"properties\":[],\"submodules\":[],",
        "\"prelude\":[],\"imports\":[],\"type_vars\":[]}]}"
    );
    assert_eq!(serde_json::to_string(first.schema()).unwrap(), expected);
    assert_eq!(first.manifest().schema_bytes(), expected.len());
    assert_eq!(
        first.manifest().schema_sha256(),
        format!("{:x}", Sha256::digest(expected.as_bytes()))
    );
    assert_eq!(first.raw_sha256(), format!("{:x}", Sha256::digest(wire)));
    assert_ne!(first.raw_sha256(), first.manifest().schema_sha256());
    let manifest = &value["extensions"]["pyo3_bindgen.capture"];
    assert_eq!(
        manifest["assessment"],
        json!({"discovery":{"complete":true,"observations":[]},"representation":{"complete":true,"losses":[]},"complete":true})
    );
    for forbidden in [
        "timestamp",
        "executable",
        "PYTHONPATH",
        "source_code",
        "/home/",
        "private hierarchy failure",
    ] {
        assert!(
            !str::from_utf8(wire).unwrap().contains(forbidden),
            "{forbidden}"
        );
    }
    assert_eq!(
        empty(CaptureOptions::default().with_max_bytes(wire.len()))
            .unwrap()
            .artifact()
            .bytes(),
        wire
    );
    for limit in [0, 1, wire.len() - 1] {
        let failure = empty(CaptureOptions::default().with_max_bytes(limit)).unwrap_err();
        assert_eq!(failure.kind(), CaptureFailureKind::ByteLimit);
        assert_eq!(failure.code(), "capture_byte_limit_exceeded");
        assert_eq!(failure.byte_limit().unwrap().limit(), limit);
        assert!(failure.byte_limit().unwrap().observed() > limit as u128);
        assert!(failure.assessment().unwrap().complete());
    }
}

#[test]
fn capture_large_utf8_envelope_limits_count_serialized_bytes() {
    let provenance = (0..32)
        .map(|index| (format!("entry_{index:02}"), "☃\n".repeat(1000)))
        .collect();
    let options = CaptureOptions::default()
        .with_provenance(provenance)
        .unwrap();
    let captured = empty(options.clone()).unwrap();
    let bytes = captured.artifact().bytes();
    assert!(bytes.len() > 131_072);
    assert_eq!(
        captured.raw_sha256(),
        format!("{:x}", Sha256::digest(bytes))
    );
    assert_eq!(
        empty(options.clone().with_max_bytes(bytes.len()))
            .unwrap()
            .artifact()
            .bytes(),
        bytes
    );
    let rejected = empty(options.with_max_bytes(bytes.len() - 1)).unwrap_err();
    assert_eq!(rejected.byte_limit().unwrap().limit(), bytes.len() - 1);
    assert!(rejected.assessment().unwrap().complete());
    let text = str::from_utf8(bytes).unwrap();
    assert!(text.chars().count() < bytes.len());
    assert_eq!(
        captured.manifest().schema_sha256(),
        empty(CaptureOptions::default())
            .unwrap()
            .manifest()
            .schema_sha256()
    );
    validator()
        .validate(&serde_json::from_slice::<Value>(bytes).unwrap())
        .unwrap();
}

#[test]
fn capture_strict_refuses_representation_losses_and_partial_retains_them() {
    let source = "async def answer(value: int = 3) -> int: return value";
    let acquire = |partial| {
        Codegen::new(config())
            .with_capture(CaptureOptions::default().with_allow_partial(partial))
            .unwrap()
            .module_from_str(source, "capture_async")
            .unwrap()
    };
    let failure = acquire(false).capture().unwrap_err();
    assert_eq!(failure.kind(), CaptureFailureKind::Incomplete);
    assert!(failure.assessment().unwrap().discovery().complete());
    assert!(
        failure
            .assessment()
            .unwrap()
            .losses()
            .iter()
            .any(|loss| loss.reason() == CaptureLossReason::AsyncSemantics)
    );
    let partial = acquire(true).capture().unwrap();
    assert_eq!(
        failure.assessment().unwrap(),
        partial.manifest().assessment()
    );
    let wire: Value = serde_json::from_slice(partial.artifact().bytes()).unwrap();
    validator().validate(&wire).unwrap();
    assert!(wire["extensions"]["pyo3_bindgen.capture"]["assessment"]["representation"]["losses"].as_array().unwrap().contains(&json!({"symbol":"capture_async.answer","position":{"kind":"return"},"reason":"async_semantics"})));
    Codegen::new(config())
        .modules_from_ir(partial.schema().clone())
        .unwrap()
        .generate()
        .unwrap();
}

#[test]
fn capture_source_uncertainty_is_separate_from_representational_loss() {
    let source = "def __dir__(): return ['missing']\ndef __getattr__(name):\n    if name == 'missing': raise RuntimeError('private discovery message /secret/path')\n    raise AttributeError(name)";
    let acquire = |partial| {
        Codegen::new(config())
            .with_capture(CaptureOptions::default().with_allow_partial(partial))
            .unwrap()
            .module_from_str(source, "capture_unknown_source")
            .unwrap()
    };
    let strict = acquire(false).capture().unwrap_err();
    assert_eq!(strict.kind(), CaptureFailureKind::Incomplete);
    let assessment = strict.assessment().unwrap();
    assert!(!assessment.discovery().complete());
    assert!(assessment.representation_complete());
    assert!(
        assessment
            .discovery()
            .observations()
            .iter()
            .any(|event| event.code() == "attribute_access_failed")
    );
    let partial = acquire(true).capture().unwrap();
    assert_eq!(partial.manifest().assessment(), assessment);
    let value: Value = serde_json::from_slice(partial.artifact().bytes()).unwrap();
    validator().validate(&value).unwrap();
    let text = str::from_utf8(partial.artifact().bytes()).unwrap();
    assert!(!text.contains("private discovery message"));
    assert!(!text.contains("/secret/path"));
}

#[test]
fn capture_activation_guard_and_existing_budget_are_enforced() {
    assert!(
        Codegen::new(config())
            .module_from_str("", "capture_late")
            .unwrap()
            .with_capture(CaptureOptions::default())
            .is_err()
    );
    assert!(
        Codegen::new(config())
            .modules_from_ir(SchemaIr {
                modules: Vec::new()
            })
            .unwrap()
            .with_capture(CaptureOptions::default())
            .is_err()
    );
    assert!(
        Codegen::new(config())
            .module_from_str("", "capture_missing_optin")
            .unwrap()
            .capture()
            .is_err()
    );
    for (budget, kind) in [
        (
            GenerationBudget {
                max_definitions: 0,
                ..GenerationBudget::default()
            },
            ResourceKind::Definitions,
        ),
        (
            GenerationBudget {
                max_model_nodes: 0,
                ..GenerationBudget::default()
            },
            ResourceKind::ModelNodes,
        ),
        (
            GenerationBudget {
                max_output_bytes: 0,
                ..GenerationBudget::default()
            },
            ResourceKind::OutputBytes,
        ),
        (
            GenerationBudget {
                max_wall_time: Duration::ZERO,
                ..GenerationBudget::default()
            },
            ResourceKind::WallTime,
        ),
    ] {
        let failure = Codegen::new(config())
            .with_capture(CaptureOptions::default())
            .unwrap()
            .with_budget(budget)
            .module_from_str("", "capture_budget_public")
            .unwrap()
            .capture()
            .unwrap_err();
        assert!(
            matches!(failure.error(), Some(PyBindgenError::ResourceLimitExceeded(error)) if error.kind == kind),
            "{failure}"
        );
    }
}

#[test]
fn capture_options_are_canonical_and_do_not_apply_replay_emission_policy() {
    let options = CaptureOptions::default()
        .with_distributions(["Missing_Capture..TEST", "missing-capture-test"])
        .unwrap();
    assert_eq!(options.distributions(), &["missing-capture-test"]);
    for invalid in ["", "bad/name", "_bad", "bad-", " café"] {
        assert!(
            CaptureOptions::default()
                .with_distributions([invalid])
                .is_err()
        );
    }
    assert!(
        CaptureOptions::default()
            .with_distributions(iter::repeat_n("valid", 257))
            .is_err()
    );
    assert!(
        CaptureOptions::default()
            .with_provenance(BTreeMap::from([("x".into(), "x".repeat(4097))]))
            .is_err()
    );
    let options = options
        .with_provenance(BTreeMap::from([(
            "revision".into(),
            "explicit test input".into(),
        )]))
        .unwrap();
    let first = empty(options.clone()).unwrap();
    assert_eq!(first.manifest().packages()[0].version(), None);
    let second = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_call_builders(true))
        .with_capture(options)
        .unwrap()
        .module_from_str("", "capture_empty")
        .unwrap()
        .capture()
        .unwrap();
    assert_eq!(first.artifact().bytes(), second.artifact().bytes());
    assert_eq!(
        first.manifest().provenance()["revision"],
        "explicit test input"
    );
}

#[test]
fn capture_wire_oracle_rejects_unknown_fields_and_inconsistent_completeness() {
    let valid: Value =
        serde_json::from_slice(empty(CaptureOptions::default()).unwrap().artifact().bytes())
            .unwrap();
    let oracle = validator();
    for (pointer, replacement) in [
        (
            "/extensions/pyo3_bindgen.capture/schema/sha256",
            json!("wrong"),
        ),
        (
            "/extensions/pyo3_bindgen.capture/assessment/complete",
            json!(false),
        ),
        (
            "/extensions/pyo3_bindgen.capture/assessment/representation/complete",
            json!(false),
        ),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(pointer).unwrap() = replacement;
        assert!(!oracle.is_valid(&invalid), "{pointer}");
    }
    let mut extra = valid.clone();
    extra["extensions"]["pyo3_bindgen.capture"]["unknown"] = json!(true);
    assert!(!oracle.is_valid(&extra));
    let mut unrelated = valid;
    unrelated["extensions"]["unrelated"] = json!({"version":47});
    assert!(oracle.is_valid(&unrelated));
}

#[test]
fn capture_nonlive_rejection_does_not_initialize_python() {
    const TEST: &str = "capture_nonlive_rejection_does_not_initialize_python";
    const MARKER: &str = "PYO3_BINDGEN_CAPTURE_NO_PYTHON_CHILD";
    if env::var_os(MARKER).is_some() {
        // SAFETY: Py_IsInitialized only reads process-global interpreter state and is
        // documented for use before interpreter initialization; it requires no GIL.
        assert_eq!(unsafe { Py_IsInitialized() }, 0);
        assert!(
            Codegen::default()
                .with_capture(CaptureOptions::default())
                .unwrap()
                .capture()
                .is_err()
        );
        assert!(
            Codegen::default()
                .with_capture(CaptureOptions::default())
                .unwrap()
                .modules_from_ir(SchemaIr {
                    modules: Vec::new()
                })
                .unwrap()
                .capture()
                .is_err()
        );
        // SAFETY: Py_IsInitialized only reads process-global interpreter state and is
        // documented for use before interpreter initialization; it requires no GIL.
        assert_eq!(unsafe { Py_IsInitialized() }, 0);
        return;
    }
    let result = Command::new(env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(MARKER, "1")
        .env("PYTHONHOME", "/definitely/absent/capture-python-home")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "child test {TEST} failed with {}; stdout:\n{}\nstderr:\n{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
