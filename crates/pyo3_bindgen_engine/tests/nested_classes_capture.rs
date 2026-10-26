#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::capture::{CaptureFailureKind, CaptureLossReason, CaptureOptions};
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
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
        .expect("nested capture options should be accepted")
        .module_from_str(source(), "capture_nested")
        .expect("nested Python capture fixture should load")
        .capture()
        .expect("nested Python fixture should be captured")
}

fn capture_default() -> pyo3_bindgen_engine::capture::CaptureOutput {
    Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("default capture options should be accepted")
        .module_from_str(source(), "capture_nested")
        .expect("default nested Python fixture should load")
        .capture()
        .expect("default nested Python fixture should be captured")
}

fn nested_validator() -> jsonschema::Validator {
    jsonschema::options()
        .build(
            &serde_json::from_str(include_str!("../../../schemas/nested_classes.json"))
                .expect("checked-in nested-class JSON schema should parse"),
        )
        .expect("checked-in nested-class JSON schema should build a validator")
}

#[test]
fn opted_in_live_capture_retains_owner_records_and_replays_nested_shape() {
    let captured = capture(true, true);
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes())
        .expect("captured artifact should contain valid JSON");
    let extension = &envelope["extensions"]["pyo3_bindgen.nested_classes"];
    nested_validator()
        .validate(extension)
        .expect("captured nested-class extension should match its schema");
    let schema_bytes = serde_json::to_vec(captured.schema())
        .expect("captured schema should serialize to canonical JSON");
    assert_eq!(
        extension["schema_identity"]["algorithm"], "pyo3_bindgen.schema_ir.serde_json",
        "capture metadata should identify the canonical SchemaIr serialization"
    );
    assert_eq!(
        extension["schema_identity"]["bytes"],
        schema_bytes.len(),
        "capture metadata should record the serialized schema byte length"
    );
    assert_eq!(
        extension["schema_identity"]["sha256"],
        format!("{:x}", Sha256::digest(&schema_bytes)),
        "capture metadata should hash the serialized schema bytes"
    );

    let owners = extension["owners"]
        .as_array()
        .expect("nested-class extension should contain an owner array");
    let records = owners
        .iter()
        .map(|owner| {
            (
                owner["class_path"]
                    .as_str()
                    .expect("nested owner record should contain a class path"),
                owner["owner_class_path"]
                    .as_str()
                    .expect("nested owner record should contain an owner class path"),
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
        ],
        "capture metadata should retain nested class owner relationships in declaration order"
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
        assert!(
            !records.iter().any(|(path, _)| *path == direct_class),
            "top-level class {direct_class} should not be recorded as nested"
        );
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
                }),
            "retained nested class {class_path} should not be reported as a capture loss"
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
            }),
        "local class ownership should remain an unsupported capture loss"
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
            }),
        "an alias to a nested class should not be reported as nested ownership loss"
    );
    assert!(
        captured.schema().modules[0]
            .classes
            .iter()
            .any(|class| { class.name == "capture_nested.Outer.Inner" }),
        "nested class declaration should remain in the captured schema"
    );
    assert!(
        captured.schema().modules[0].imports.iter().any(|import| {
            import.target == "capture_nested.InnerAlias"
                && import.origin == "capture_nested.Outer.Inner"
        }),
        "nested class alias import should preserve its origin path"
    );
    let inner = captured.schema().modules[0]
        .classes
        .iter()
        .find(|class| class.name == "capture_nested.Outer.Inner")
        .expect("captured schema should contain the nested Inner class");
    let same_forward = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.same_forward")
        .expect("captured Inner class should contain same_forward");
    assert_eq!(
        same_forward.params[1].annotation, "capture_nested.Outer.Inner.Deep",
        "forward parameter annotations should resolve nested class paths"
    );
    assert_eq!(
        same_forward.return_type, "capture_nested.Outer.Inner.Deep",
        "forward return annotations should resolve nested class paths"
    );
    let from_value = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.from_value")
        .expect("captured Inner class should contain from_value");
    assert_eq!(
        from_value.return_type, "capture_nested.Outer.Inner",
        "method return annotations should resolve local nested class names"
    );
    let echo_alias = inner
        .methods
        .iter()
        .find(|method| method.name == "capture_nested.Outer.Inner.echo_alias")
        .expect("captured Inner class should contain echo_alias");
    assert_eq!(
        echo_alias.params[1].annotation, "capture_nested.Outer.Inner",
        "alias parameter annotations should resolve nested class aliases"
    );
    assert_eq!(
        echo_alias.return_type, "capture_nested.Outer.Inner",
        "alias return annotations should resolve nested class aliases"
    );

    let metadata =
        ExternalIrMetadata::from_envelope_json(captured.schema(), captured.artifact().bytes())
            .expect("captured artifact metadata should be valid");
    assert_eq!(
        metadata.status(MetadataFamily::NestedClasses),
        MetadataStatus::Recognized,
        "external IR metadata should recognize the nested class extension"
    );
    let replay = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_nested_classes(true))
        .with_external_ir_metadata(metadata)
        .expect("nested-class external metadata should be accepted")
        .modules_from_ir(captured.schema().clone())
        .expect("captured schema should load for nested-class replay")
        .generate()
        .expect("nested-class replay should generate bindings")
        .to_string();
    assert!(
        replay.contains("pub mod __nested_classes"),
        "replay omitted the nested namespace:\n{replay}"
    );
    assert!(
        replay.contains("pub mod Outer"),
        "replay omitted the outer owner namespace:\n{replay}"
    );
    assert!(
        replay.contains("pub mod Inner"),
        "replay omitted the inner owner namespace:\n{replay}"
    );
    assert!(
        replay.contains("pub struct InnerClass"),
        "replay omitted the nested wrapper:\n{replay}"
    );
    let same_forward_signature = replay
        .split("same_forward")
        .nth(1)
        .expect("same_forward should appear in replayed bindings")
        .split('{')
        .next()
        .expect("same_forward replay signature should have a body separator");
    assert_eq!(
        same_forward_signature.matches("DeepClass").count(),
        2,
        "replayed forward method should use the nested wrapper in both positions"
    );
    let from_value_signature = replay
        .split("from_value")
        .nth(1)
        .expect("from_value should appear in replayed bindings")
        .split('{')
        .next()
        .expect("from_value replay signature should have a body separator");
    assert_eq!(
        from_value_signature.matches("InnerClass").count(),
        1,
        "replayed classmethod should return its nested wrapper"
    );
    let echo_alias_signature = replay
        .split("echo_alias")
        .nth(1)
        .expect("echo_alias should appear in replayed bindings")
        .split('{')
        .next()
        .expect("echo_alias replay signature should have a body separator");
    assert_eq!(
        echo_alias_signature.matches("InnerClass").count(),
        2,
        "replayed alias method should use its nested wrapper in both positions"
    );
}

#[test]
fn default_capture_keeps_nested_ownership_loss_and_no_metadata() {
    let default = capture(false, true);
    let opted_in = capture(true, true);
    let repeated = capture(false, true);
    let implicit = capture_default();
    assert_eq!(
        default.artifact().bytes(),
        repeated.artifact().bytes(),
        "default capture should be deterministic across repeated runs"
    );
    assert_eq!(
        default.artifact().bytes(),
        implicit.artifact().bytes(),
        "implicit and explicit default capture policies should match"
    );
    let envelope: Value = serde_json::from_slice(default.artifact().bytes())
        .expect("default captured artifact should contain valid JSON");
    assert!(
        envelope["extensions"]["pyo3_bindgen.nested_classes"].is_null(),
        "default capture should omit nested class metadata"
    );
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
    assert!(
        !default.manifest().assessment().representation_complete(),
        "default capture should report the unsupported nested ownership loss"
    );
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
        .expect("byte-limited capture options should be accepted")
        .module_from_str(source(), "capture_nested")
        .expect("nested Python fixture for byte-limit capture should load")
        .capture()
        .unwrap_err();
    assert_eq!(failure.kind(), CaptureFailureKind::ByteLimit);
    assert_eq!(
        failure
            .byte_limit()
            .expect("byte-limit capture failure should report its limit")
            .limit(),
        bytes.len() - 1
    );

    let late = Codegen::new(config())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("late capture options should be accepted")
        .module_from_str(source(), "capture_nested")
        .expect("nested Python fixture for late policy change should load")
        .with_generation_options(GenerationOptions::new().with_nested_classes(true));
    assert!(late.capture().is_err());

    let mut altered: Value = serde_json::from_slice(bytes)
        .expect("captured artifact should contain valid JSON before alteration");
    altered["extensions"]["pyo3_bindgen.nested_classes"]["schema_identity"]["sha256"] =
        json!("0".repeat(64));
    let altered =
        serde_json::to_vec(&altered).expect("altered capture metadata should serialize to JSON");
    let metadata = ExternalIrMetadata::from_envelope_json(enabled.schema(), &altered)
        .expect("altered metadata envelope should parse for identity comparison");
    assert_eq!(
        metadata.status(MetadataFamily::NestedClasses),
        MetadataStatus::SchemaMismatch
    );
}
