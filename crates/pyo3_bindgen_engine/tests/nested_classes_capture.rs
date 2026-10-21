#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
    capture::{CaptureFailureKind, CaptureLossReason, CaptureOptions},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn source() -> &'static str {
    r#"
class Outer:
    class Inner:
        class Deep:
            pass

        def same_forward(self, other: "Outer.Inner.Deep") -> "Outer.Inner.Deep":
            return other

        @classmethod
        def from_value(cls) -> "Inner":
            return cls()

        def echo_alias(self, value: "OuterAlias.Inner") -> "OuterAlias.Inner":
            return value

    class Sibling:
        pass

InnerAlias = Outer.Inner
OuterAlias = Outer

class Parent:
    class Inherited:
        pass

class Child(Parent):
    pass

class Shadow(Parent):
    class Inherited:
        pass

def make_local_class():
    class Local:
        pass
    return Local

Local = make_local_class()
"#
}

fn capture(nested: bool, allow_partial: bool) -> pyo3_bindgen_engine::capture::CaptureOutput {
    Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(nested))
        .with_capture(CaptureOptions::default().with_allow_partial(allow_partial))
        .unwrap()
        .module_from_str(source(), "capture_nested")
        .unwrap()
        .capture()
        .unwrap()
}

fn capture_default() -> pyo3_bindgen_engine::capture::CaptureOutput {
    Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source(), "capture_nested")
        .unwrap()
        .capture()
        .unwrap()
}

fn nested_validator() -> jsonschema::Validator {
    jsonschema::options()
        .build(&serde_json::from_str(include_str!("../../../schemas/nested_classes.json")).unwrap())
        .unwrap()
}

#[test]
fn opted_in_live_capture_retains_owner_records_and_replays_nested_shape() {
    let captured = capture(true, true);
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
    let extension = &envelope["extensions"]["pyo3_bindgen.nested_classes"];
    nested_validator().validate(extension).unwrap();
    let schema_bytes = serde_json::to_vec(captured.schema()).unwrap();
    assert_eq!(
        extension["schema_identity"]["algorithm"],
        "pyo3_bindgen.schema_ir.serde_json"
    );
    assert_eq!(extension["schema_identity"]["bytes"], schema_bytes.len());
    assert_eq!(
        extension["schema_identity"]["sha256"],
        format!("{:x}", Sha256::digest(&schema_bytes))
    );

    let owners = extension["owners"].as_array().unwrap();
    let records = owners
        .iter()
        .map(|owner| {
            (
                owner["class_path"].as_str().unwrap(),
                owner["owner_class_path"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        records,
        [
            ("capture_nested.Outer.Inner", "capture_nested.Outer"),
            (
                "capture_nested.Outer.Inner.Deep",
                "capture_nested.Outer.Inner"
            ),
            ("capture_nested.Outer.Sibling", "capture_nested.Outer"),
            ("capture_nested.Parent.Inherited", "capture_nested.Parent"),
            ("capture_nested.Shadow.Inherited", "capture_nested.Shadow"),
        ]
    );
    for (class_path, _) in &records {
        assert_eq!(
            captured.schema().modules[0]
                .classes
                .iter()
                .filter(|class| class.name == *class_path)
                .count(),
            1,
            "nested class must be retained exactly once in its real module"
        );
    }
    for direct_class in [
        "capture_nested.Outer",
        "capture_nested.Parent",
        "capture_nested.Child",
        "capture_nested.Shadow",
    ] {
        assert!(!records.iter().any(|(path, _)| *path == direct_class));
    }
    for (class_path, _) in &records {
        assert!(
            captured
                .manifest()
                .assessment()
                .losses()
                .iter()
                .all(|loss| {
                    loss.symbol() != *class_path
                        || loss.reason() != CaptureLossReason::NestedOwnership
                })
        );
    }
    assert!(
        captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| {
                loss.symbol() == "capture_nested.Local"
                    && loss.reason() == CaptureLossReason::NestedOwnership
            })
    );
    assert!(
        captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .all(|loss| {
                loss.symbol() != "capture_nested.InnerAlias"
                    || loss.reason() != CaptureLossReason::NestedOwnership
            })
    );
    assert!(
        captured.schema().modules[0]
            .classes
            .iter()
            .any(|class| { class.name == "capture_nested.Outer.Inner" })
    );
    assert!(captured.schema().modules[0].imports.iter().any(|import| {
        import.target == "capture_nested.InnerAlias"
            && import.origin == "capture_nested.Outer.Inner"
    }));
    let inner = captured.schema().modules[0]
        .classes
        .iter()
        .find(|class| class.name == "capture_nested.Outer.Inner")
        .unwrap();
    let same_forward = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.same_forward")
        .unwrap();
    assert_eq!(
        same_forward.params[1].annotation,
        "capture_nested.Outer.Inner.Deep"
    );
    assert_eq!(same_forward.return_type, "capture_nested.Outer.Inner.Deep");
    let from_value = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.from_value")
        .unwrap();
    assert_eq!(from_value.return_type, "capture_nested.Outer.Inner");
    let echo_alias = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.echo_alias")
        .unwrap();
    assert_eq!(
        echo_alias.params[1].annotation,
        "capture_nested.Outer.Inner"
    );
    assert_eq!(echo_alias.return_type, "capture_nested.Outer.Inner");

    let metadata =
        ExternalIrMetadata::from_envelope_json(captured.schema(), captured.artifact().bytes())
            .unwrap();
    assert_eq!(
        metadata.status(MetadataFamily::NestedClasses),
        MetadataStatus::Recognized
    );
    let replay = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate()
        .unwrap()
        .to_string();
    assert!(replay.contains("pub mod __nested_classes"));
    assert!(replay.contains("pub mod Outer"));
    assert!(replay.contains("pub mod Inner"));
    assert!(replay.contains("pub struct InnerClass"));
    let same_forward_signature = replay
        .split("same_forward")
        .nth(1)
        .unwrap()
        .split('{')
        .next()
        .unwrap();
    assert_eq!(same_forward_signature.matches("DeepClass").count(), 2);
    let from_value_signature = replay
        .split("from_value")
        .nth(1)
        .unwrap()
        .split('{')
        .next()
        .unwrap();
    assert_eq!(from_value_signature.matches("InnerClass").count(), 1);
    let echo_alias_signature = replay
        .split("echo_alias")
        .nth(1)
        .unwrap()
        .split('{')
        .next()
        .unwrap();
    assert_eq!(echo_alias_signature.matches("InnerClass").count(), 2);
}

#[test]
fn default_capture_keeps_nested_ownership_loss_and_no_metadata() {
    let default = capture(false, true);
    let opted_in = capture(true, true);
    let repeated = capture(false, true);
    let implicit = capture_default();
    assert_eq!(default.artifact().bytes(), repeated.artifact().bytes());
    assert_eq!(default.artifact().bytes(), implicit.artifact().bytes());
    let envelope: Value = serde_json::from_slice(default.artifact().bytes()).unwrap();
    assert!(envelope["extensions"]["pyo3_bindgen.nested_classes"].is_null());
    assert!(
        default
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| { loss.reason() == CaptureLossReason::NestedOwnership })
    );
    assert!(
        opted_in
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| {
                loss.symbol() == "capture_nested.Local"
                    && loss.reason() == CaptureLossReason::NestedOwnership
            })
    );
    assert!(!default.manifest().assessment().representation_complete());
}

#[test]
fn nested_capture_preserves_identity_opt_in_timing_and_byte_cap() {
    let enabled = capture(true, true);
    let bytes = enabled.artifact().bytes();
    let failure = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_capture(
            CaptureOptions::default()
                .with_allow_partial(true)
                .with_max_bytes(bytes.len() - 1),
        )
        .unwrap()
        .module_from_str(source(), "capture_nested")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(failure.kind(), CaptureFailureKind::ByteLimit);
    assert_eq!(failure.byte_limit().unwrap().limit(), bytes.len() - 1);

    let late = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source(), "capture_nested")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_nested_classes(true));
    assert!(late.capture().is_err());

    let mut altered: Value = serde_json::from_slice(bytes).unwrap();
    altered["extensions"]["pyo3_bindgen.nested_classes"]["schema_identity"]["sha256"] =
        json!("0".repeat(64));
    let altered = serde_json::to_vec(&altered).unwrap();
    let metadata = ExternalIrMetadata::from_envelope_json(enabled.schema(), &altered).unwrap();
    assert_eq!(
        metadata.status(MetadataFamily::NestedClasses),
        MetadataStatus::SchemaMismatch
    );
}
