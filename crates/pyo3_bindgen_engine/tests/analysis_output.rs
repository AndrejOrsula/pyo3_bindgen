#![allow(clippy::unwrap_used)]
use jsonschema::draft202012;
use pyo3_bindgen_engine::analysis::{
    AnalysisOutputFailureKind, AnalysisOutputOptions, PrecisionPolicy,
};
use pyo3_bindgen_engine::{Codegen, Config, SchemaIr};
use serde_json::{Value, json};
use sha2::Sha256;

fn codegen() -> Codegen {
    configured_codegen(Config::default())
}

fn configured_codegen(config: Config) -> Codegen {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"analysis_output","is_package":false,"functions":[
          {"name":"analysis_output.f","kind":"Function","params":[
            {"name":"value","kind":"PositionalOrKeyword","annotation":"int"}
          ],"return_type":"Any"},
          {"name":"analysis_output.g","kind":"Function","return_type":"Missing"}
        ]}]}"#,
    )
    .unwrap();
    Codegen::new(config).modules_from_ir(schema).unwrap()
}

#[test]
fn canonical_sidecar_keeps_selected_rust_and_analysis_identity() {
    use sha2::Digest;
    let reference = codegen().generate_artifact_with_analysis().unwrap();
    let output = codegen()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert_eq!(output.analyzed().analysis(), reference.analysis());
    assert_eq!(
        output.analyzed().generated().artifact.bytes(),
        reference.generated().artifact.bytes()
    );
    assert!(output.assessment().is_none());
    let bytes = output.sidecar().bytes();
    assert_eq!(bytes.last(), Some(&b'\n'));
    assert!(!bytes[..bytes.len() - 1].contains(&b'\n'));
    let value: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(value["operation_id"], reference.analysis().operation_id());
    assert_eq!(value["source_kind"], "external_ir");
    assert_eq!(value["options"]["mode"], "observed");
    assert_eq!(value["options"]["capture_ownership"], false);
    assert_eq!(value["rust"]["bytes"], reference.generated().artifact.len());
    assert_eq!(
        value["rust"]["sha256"],
        format!(
            "{:x}",
            Sha256::digest(reference.generated().artifact.bytes())
        )
    );
    assert!(value["precision"].is_null());
    assert_eq!(value["positions"].as_array().unwrap().len(), 3);
    assert_eq!(
        value["positions"][0]["identity"],
        json!({"symbol":"analysis_output.f", "symbol_kind":"function", "position":{"kind":"parameter","ordinal":0}})
    );
    assert_eq!(
        value["positions"][0]["mappings"][0]["emitted_type"],
        ":: core :: primitive :: i64"
    );
    let repeated = codegen()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert_eq!(bytes, repeated.sidecar().bytes());
}

#[test]
fn sidecar_byte_limit_is_inclusive_and_counts_the_final_newline() {
    let output = codegen()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let length = output.sidecar().len();
    let exact = codegen()
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_max_bytes(length),
        )
        .unwrap();
    assert_eq!(output.sidecar().bytes(), exact.sidecar().bytes());
    for limit in [0, length - 1] {
        let failure = codegen()
            .generate_artifact_with_analysis_output(
                AnalysisOutputOptions::default().with_max_bytes(limit),
            )
            .unwrap_err();
        assert_eq!(failure.kind(), AnalysisOutputFailureKind::ByteLimit);
        assert_eq!(failure.code(), "analysis_byte_limit_exceeded");
        let retained = failure.generated_artifact().unwrap();
        assert_eq!(
            retained.artifact.bytes(),
            output.analyzed().generated().artifact.bytes()
        );
        assert_eq!(retained.report, output.analyzed().generated().report);
        assert_eq!(failure.report(), &retained.report);
        let exceeded = failure.byte_limit_exceeded().unwrap();
        assert_eq!(exceeded.limit(), limit);
        assert!(exceeded.observed() > limit as u128);
        if limit > 0 {
            assert_eq!(exceeded.observed(), length as u128);
        }
        assert_eq!(
            failure.report().operation_id.as_deref(),
            Some(output.analyzed().analysis().operation_id())
        );
        assert!(failure.report().complete);
    }
}

#[test]
fn accepted_precision_is_serialized_and_rejection_precedes_byte_limit() {
    let policy = PrecisionPolicy::new(1);
    let reference = codegen()
        .generate_artifact_with_precision(policy.clone())
        .unwrap();
    let output = codegen()
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_precision(policy),
        )
        .unwrap();
    assert_eq!(output.assessment(), Some(reference.assessment()));
    assert_eq!(
        output.analyzed().analysis(),
        reference.analyzed().analysis()
    );
    let value: Value = serde_json::from_slice(output.sidecar().bytes()).unwrap();
    assert_eq!(value["precision"]["matching_positions"], 1);
    assert_eq!(value["precision"]["explicit_any_positions"], 1);
    assert_eq!(value["precision"]["policy"]["maximum"], 1);
    let failure = codegen()
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default()
                .with_precision(PrecisionPolicy::new(0))
                .with_max_bytes(0),
        )
        .unwrap_err();
    assert_eq!(failure.kind(), AnalysisOutputFailureKind::Precision);
    assert_eq!(failure.code(), "precision_limit_exceeded");
    assert!(failure.precision_failure().is_some());
    assert!(failure.byte_limit_exceeded().is_none());
    assert!(failure.generated_artifact().is_none());
}

#[test]
fn strict_schema_accepts_the_corpus_and_rejects_independent_invalid_documents() {
    let validator = draft202012::new(
        &serde_json::from_str::<Value>(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schemas/analysis.json"
        )))
        .unwrap(),
    )
    .unwrap();
    let mut documents = Vec::new();
    for schema in [
        include_str!("fixtures/compatibility/schema.json"),
        r#"{"modules":[{"name":"empty","is_package":false}]}"#,
    ] {
        let generated = Codegen::default()
            .modules_from_ir(serde_json::from_str(schema).unwrap())
            .unwrap()
            .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
            .unwrap();
        documents.push(serde_json::from_slice::<Value>(generated.sidecar().bytes()).unwrap());
    }
    let generated = codegen()
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_precision(PrecisionPolicy::new(1)),
        )
        .unwrap();
    let reference: Value = serde_json::from_slice(generated.sidecar().bytes()).unwrap();
    documents.push(reference.clone());
    let live = Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    })
    .with_analysis()
    .unwrap()
    .module_from_str(
        include_str!("fixtures/compatibility/module.py"),
        "compatibility_live",
    )
    .unwrap()
    .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
    .unwrap();
    let live: Value = serde_json::from_slice(live.sidecar().bytes()).unwrap();
    assert_eq!(live["source_kind"], "live");
    documents.push(live);
    for document in documents {
        let errors: Vec<_> = validator
            .iter_errors(&document)
            .map(|error| error.to_string())
            .collect();
        assert!(errors.is_empty(), "{errors:?}");
    }
    for (pointer, replacement) in [
        ("/operation_id", json!("op-bad:fnv1a64:0000000000000000")),
        ("/rust/sha256", json!("ABCDEF0123456789".repeat(4))),
        ("/rust/bytes", json!(-1)),
        ("/options/capture_ownership", json!("true")),
        ("/positions/0/identity/position/ordinal", json!(-1)),
        (
            "/positions/0/identity/position",
            json!({"kind":"return","ordinal":0}),
        ),
        ("/positions/0/mappings/0/direction", json!("invented")),
        (
            "/positions/0/mappings/0/locations/0/scope",
            json!({"kind":"trait"}),
        ),
        (
            "/positions/0/mappings/0/components/0/owned_reasons",
            json!(["unknown_reason"]),
        ),
        ("/precision/policy/reasons", json!(["mapped"])),
        ("/precision/policy/reasons", json!([])),
        ("/precision/maximum", json!(0)),
    ] {
        let mut invalid = reference.clone();
        if let Some(destination) = invalid.pointer_mut(pointer) {
            *destination = replacement;
        } else {
            // An unknown field in a strict nested object must also be rejected.
            assert_eq!(pointer, "/precision/maximum");
            invalid["precision"]["maximum"] = replacement;
        }
        assert!(!validator.is_valid(&invalid), "accepted invalid {pointer}");
    }
    let mut invalid = reference;
    invalid["typo"] = json!(true);
    assert!(!validator.is_valid(&invalid));
}

#[test]
fn canonical_options_and_scoped_positions_survive_wire_projection() {
    use pyo3_bindgen_engine::Config;
    let one = configured_codegen(Config {
        enum_raw_fallback_paths: vec!["z.Enum".into(), "a.Enum".into(), "z.Enum".into()],
        blocklist_names: vec!["z".into(), "a".into(), "z".into()],
        ..Config::default()
    })
    .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
    .unwrap();
    let two = configured_codegen(Config {
        enum_raw_fallback_paths: vec!["a.Enum".into(), "z.Enum".into()],
        blocklist_names: vec!["a".into(), "z".into()],
        ..Config::default()
    })
    .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
    .unwrap();
    assert_eq!(one.sidecar().bytes(), two.sidecar().bytes());
    let scoped = codegen()
        .generate_artifact_with_analysis_output(
            AnalysisOutputOptions::default().with_precision(
                PrecisionPolicy::new(0)
                    .with_symbols(["analysis_output.f"])
                    .unwrap(),
            ),
        )
        .unwrap();
    let scoped: Value = serde_json::from_slice(scoped.sidecar().bytes()).unwrap();
    assert_eq!(scoped["positions"].as_array().unwrap().len(), 2);
    assert_eq!(
        scoped["precision"]["policy"]["symbols"],
        json!(["analysis_output.f"])
    );
    assert_eq!(scoped["precision"]["matching_positions"], 0);
}

#[test]
fn sidecar_exposes_the_ownership_option_that_already_changes_identity() {
    let config = Config {
        generate_dependencies: false,
        traverse_submodules: false,
        ..Config::default()
    };
    let plain = Codegen::new(config);
    let opted = plain.clone().with_analysis().unwrap();
    let generate = |codegen: Codegen| {
        codegen
            .module_from_str("def f(value: int) -> int: return value", "ownership_option")
            .unwrap()
            .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
            .unwrap()
    };
    let plain = generate(plain);
    let opted = generate(opted);
    assert_eq!(
        plain.analyzed().generated().artifact.bytes(),
        opted.analyzed().generated().artifact.bytes()
    );
    assert_ne!(
        plain.analyzed().analysis().operation_id(),
        opted.analyzed().analysis().operation_id()
    );
    let plain: Value = serde_json::from_slice(plain.sidecar().bytes()).unwrap();
    let opted: Value = serde_json::from_slice(opted.sidecar().bytes()).unwrap();
    assert_eq!(plain["options"]["capture_ownership"], false);
    assert_eq!(opted["options"]["capture_ownership"], true);
}

#[test]
fn live_analysis_without_deduplication_requires_ownership_opt_in() {
    let config = Config {
        generate_dependencies: false,
        traverse_submodules: false,
        deduplicate_inherited_members: false,
        ..Config::default()
    };
    let generate = |codegen: Codegen| {
        codegen
            .module_from_str(
                "def f(value: int) -> int: return value",
                "ownership_required",
            )
            .unwrap()
            .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
    };
    let failure = generate(Codegen::new(config.clone()))
        .expect_err("live analysis without deduplication must require with_analysis");
    assert_eq!(
        failure.to_string(),
        "Failed to generate Rust code: live analysis with deduplicate_inherited_members=false requires Codegen::with_analysis before source registration"
    );
    generate(Codegen::new(config).with_analysis().unwrap())
        .expect("opted-in live analysis without deduplication must generate");
}

#[test]
fn delivery_limits_do_not_replace_rust_limits_or_generation_errors() {
    use pyo3_bindgen_engine::{GenerationBudget, PyBindgenError, ResourceKind};
    let reference = codegen().generate_artifact_with_report().unwrap();
    let accepted = codegen()
        .with_budget(GenerationBudget {
            max_output_bytes: reference.artifact.len(),
            ..GenerationBudget::default()
        })
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert!(accepted.sidecar().len() > reference.artifact.len());
    let rejected = codegen()
        .with_budget(GenerationBudget {
            max_output_bytes: 0,
            ..GenerationBudget::default()
        })
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default().with_max_bytes(0))
        .unwrap_err();
    assert_eq!(rejected.kind(), AnalysisOutputFailureKind::Generation);
    assert!(
        matches!(rejected.generation_error(), Some(PyBindgenError::ResourceLimitExceeded(error)) if error.kind == ResourceKind::OutputBytes)
    );
    assert!(rejected.byte_limit_exceeded().is_none());
    assert!(rejected.generated_artifact().is_none());
}

#[cfg(not(any(PyPy, GraalPy)))]
#[test]
fn byte_limited_analysis_retains_artifact_without_reexecuting_live_source() {
    use pyo3::Python;
    use pyo3::types::PyAnyMethods;

    const PROBE: &str = "_pyo3_bindgen_analysis_output_source_count";
    Python::initialize();
    Python::attach(|py| {
        let modules = py.import("sys").unwrap().getattr("modules").unwrap();
        let _ = modules.call_method1("pop", (PROBE, py.None()));
        let source = format!(
            "import sys\nsys.modules['{PROBE}'] = sys.modules.get('{PROBE}', 0) + 1\ndef answer(value: int) -> int: return value\n"
        );
        let codegen = Codegen::new(Config::default())
            .with_analysis()
            .unwrap()
            .module_from_str(&source, "analysis_output_source_count")
            .unwrap();
        let failure = codegen
            .generate_artifact_with_analysis_output(
                AnalysisOutputOptions::default().with_max_bytes(0),
            )
            .unwrap_err();

        assert_eq!(failure.kind(), AnalysisOutputFailureKind::ByteLimit);
        assert_eq!(
            failure.generated_artifact().unwrap().report,
            *failure.report()
        );
        let count: usize = modules.get_item(PROBE).unwrap().extract().unwrap();
        assert_eq!(
            count, 1,
            "live source should execute once during generation"
        );
        let _ = modules.call_method1("pop", (PROBE, py.None()));
    });
}
