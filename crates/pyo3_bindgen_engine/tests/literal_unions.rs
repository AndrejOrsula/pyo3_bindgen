#![allow(clippy::unwrap_used)]
use pyo3::types::PyAnyMethods;
use pyo3_bindgen_engine::{Codegen, GenerationOptions, SchemaIr};
use serde_json::Value;
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/generated_text.rs"]
mod generated_text;

const IR: &str = r#"{"modules":[{"name":"literal_probe","is_package":false,
  "classes":[{"name":"literal_probe.Pyo3BindgenLiteralUnion","methods":[],"properties":[]}],
  "functions":[
    {"name":"literal_probe.echo","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal['ready', 1, True]","has_default":false}],
      "return_type":"Literal['ready', 1, True]"},
    {"name":"literal_probe.int_only","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[1]","has_default":false}],
      "return_type":"Literal[1]"},
    {"name":"literal_probe.bool_only","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[True]","has_default":false}],
      "return_type":"Literal[True]"},
    {"name":"literal_probe.bad_int","kind":"Function","params":[],"return_type":"Literal[1]"},
    {"name":"literal_probe.bad_bool","kind":"Function","params":[],"return_type":"Literal[True]"},
    {"name":"literal_probe.bad_overflow","kind":"Function","params":[],"return_type":"Literal[9223372036854775807]"},
    {"name":"literal_probe.optional","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Optional[Literal['ready', 1, True]]","has_default":false}],
      "return_type":"Optional[Literal['ready', 1, True]]"},
    {"name":"literal_probe.broad","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"int","has_default":false}],
      "return_type":"int"},
    {"name":"literal_probe.ambiguous","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[1] | int","has_default":false}],
      "return_type":"Literal[1] | int"},
    {"name":"literal_probe.unsupported","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[None]","has_default":false}],
      "return_type":"Literal[None]"},
    {"name":"literal_probe.over_limit","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]","has_default":false}],
      "return_type":"Literal[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32]"}
  ]}]}"#;

fn codegen(options: GenerationOptions) -> Codegen {
    Codegen::default()
        .with_generation_options(options)
        .modules_from_ir(serde_json::from_str::<SchemaIr>(IR).expect("valid IR"))
        .expect("external IR source")
}

#[test]
fn literal_union_policy_is_opt_in_and_preserves_plain_scalar_surface() {
    let baseline = codegen(GenerationOptions::new())
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    let disabled = codegen(GenerationOptions::new().with_literal_unions(false))
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    assert_eq!(
        disabled.analyzed().generated().artifact.bytes(),
        baseline.analyzed().generated().artifact.bytes()
    );
    assert_eq!(disabled.sidecar().bytes(), baseline.sidecar().bytes());

    let enabled = codegen(GenerationOptions::new().with_literal_unions(true))
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    let rust = enabled.analyzed().generated().artifact.contents();
    assert!(
        rust.contains("pub enum Pyo3BindgenLiteralUnion1 {"),
        "{rust}"
    );
    assert!(rust.contains("p_value: ::core::primitive::i64"), "{rust}");
    assert!(rust.contains("p_value: ::std::option::Option<"), "{rust}");
    assert_eq!(
        rust.matches("pub enum Pyo3BindgenLiteralUnion1 {").count(),
        1,
        "{rust}"
    );
    let wire: Value = serde_json::from_slice(enabled.sidecar().bytes()).unwrap();
    assert_eq!(
        wire["options"]["type_families"]["literal_unions"], 1,
        "literal-union option version: {wire}"
    );
    let encoded = wire.to_string();
    assert!(encoded.contains("literal_union_ambiguous"), "{encoded}");
    assert!(encoded.contains("literal_union_unsupported"), "{encoded}");
    assert!(encoded.contains("literal_union_limit"), "{encoded}");
}

#[test]
fn literal_forward_reference_text_is_preserved_for_live_and_external_ir() {
    let options = GenerationOptions::new().with_literal_unions(true);
    let live = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "from typing import Literal\nclass Color: pass\ndef echo(value: Literal[\"Color\"]) -> Literal[\"Color\"]: return value\n",
            "literal_color",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let schema = serde_json::from_str::<SchemaIr>(
        r#"{"modules":[{"name":"literal_color","is_package":false,
        "classes":[{"name":"literal_color.Color","methods":[],"properties":[]}],
        "functions":[{"name":"literal_color.echo","kind":"Function","params":[
          {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal[\"Color\"]","has_default":false}],
          "return_type":"Literal[\"Color\"]"}]}]}"#,
    )
    .unwrap();
    let external = Codegen::default()
        .with_generation_options(options)
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let live_rust = live.artifact.contents();
    let external_rust = external.artifact.contents();
    assert!(
        live_rust.contains("p_value: &Pyo3BindgenLiteralUnion")
            && external_rust.contains("p_value: &Pyo3BindgenLiteralUnion"),
        "live and external IR must lower to the same literal helper type"
    );
    assert_eq!(literal_helpers(live_rust), literal_helpers(external_rust));
    for (source, rust) in [("live", live_rust), ("external IR", external_rust)] {
        assert!(
            rust.contains("p_value: &Pyo3BindgenLiteralUnion"),
            "{source} lowering did not use the literal helper: {rust}"
        );
        assert!(
            rust.contains("if extracted == \"Color\""),
            "{source} literal helper changed the quoted forward reference: {rust}"
        );
    }
}

#[test]
fn external_ir_triple_quoted_literal_values_keep_quotes_and_local_type_names() {
    let annotation = r#"Literal["""a "Color" b""", 'Color']"#;
    let schema = serde_json::from_value::<SchemaIr>(serde_json::json!({
        "modules": [{
            "name": "literal_color",
            "is_package": false,
            "classes": [{"name": "literal_color.Color", "methods": [], "properties": []}],
            "functions": [{
                "name": "literal_color.echo",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "kind": "PositionalOrKeyword",
                    "annotation": annotation,
                    "has_default": false
                }],
                "return_type": annotation
            }]
        }]
    }))
    .unwrap();
    let rust = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .contents()
        .to_owned();
    assert!(
        rust.contains("p_value: &Pyo3BindgenLiteralUnion"),
        "triple-quoted literal values must lower to the literal helper: {rust}"
    );
    assert!(
        rust.contains(r#"if extracted == "a \"Color\" b""#)
            && rust.contains(r#"if extracted == "Color""#),
        "literal helper must keep both exact string values: {rust}"
    );
    assert!(
        rust.contains("-> ::pyo3::PyResult<Pyo3BindgenLiteralUnion>"),
        "quoted literal values must not resolve to the local Color class: {rust}"
    );
}

#[test]
fn external_ir_quoted_forward_references_outside_literal_name_local_types() {
    let schema = serde_json::from_value::<SchemaIr>(serde_json::json!({
        "modules": [{
            "name": "forward_color",
            "is_package": true,
            "submodules": [{
            "name": "forward_color.paint",
            "is_package": false,
            "classes": [{"name": "forward_color.paint.Color", "methods": [], "properties": []}],
            "functions": [{
                "name": "forward_color.paint.pick",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "kind": "PositionalOrKeyword",
                    "annotation": "Optional[\"Color\"]",
                    "has_default": false
                }],
                "return_type": "'Color'"
            }, {
                "name": "forward_color.paint.many",
                "kind": "Function",
                "params": [{
                    "name": "value",
                    "kind": "PositionalOrKeyword",
                    "annotation": "list[\"Color\"]",
                    "has_default": false
                }, {
                    "name": "other",
                    "kind": "PositionalOrKeyword",
                    "annotation": "dict[str, \"forward_color.paint.Color\"]",
                    "has_default": false
                }],
                "return_type": "tuple['Color', \"Color\"]"
            }]
            }]
        }]
    }))
    .unwrap();
    let rust = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .contents()
        .to_owned();
    assert!(
        rust.contains("p_value: ::std::option::Option<Color>,"),
        "a quoted forward reference inside Optional must name the local Color class: {rust}"
    );
    assert!(
        rust.contains(") -> ::pyo3::PyResult<Color> {"),
        "a quoted return annotation must name the local Color class: {rust}"
    );
    assert!(
        rust.contains("p_value: &[Color],")
            && rust
                .contains("p_other: &::std::collections::HashMap<::std::string::String, Color>,")
            && rust.contains(") -> ::pyo3::PyResult<(Color, Color)> {"),
        "quoted names nested in containers must name the local Color class: {rust}"
    );
}

fn literal_helpers(rust: &str) -> &str {
    let start = rust
        .find("    #[derive(Debug, Clone, PartialEq)]\n    pub enum Pyo3BindgenLiteralUnion")
        .expect("literal helper enum");
    &rust[start..]
}

#[test]
fn zero_only_decimal_literals_lower_at_the_external_ir_codegen_seam() {
    let schema = serde_json::from_str::<SchemaIr>(
        r#"{"modules":[{"name":"zero_literals","is_package":false,"functions":[
          {"name":"zero_literals.separated","kind":"Function","params":[],"return_type":"Literal[0_0]"},
          {"name":"zero_literals.leading_zero","kind":"Function","params":[],"return_type":"Literal[00]"},
          {"name":"zero_literals.negative","kind":"Function","params":[],"return_type":"Literal[-0_0]"},
          {"name":"zero_literals.positive","kind":"Function","params":[],"return_type":"Literal[+0_0]"},
          {"name":"zero_literals.nonzero_leading","kind":"Function","params":[],"return_type":"Literal[01]"}
        ]}]}"#,
    )
    .unwrap();
    let generated = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .modules_from_ir(schema)
        .unwrap()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    let rust = generated.analyzed().generated().artifact.contents();
    assert_eq!(
        rust.matches("pub enum Pyo3BindgenLiteralUnion").count(),
        1,
        "{rust}"
    );
    assert!(
        rust.contains("-> ::pyo3::PyResult<Pyo3BindgenLiteralUnion>"),
        "{rust}"
    );
    for name in ["separated", "leading_zero", "negative", "positive"] {
        assert!(generated_text::declares_fn(rust, name), "{rust}");
    }

    let wire: Value = serde_json::from_slice(generated.sidecar().bytes()).unwrap();
    assert_literal_unsupported_at(&wire, "zero_literals.nonzero_leading", "return", None);
}

#[test]
fn late_disable_discards_literal_observation_and_restores_default_identity() {
    let source = "from typing import Literal\ndef echo(value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\n";
    let baseline = Codegen::default()
        .module_from_str(source, "late_literal_probe")
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let normalized_then_disabled = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .module_from_str(source, "late_literal_probe")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_literal_unions(false))
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        normalized_then_disabled.artifact.bytes(),
        baseline.artifact.bytes()
    );
    assert_eq!(
        normalized_then_disabled.report.operation_id,
        baseline.report.operation_id
    );
}

#[test]
fn nested_sources_agree_on_finite_scalar_and_container_fallbacks() {
    let options = GenerationOptions::new().with_literal_unions(true);
    let evaluated = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "from typing import Literal, Optional, List, Tuple\ndef echo(value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\ndef optional(value: Optional[Literal['ready', 1, True]]) -> Optional[Literal['ready', 1, True]]: return value\ndef nested_list(value: List[Literal['a', 'b']]) -> List[Literal['a', 'b']]: return value\ndef nested_tuple(value: Tuple[Literal[1], int]) -> Tuple[Literal[1], int]: return value\n",
            "literal_parity",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    pyo3::Python::attach(|py| {
        py.run(
            pyo3::ffi::c_str!("import sys; sys.modules.pop('literal_parity', None)"),
            None,
            None,
        )
        .unwrap();
    });
    let future = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "from __future__ import annotations\nfrom typing import Literal, Optional, List, Tuple\ndef echo(value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\ndef optional(value: Optional[Literal['ready', 1, True]]) -> Optional[Literal['ready', 1, True]]: return value\ndef nested_list(value: List[Literal['a', 'b']]) -> List[Literal['a', 'b']]: return value\ndef nested_tuple(value: Tuple[Literal[1], int]) -> Tuple[Literal[1], int]: return value\n",
            "literal_parity",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let ir = Codegen::default()
        .with_generation_options(options)
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(
                r#"{"modules":[{"name":"literal_parity","is_package":false,"functions":[
                {"name":"literal_parity.echo","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Literal['ready', 1, True]"}],"return_type":"Literal['ready', 1, True]"},
                {"name":"literal_parity.optional","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Optional[Literal['ready', 1, True]]"}],"return_type":"Optional[Literal['ready', 1, True]]"},
                {"name":"literal_parity.nested_list","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"list[Literal['a', 'b']]"}],"return_type":"list[Literal['a', 'b']]"},
                {"name":"literal_parity.nested_tuple","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"tuple[Literal[1], int]"}],"return_type":"tuple[Literal[1], int]"}
                ]}]}"#,
            )
            .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let signatures = |rust: &str| {
        let mut signatures = rust
            .lines()
            .filter(|line| line.contains("pub fn ") || line.trim_start().starts_with("p_value:"))
            .filter(|line| !line.contains("pyo3_embed_python_source_code"))
            .map(str::trim)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        signatures.sort();
        signatures
    };
    assert_eq!(
        signatures(evaluated.artifact.contents()),
        signatures(future.artifact.contents())
    );
    assert_eq!(
        signatures(evaluated.artifact.contents()),
        signatures(ir.artifact.contents())
    );
    assert!(
        evaluated
            .artifact
            .contents()
            .contains("Pyo3BindgenLiteralUnion")
    );
}

#[test]
fn capture_keeps_static_literal_annotation_for_ir_replay() {
    let options = GenerationOptions::new().with_literal_unions(true);
    let captured = Codegen::default()
        .with_generation_options(options.clone())
        .with_capture(
            pyo3_bindgen_engine::capture::CaptureOptions::default().with_allow_partial(true),
        )
        .unwrap()
        .module_from_str(
            "from typing import Literal\ndef echo(value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\n",
            "literal_capture",
        )
        .unwrap()
        .capture()
        .unwrap();
    let function = &captured.schema().modules[0].functions[0];
    // Python 3.14 captures the deferred STRING annotation, which qualifies module-global
    // typing names; earlier interpreters render the evaluated `Literal` object.
    let expected = if pyo3::Python::attach(|py| py.version_info() >= (3, 14)) {
        "typing.Literal['ready', 1, True]"
    } else {
        "Literal['ready', 1, True]"
    };
    assert_eq!(function.params[0].annotation, expected);
    assert_eq!(function.return_type, expected);
    let replay = Codegen::default()
        .with_generation_options(options)
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(
        replay
            .artifact
            .contents()
            .contains("pub enum Pyo3BindgenLiteralUnion")
    );
}

#[test]
fn unsupported_runtime_literal_reports_fallback_and_capture_loss() {
    let options = GenerationOptions::new().with_literal_unions(true);
    let generated = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "from typing import Literal\ndef unsupported(value: Literal[1.5]) -> Literal[1.5]: return value\n",
            "literal_unsupported_runtime",
        )
        .unwrap()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    let wire = String::from_utf8_lossy(generated.sidecar().bytes());
    assert!(wire.contains("literal_union_unsupported"), "{wire}");
    assert!(
        !generated
            .analyzed()
            .generated()
            .artifact
            .contents()
            .contains("Pyo3BindgenLiteralUnion")
    );

    let captured = Codegen::default()
        .with_generation_options(options)
        .with_capture(
            pyo3_bindgen_engine::capture::CaptureOptions::default().with_allow_partial(true),
        )
        .unwrap()
        .module_from_str(
            "from typing import Literal\ndef unsupported(value): return value\nunsupported.__annotations__ = {'value': Literal[1.5], 'return': Literal[1.5]}\n",
            "literal_unsupported_runtime_capture",
        )
        .unwrap()
        .capture()
        .unwrap();
    let captured_function = &captured.schema().modules[0].functions[0];
    let captured_annotation = captured_function.params[0].annotation.as_str();
    let captured_textually = matches!(captured_annotation, "Literal[1.5]" | "typing.Literal[1.5]")
        && captured_function.return_type == captured_annotation;
    let expects_textual_capture = pyo3::Python::attach(|py| {
        py.eval(
            pyo3::ffi::c_str!("__import__('sys').version_info >= (3, 14)"),
            None,
            None,
        )
        .unwrap()
        .extract::<bool>()
        .unwrap()
    });
    assert_eq!(
        captured_textually, expects_textual_capture,
        "evaluated unsupported Literal capture behavior for the embedded CPython version: {captured_function:?}"
    );
    let runtime_value_was_lost = captured
        .manifest()
        .assessment()
        .losses()
        .iter()
        .any(|loss| {
            loss.reason()
                == pyo3_bindgen_engine::capture::CaptureLossReason::AnnotationNotRepresentable
        });
    assert_eq!(
        runtime_value_was_lost, !captured_textually,
        "capture loss must reflect whether live introspection supplied representable annotation text: {captured_function:?}"
    );

    let string_captured = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .with_capture(
            pyo3_bindgen_engine::capture::CaptureOptions::default().with_allow_partial(true),
        )
        .unwrap()
        .module_from_str(
            "from __future__ import annotations\nfrom typing import Literal\ndef unsupported(value: Literal[1.5]) -> Literal[1.5]: return value\n",
            "literal_unsupported_runtime_string",
        )
        .unwrap()
        .capture()
        .unwrap();
    let string_function = &string_captured.schema().modules[0].functions[0];
    // String annotations qualify names bound in the module globals.
    assert_eq!(string_function.params[0].annotation, "typing.Literal[1.5]");
    assert_eq!(string_function.return_type, "typing.Literal[1.5]");
    assert!(
        !string_captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| {
                loss.reason()
                    == pyo3_bindgen_engine::capture::CaptureLossReason::AnnotationNotRepresentable
            }),
        "unsupported spelling is still lossless capture text"
    );
}

#[test]
fn unsupported_nested_and_inherited_property_literals_keep_fallback_reasons() {
    let options = GenerationOptions::new().with_literal_unions(true);
    let evaluated_source = "from typing import Literal, List\nclass Box:\n    value: Literal[1.5]\n    @property\n    def value(self) -> Literal[1.5]: return 1.5\n    @value.setter\n    def value(self, value): pass\nclass Declared:\n    value: Literal[1.5] = 1.5\ndef nested(value: List[Literal[1.5]]) -> List[Literal[1.5]]: return value\n";
    let future_source = format!("from __future__ import annotations\n{evaluated_source}");
    let evaluated = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(evaluated_source, "literal_fallbacks")
        .unwrap()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    pyo3::Python::attach(|py| {
        py.run(
            pyo3::ffi::c_str!("import sys; sys.modules.pop('literal_fallbacks', None)"),
            None,
            None,
        )
        .unwrap();
    });
    let future = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(&future_source, "literal_fallbacks")
        .unwrap()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    let ir_schema = r#"{"modules":[{"name":"literal_fallbacks","is_package":false,
        "classes":[{"name":"literal_fallbacks.Box","properties":[
          {"name":"$PROPERTY","py_type":"Literal[1.5]","readonly":false}]}],
        "functions":[{"name":"literal_fallbacks.nested","kind":"Function",
          "params":[{"name":"value","kind":"PositionalOrKeyword",
            "annotation":"list[Literal[1.5]]"}],
          "return_type":"list[Literal[1.5]]"}]}]}"#;
    let ir_artifact = |property_name: &str| {
        Codegen::default()
            .with_generation_options(options.clone())
            .modules_from_ir(
                serde_json::from_str::<SchemaIr>(&ir_schema.replace("$PROPERTY", property_name))
                    .unwrap(),
            )
            .unwrap()
            .generate_artifact_with_analysis_output(
                pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
            )
            .unwrap()
    };
    let ir_local_name = ir_artifact("value");
    let ir_full_name = ir_artifact("literal_fallbacks.Box.value");

    for (source, artifact, has_declared_field) in [
        ("evaluated", evaluated, true),
        ("future", future, true),
        ("external IR local property name", ir_local_name, false),
        ("external IR full property name", ir_full_name, false),
    ] {
        let wire: Value = serde_json::from_slice(artifact.sidecar().bytes()).unwrap();
        assert_literal_unsupported_at(&wire, "literal_fallbacks.Box.value", "getter", None);
        assert_literal_unsupported_at(&wire, "literal_fallbacks.Box.value", "setter", None);
        assert_literal_unsupported_at(&wire, "literal_fallbacks.nested", "parameter", Some(0));
        assert_literal_unsupported_at(&wire, "literal_fallbacks.nested", "return", None);
        if has_declared_field {
            assert_literal_unsupported_at(
                &wire,
                "literal_fallbacks.Declared.value",
                "getter",
                None,
            );
        }
        assert_eq!(
            wire["options"]["type_families"]["literal_unions"], 1,
            "{source}"
        );
    }
}

fn assert_literal_unsupported_at(
    wire: &Value,
    symbol: &str,
    position_kind: &str,
    ordinal: Option<u64>,
) {
    let position = wire["positions"]
        .as_array()
        .and_then(|positions| {
            positions.iter().find(|position| {
                position["identity"]["symbol"] == symbol
                    && position["identity"]["position"]["kind"] == position_kind
                    && ordinal.is_none_or(|ordinal| {
                        position["identity"]["position"]["ordinal"].as_u64() == Some(ordinal)
                    })
            })
        })
        .unwrap_or_else(|| {
            panic!("missing {position_kind} position for {symbol} in analysis: {wire}")
        });
    let mut has_reason = false;
    if let Some(mappings) = position["mappings"].as_array() {
        for mapping in mappings {
            let Some(components) = mapping["components"].as_array() else {
                continue;
            };
            for component in components {
                for field in ["owned_reasons", "parameter_reasons"] {
                    let Some(reasons) = component[field].as_array() else {
                        continue;
                    };
                    if reasons
                        .iter()
                        .any(|reason| reason == "literal_union_unsupported")
                    {
                        has_reason = true;
                        break;
                    }
                }
                if has_reason {
                    break;
                }
            }
            if has_reason {
                break;
            }
        }
    }
    assert!(
        has_reason,
        "missing literal_union_unsupported at {position_kind} position for {symbol}: {position}"
    );
}

#[test]
fn property_builder_and_selected_paths_share_literal_helpers() {
    let options = GenerationOptions::new()
        .with_literal_unions(true)
        .with_call_builders(true);
    let live = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "from typing import Literal\ndef echo(value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\nclass Base:\n    def send(self, value: Literal['ready', 1, True]) -> Literal['ready', 1, True]: return value\nclass Derived(Base):\n    pass\nclass Box:\n    @property\n    def value(self) -> Literal['ready', 1, True]: return 'ready'\n    @value.setter\n    def value(self, value: Literal['ready', 1, True]) -> None: pass\n",
            "literal_member_paths",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let rust = live.artifact.contents();
    assert!(rust.contains("echo_builder"), "{rust}");
    assert!(rust.contains("p_value: &Pyo3BindgenLiteralUnion"), "{rust}");
    assert!(rust.contains("set_value"), "{rust}");
    assert!(rust.contains("fn send"), "{rust}");
    assert!(rust.contains("&Pyo3BindgenLiteralUnion"), "{rust}");

    let selected = Codegen::default()
        .with_generation_options(options)
        .with_selection(pyo3_bindgen_engine::selection::SelectionOptions::new([
            "literal_probe.echo",
        ]))
        .unwrap()
        .modules_from_ir(serde_json::from_str::<SchemaIr>(IR).unwrap())
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap();
    let selected_rust = selected.generated().artifact.contents();
    assert!(
        selected_rust.contains("Pyo3BindgenLiteralUnion1"),
        "{selected_rust}"
    );
    assert!(selected_rust.contains("echo_builder"), "{selected_rust}");
}

const SELECTED_LITERAL_UNION_IR: &str = r#"{"modules":[{"name":"literal_selection","is_package":false,
  "classes":[
    {"name":"literal_selection.Pyo3BindgenLiteralUnion","methods":[],"properties":[]},
    {"name":"literal_selection.Kind","methods":[],"properties":[]},
    {"name":"literal_selection.Box","methods":[],"properties":[
      {"name":"literal_selection.Box.value","py_type":"Literal['get-a', 'get-b']",
       "setter_type":"Literal['get-a', 'get-b']","readonly":false}
    ]}
  ],
  "functions":[{"name":"literal_selection.f","kind":"Function","params":[
    {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal['a', 'b']","has_default":false}
  ],"return_type":"literal_selection.Kind"}]
}]}"#;

fn selected_literal_union_artifact() -> String {
    Codegen::default()
        .with_generation_options(
            GenerationOptions::new()
                .with_literal_unions(true)
                .with_call_builders(true),
        )
        .with_selection(pyo3_bindgen_engine::selection::SelectionOptions::new([
            "literal_selection.f",
            "literal_selection.Box.value",
        ]))
        .unwrap()
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(SELECTED_LITERAL_UNION_IR)
                .expect("valid selected literal-union IR"),
        )
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap()
        .generated()
        .artifact
        .contents()
        .to_owned()
}

fn selected_literal_enum_definitions(rust: &str) -> Vec<&str> {
    literal_helpers(rust)
        .lines()
        .filter_map(|line| {
            let declaration = line.trim();
            declaration
                .strip_prefix("pub enum ")
                .and_then(|name| name.strip_suffix(" {"))
                .filter(|name| name.starts_with("Pyo3BindgenLiteralUnion"))
        })
        .collect()
}

#[test]
fn selected_literal_helpers_survive_function_and_property_fixpoint_rounds() {
    let first = selected_literal_union_artifact();
    let second = selected_literal_union_artifact();
    assert_eq!(
        first, second,
        "selected helper output must be deterministic"
    );

    let definitions = selected_literal_enum_definitions(&first);
    assert_eq!(
        definitions.len(),
        2,
        "function and shared getter/setter literal shapes each need one enum definition; reserved helper name must be skipped:\n{first}"
    );
    let mut names = definitions.clone();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 2, "each literal shape needs its own helper");
    assert!(
        names.iter().all(|name| *name != "Pyo3BindgenLiteralUnion"),
        "the user-defined type reserves the unsuffixed helper name"
    );
    for name in names {
        assert_eq!(
            first.matches(&format!("pub enum {name} {{")).count(),
            1,
            "helper definition must appear exactly once: {name}\n{first}"
        );
    }
}

#[test]
fn selected_literal_function_and_property_compile_and_run_on_2021_and_2024() {
    let generated = selected_literal_union_artifact();
    let function_helper = callable_literal_helper(&generated, "f");
    let property_helper = property_literal_helper(&generated, "value");
    let runtime = format!(
        r#"{generated}

#[cfg(test)]
mod selected_literal_runtime {{
    use pyo3::prelude::*;
    use pyo3::types::{{PyAnyMethods, PyModule}};

    #[test]
    fn selected_function_getter_and_setter_round_trip() -> PyResult<()> {{
        Python::initialize();
        Python::attach(|py| {{
            let module = PyModule::from_code(
                py,
                pyo3::ffi::c_str!("import sys, types\nmodule = types.ModuleType('literal_selection')\nclass Kind: pass\nclass Box:\n    def __init__(self): self._value = 'get-a'\n    @property\n    def value(self): return self._value\n    @value.setter\n    def value(self, value): self._value = value\nmodule.Kind = Kind\nmodule.Box = Box\nmodule.f = lambda value: Kind()\nsys.modules['literal_selection'] = module"),
                pyo3::ffi::c_str!("literal_selection.py"),
                pyo3::ffi::c_str!("literal_selection"),
            )?;
            let kind = crate::literal_selection::f(
                py,
                &crate::literal_selection::{function_helper}::Literal0,
            )?;
            assert!(
                kind.into_py_any()
                    .bind(py)
                    .is_instance(&module.getattr("Kind")?)?
            );

            let instance = crate::literal_selection::Box::from_py_any(module.getattr("Box")?.call0()?)?;
            assert_eq!(
                instance.value(py)?,
                crate::literal_selection::{property_helper}::Literal0,
            );
            instance.set_value(
                py,
                &crate::literal_selection::{property_helper}::Literal1,
            )?;
            assert_eq!(
                instance.value(py)?,
                crate::literal_selection::{property_helper}::Literal1,
            );
            Ok(())
        }})
    }}
}}
"#
    );
    for edition in ["2021", "2024"] {
        assert_runtime_consumer(&runtime, edition);
    }
}

const SELECTED_LITERAL_NAME_SHIFT_IR: &str = r#"{"modules":[{"name":"literal_name_shift","is_package":false,
  "classes":[
    {"name":"literal_name_shift.AOwner","base_classes":["literal_name_shift.Base"],"methods":[],"properties":$PROPERTIES},
    {"name":"literal_name_shift.Base","base_classes":[],"methods":[],"properties":[
      {"name":"literal_name_shift.Base.value","py_type":"int","readonly":true}
    ]},
    {"name":"literal_name_shift.ZCached","base_classes":[],"methods":[],"properties":[
      {"name":"literal_name_shift.ZCached.cached","py_type":"Literal['cached-a', 'cached-b']","readonly":true}
    ]}
  ],
  "functions":[{"name":"literal_name_shift.z_make","kind":"Function","params":[
    {"name":"value","kind":"PositionalOrKeyword","annotation":"Literal['cached-a', 'cached-b']","has_default":false}
  ],"return_type":"literal_name_shift.AOwner"}]
}]}"#;

fn selected_literal_name_shift_artifact(with_property: bool) -> String {
    let properties = if with_property {
        r#"[{"name":"literal_name_shift.AOwner.value","py_type":"Literal['property-a', 'property-b']","readonly":true}]"#
    } else {
        "[]"
    };
    let schema = SELECTED_LITERAL_NAME_SHIFT_IR.replace("$PROPERTIES", properties);
    Codegen::default()
        .with_generation_options(GenerationOptions::new().with_literal_unions(true))
        .with_selection(pyo3_bindgen_engine::selection::SelectionOptions::new([
            "literal_name_shift.Base.value",
            "literal_name_shift.ZCached.cached",
            "literal_name_shift.z_make",
        ]))
        .unwrap()
        .modules_from_ir(serde_json::from_str::<SchemaIr>(&schema).expect("valid local-type IR"))
        .unwrap()
        .generate_artifact_with_selection()
        .unwrap()
        .generated()
        .artifact
        .contents()
        .to_owned()
}

fn callable_literal_helper<'a>(rust: &'a str, name: &str) -> &'a str {
    let signature = rust
        .split_once(&format!("pub fn {name}("))
        .unwrap_or_else(|| panic!("missing selected function {name}: {rust}"))
        .1
        .split_once(") ->")
        .expect("selected function return type")
        .0;
    signature
        .split_once("p_value: &")
        .expect("selected function literal parameter")
        .1
        .split_once(',')
        .expect("selected function helper type delimiter")
        .0
}

fn property_literal_helper<'a>(rust: &'a str, name: &str) -> &'a str {
    let signature = rust
        .split_once(&format!("pub fn {name}("))
        .unwrap_or_else(|| panic!("missing selected property {name}: {rust}"))
        .1
        .split_once(") ->")
        .expect("selected property return type")
        .1;
    signature
        .split_once("PyResult<")
        .expect("selected property result type")
        .1
        .split_once('>')
        .expect("selected property helper type delimiter")
        .0
}

fn selected_literal_helper_block<'a>(rust: &'a str, name: &str) -> &'a str {
    let helpers = literal_helpers(rust);
    let declaration = format!("pub enum {name} {{");
    let start = helpers
        .find(&declaration)
        .unwrap_or_else(|| panic!("missing literal helper declaration {name}: {rust}"));
    let block = &helpers[start..];
    let next_helper =
        "    #[derive(Debug, Clone, PartialEq)]\n    pub enum Pyo3BindgenLiteralUnion";
    let end = block
        .get(1..)
        .and_then(|after_declaration| after_declaration.find(next_helper))
        .map_or(block.len(), |offset| offset + 1);
    &block[..end]
}

#[test]
fn newly_retained_earlier_member_shifts_cached_function_helper_name() {
    let baseline = selected_literal_name_shift_artifact(false);
    let with_earlier_member = selected_literal_name_shift_artifact(true);
    let original_name = callable_literal_helper(&baseline, "z_make");
    let shifted_name = callable_literal_helper(&with_earlier_member, "z_make");
    let original_cached_name = property_literal_helper(&baseline, "cached");
    let shifted_cached_name = property_literal_helper(&with_earlier_member, "cached");

    assert_eq!(
        original_cached_name, "Pyo3BindgenLiteralUnion",
        "the initially selected cached property claims the unsuffixed helper"
    );
    assert_eq!(
        original_name, original_cached_name,
        "the cached function and property initially share one helper"
    );
    assert_ne!(
        shifted_cached_name, original_cached_name,
        "the newly retained earlier class property consumes the cached property helper name; the cached property must be re-lowered:\n{with_earlier_member}"
    );
    assert_eq!(
        shifted_cached_name, "Pyo3BindgenLiteralUnion1",
        "the shared cached helper takes the next name after the new earlier property"
    );
    assert_ne!(
        shifted_name, original_name,
        "the newly retained earlier class property shifts the cached function helper name too:\n{with_earlier_member}"
    );
    assert_eq!(
        shifted_name, shifted_cached_name,
        "the cached function and property keep sharing the shifted helper"
    );
    let definitions = selected_literal_enum_definitions(&with_earlier_member);
    assert_eq!(
        definitions.len(),
        2,
        "the shadowed property and shared cached mapping require definitions:\n{with_earlier_member}"
    );
    let mut names = definitions.clone();
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names.len(),
        2,
        "each distinct literal mapping needs one helper"
    );
    for name in names {
        assert_eq!(
            with_earlier_member
                .matches(&format!("pub enum {name} {{"))
                .count(),
            1,
            "each shifted helper must be defined exactly once: {name}"
        );
    }
    let shifted_block = selected_literal_helper_block(&with_earlier_member, shifted_name);
    assert!(
        shifted_block.contains("if extracted == \"cached-a\"")
            && shifted_block.contains("if extracted == \"cached-b\""),
        "the shifted shared helper must retain the cached mapping:\n{shifted_block}"
    );
    assert!(
        !shifted_block.contains("property-a") && !shifted_block.contains("property-b"),
        "the shifted shared helper must not take the earlier property's mapping:\n{shifted_block}"
    );
    let property_name = selected_literal_enum_definitions(&with_earlier_member)
        .into_iter()
        .find(|name| {
            let block = selected_literal_helper_block(&with_earlier_member, name);
            block.contains("if extracted == \"property-a\"")
                && block.contains("if extracted == \"property-b\"")
        })
        .expect("retained property literal mapping");
    assert_eq!(
        property_name, "Pyo3BindgenLiteralUnion",
        "the newly retained earlier property consumes the cached property's original helper name"
    );
    assert_ne!(
        property_name, shifted_name,
        "the newly retained property and cached function must keep distinct helper identities"
    );
    assert_eq!(
        with_earlier_member
            .matches(&format!("pub enum {shifted_name} {{"))
            .count(),
        1,
        "the shifted cached function helper must be declared exactly once"
    );
}

#[test]
fn generated_literal_helpers_compile_and_round_trip_on_2021_and_2024() {
    let generated = codegen(
        GenerationOptions::new()
            .with_literal_unions(true)
            .with_call_builders(true),
    )
    .generate_artifact_with_report()
    .unwrap()
    .artifact
    .contents()
    .to_owned();
    let runtime = format!(
        r#"{generated}

#[cfg(test)]
mod literal_runtime {{
    use pyo3::prelude::*;
    use pyo3::types::{{PyAnyMethods, PyModule}};

    #[test]
    fn exact_literals_reject_bool_int_confusion_and_overflow() -> PyResult<()> {{
        Python::initialize();
        Python::attach(|py| {{
            let module = PyModule::from_code(
                py,
                pyo3::ffi::c_str!("import sys, types\nmodule = types.ModuleType('literal_probe')\nmodule.echo = lambda value: value\nmodule.int_only = lambda value: value\nmodule.bool_only = lambda value: value\nmodule.bad_int = lambda: True\nmodule.bad_bool = lambda: 1\nmodule.bad_overflow = lambda: 2**63\nsys.modules['literal_probe'] = module"),
                pyo3::ffi::c_str!("literal_probe.py"),
                pyo3::ffi::c_str!("literal_probe"),
            )?;
            let _ = module;
            use crate::literal_probe::{{
                Pyo3BindgenLiteralUnion1, Pyo3BindgenLiteralUnion2,
                Pyo3BindgenLiteralUnion3,
            }};
            for variant in [
                Pyo3BindgenLiteralUnion1::Literal0,
                Pyo3BindgenLiteralUnion1::Literal1,
                Pyo3BindgenLiteralUnion1::Literal2,
            ] {{
                assert_eq!(crate::literal_probe::echo(py, &variant)?, variant);
                assert_eq!(
                    crate::literal_probe::echo_builder(py, &variant)?.call()?,
                    variant,
                );
            }}
            assert_eq!(
                crate::literal_probe::int_only(py, &Pyo3BindgenLiteralUnion2::Literal0)?,
                Pyo3BindgenLiteralUnion2::Literal0,
            );
            assert_eq!(
                crate::literal_probe::bool_only(py, &Pyo3BindgenLiteralUnion3::Literal0)?,
                Pyo3BindgenLiteralUnion3::Literal0,
            );
            assert!(crate::literal_probe::bad_int(py).is_err());
            assert!(crate::literal_probe::bad_bool(py).is_err());
            assert!(crate::literal_probe::bad_overflow(py).is_err());
            Ok(())
        }})
    }}
}}
"#
    );
    for edition in ["2021", "2024"] {
        assert_runtime_consumer(&runtime, edition);
    }
}

fn assert_runtime_consumer(source: &str, edition: &str) {
    let mut directory =
        bounded_consumer::OwnedTempDir::allocate(&format!("literal_unions_{edition}"))
            .expect("allocate isolated consumer directory");
    let root = directory.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"literal_unions_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.30.1\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
    fs::write(root.join("src/lib.rs"), source).unwrap();
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "4")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .expect("bounded generated consumer command");
    assert!(
        output.status.success(),
        "edition {edition} consumer failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("1 passed"),
        "edition {edition} consumer did not execute its runtime assertion:\n{}",
        output.stdout
    );
}
