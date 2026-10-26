#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::analysis::{AnalysisOutputOptions, PositionKind, Reason};
use pyo3_bindgen_engine::{Codegen, GenerationOptions, SchemaIr};
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/generated_text.rs"]
mod generated_text;

fn ir() -> Codegen {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"none_probe","is_package":false,
          "functions":[
            {"name":"none_probe.explicit","kind":"Function","params":[
              {"name":"value","kind":"PositionalOrKeyword","annotation":"None"}],"return_type":"None"},
            {"name":"none_probe.absent","kind":"Function","params":[
              {"name":"value","kind":"PositionalOrKeyword","annotation":""}],"return_type":""},
            {"name":"none_probe.nested","kind":"Function","params":[
              {"name":"value","kind":"PositionalOrKeyword","annotation":"List[None]"}],"return_type":"NoneType"}
          ],
          "properties":[{"name":"none_probe.value","py_type":"None","readonly":false}]
        }]}"#,
    )
    .expect("parse explicit None schema fixture");
    Codegen::default()
        .modules_from_ir(schema)
        .expect("IR source")
}

fn function_signature<'a>(rust: &'a str, name: &str) -> &'a str {
    let start = rust
        .find(&format!("pub fn {name}("))
        .or_else(|| rust.find(&format!("pub fn {name}<'py>(")))
        .unwrap_or_else(|| panic!("missing generated function {name}"));
    let end = rust[start..]
        .find("\n    }")
        .map_or(rust.len(), |offset| start + offset);
    &rust[start..end]
}

#[test]
fn explicit_none_is_opt_in_and_does_not_reinterpret_absence_or_nested_positions() {
    let baseline = ir()
        .generate_artifact_with_report()
        .expect("generate default explicit None baseline");
    let unchanged = ir()
        .with_generation_options(GenerationOptions::new().with_explicit_none(false))
        .generate_artifact_with_report()
        .expect("generate explicit None disabled baseline");
    assert_eq!(unchanged.artifact.bytes(), baseline.artifact.bytes());
    assert_eq!(unchanged.report.operation_id, baseline.report.operation_id);

    let explicit = ir()
        .with_generation_options(GenerationOptions::new().with_explicit_none(true))
        .generate_artifact_with_report()
        .expect("generate bindings with explicit None enabled");
    let rust = explicit.artifact.contents();
    assert!(generated_text::declares_fn(rust, "explicit"), "{rust}");
    assert!(rust.contains("p_value: ()"), "{rust}");
    assert!(rust.contains("-> ::pyo3::PyResult<()>"), "{rust}");
    assert!(rust.contains("let p_value = py.None();"), "{rust}");
    assert!(generated_text::declares_fn(rust, "absent"), "{rust}");
    assert!(
        !function_signature(rust, "absent").contains("p_value: ()"),
        "{rust}"
    );
    assert!(generated_text::declares_fn(rust, "nested"), "{rust}");
    assert!(!rust.contains("Vec<()>"), "{rust}");
    assert!(generated_text::declares_fn(rust, "value"), "{rust}");
    assert!(generated_text::declares_fn(rust, "set_value"), "{rust}");
    assert!(
        rust.contains("expected Python None for an explicitly declared None property"),
        "{rust}"
    );
    assert!(
        function_signature(rust, "set_value").contains("p_value: ()"),
        "{rust}"
    );
}

#[test]
fn explicit_none_analysis_uses_independent_schema_and_identity() {
    let baseline = ir()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("generate baseline analysis output");
    let enabled = ir()
        .with_generation_options(GenerationOptions::new().with_explicit_none(true))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("generate explicit None analysis output");
    assert_ne!(enabled.sidecar().bytes(), baseline.sidecar().bytes());
    let document: serde_json::Value = serde_json::from_slice(enabled.sidecar().bytes())
        .expect("generated analysis sidecar must be valid JSON");
    assert_eq!(document["options"]["type_families"]["explicit_none"], 1);
    assert!(document["options"].get("call_builders").is_none());
    let nested = enabled
        .analyzed()
        .analysis()
        .positions()
        .iter()
        .find(|position| {
            position.identity().symbol() == "none_probe.nested"
                && position.identity().kind() == &PositionKind::Parameter { ordinal: 0 }
        })
        .unwrap_or_else(|| {
            panic!(
                "missing nested None parameter position: {:?}",
                enabled.analyzed().analysis()
            )
        });
    assert!(nested.has_fallback());
    assert!(nested.mappings()[0].components().iter().any(|component| {
        component.path() == [0] && component.owned_reasons().contains(&Reason::NoneDynamic)
    }));

    let schema: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../schemas/analysis.json"
    )))
    .expect("checked-in analysis schema must be valid JSON");
    let validator =
        jsonschema::draft202012::new(&schema).expect("checked-in analysis schema must compile");
    assert!(
        validator.is_valid(&document),
        "invalid analysis: {document}"
    );
    let mut invalid = document;
    invalid["options"]["type_families"]["explicit_none"] = 0.into();
    assert!(!validator.is_valid(&invalid));

    let unchanged = ir()
        .with_generation_options(GenerationOptions::new().with_explicit_none(false))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("generate explicit None disabled analysis output");
    assert_eq!(unchanged.sidecar().bytes(), baseline.sidecar().bytes());
    assert_eq!(
        unchanged.analyzed().analysis(),
        baseline.analyzed().analysis()
    );
}

#[test]
fn live_none_and_none_type_annotations_are_distinguished_from_absence() {
    let options = GenerationOptions::new().with_explicit_none(true);
    let generated = Codegen::default()
        .with_generation_options(options)
        .module_from_str(
            "def explicit() -> None: return None\ndef argument(value: None): return value\ndef missing(value): return None\ndef spelled() -> 'NoneType': return None\n",
            "live_none_probe",
        )
        .expect("register live None annotation fixture")
        .generate_artifact_with_report()
        .expect("generate live None annotation bindings");
    let rust = generated.artifact.contents();
    assert!(
        function_signature(rust, "explicit").contains("PyResult<()>"),
        "{rust}"
    );
    assert!(
        function_signature(rust, "argument").contains("p_value: ()"),
        "{rust}"
    );
    assert!(
        function_signature(rust, "spelled").contains("PyResult<()>"),
        "{rust}"
    );
    assert!(
        function_signature(rust, "missing").contains("Bound<'py, ::pyo3::types::PyAny>"),
        "{rust}"
    );
    assert!(
        rust.contains("expected Python None for an explicitly declared None return"),
        "{rust}"
    );
}

#[test]
fn live_explicit_none_cannot_be_enabled_after_source_registration() {
    let source = "def explicit() -> None: return None";
    let baseline = Codegen::default()
        .module_from_str(source, "late_none_probe")
        .expect("register baseline live explicit None fixture")
        .generate_artifact_with_report()
        .expect("generate baseline live explicit None bindings");
    let registered = Codegen::default()
        .module_from_str(source, "late_none_probe")
        .expect("register live explicit None fixture before changing options")
        .with_generation_options(GenerationOptions::new().with_explicit_none(true));
    let error = registered
        .clone()
        .generate_artifact_with_report()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("enabled before source registration")
    );
    let reset = registered
        .with_generation_options(GenerationOptions::new())
        .generate_artifact_with_report()
        .expect("generate bindings after resetting explicit None options");
    assert_eq!(
        reset.artifact.bytes(),
        baseline.artifact.bytes(),
        "reset generation changed bytes"
    );
}

#[test]
fn generated_live_none_consumers_round_trip_none_and_reject_non_none_results() {
    let generated = Codegen::default()
        .with_generation_options(
            GenerationOptions::new()
                .with_explicit_none(true)
                .with_call_builders(true),
        )
        .module_from_str(
            "def explicit() -> None: return None\ndef invalid() -> None: return 7\ndef accept(value: None = None) -> None: return None if value is None else 7\nclass ExplicitBox:\n    def __init__(self): self._value = None\n    @property\n    def value(self) -> None: return self._value\n    @value.setter\n    def value(self, value: None): self._value = value\n    @property\n    def invalid(self) -> None: return 7\nclass ExplicitBase:\n    def instance(self, value: None) -> None: return None if value is None else 9\n    def invalid_method(self) -> None: return 7\n    @staticmethod\n    def static(value: None) -> None: return None if value is None else 9\n    @classmethod\n    def class_method(cls, value: None) -> None: return None if value is None else 9\nclass ExplicitDerived(ExplicitBase): pass\n",
            "live_explicit_none_runtime",
        )
        .expect("register live explicit None runtime fixture")
        .generate_artifact_with_report()
        .expect("generate live explicit None runtime bindings");
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("explicit_none_runtime")
        .expect("allocate temporary explicit None consumer workspace");
    fs::create_dir(consumer.path().join("src"))
        .expect("create explicit None consumer source directory");
    fs::write(
        consumer.path().join("src/bindings.rs"),
        generated.artifact.bytes(),
    )
    .expect("write generated explicit None bindings into the consumer");
    fs::write(
        consumer.path().join("src/main.rs"),
        r#"mod bindings { include!("bindings.rs"); }
use pyo3::prelude::*;
use bindings::live_explicit_none_runtime::{
    ExplicitBaseMethods as _, ExplicitBoxMethods as _,
};
fn main() -> PyResult<()> {
    Python::attach(|py| {
        bindings::live_explicit_none_runtime::pyo3_embed_python_source_code(py)?;
        assert_eq!(bindings::live_explicit_none_runtime::explicit(py)?, ());
        assert_eq!(bindings::live_explicit_none_runtime::accept(py, ())?, ());
        let mut object = bindings::live_explicit_none_runtime::ExplicitBox::new(py)?;
        assert_eq!(object.value(py)?, ());
        object.set_value(py, ())?;
        assert_eq!(object.value(py)?, ());
        let property_error = object.invalid(py).unwrap_err();
        assert!(property_error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
        let module = py.import(pyo3::intern!(py, "live_explicit_none_runtime"))?;
        let derived = bindings::live_explicit_none_runtime::ExplicitDerived::from_py_any(
            module.getattr(pyo3::intern!(py, "ExplicitDerived"))?.call0()?,
        )?;
        assert_eq!(derived.instance(py, ())?, ());
        assert_eq!(
            bindings::live_explicit_none_runtime::ExplicitDerived::r#static(py, ())?,
            (),
        );
        assert_eq!(
            bindings::live_explicit_none_runtime::ExplicitDerived::class_method(py, ())?,
            (),
        );
        let forwarded_error = derived.invalid_method(py).unwrap_err();
        assert!(forwarded_error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
        assert_eq!(
            bindings::live_explicit_none_runtime::accept_builder(py)?
                .with_value(())?
                .call()?,
            (),
        );
        let error = bindings::live_explicit_none_runtime::invalid(py).unwrap_err();
        assert!(error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
        let builder_error = bindings::live_explicit_none_runtime::invalid_builder(py)?
            .call()
            .unwrap_err();
        assert!(builder_error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
        println!("PASS: exact explicit None");
        Ok(())
    })
}
"#,
    )
    .expect("write explicit None runtime consumer source");
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"explicit_none_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\nrust-version = \"1.85\"\npublish = false\n[workspace]\n[dependencies]\npyo3 = {{ version = \"={}\", default-features = false, features = [\"auto-initialize\"] }}\n",
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .expect("write explicit None consumer manifest for the selected edition");
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("explicit None consumer failed before exit: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} consumer failed:\n{}\n{}",
            output.stdout,
            output.stderr
        );
        assert!(
            output.stdout.contains("PASS: exact explicit None"),
            "edition-{edition} consumer output: {}",
            output.stdout
        );
    }
}
