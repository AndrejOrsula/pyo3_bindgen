use super::{CaptureMetadata, EXTENSION};
use crate::input::read_external_ir_snapshot;
use pyo3_bindgen::GenerationReport;
use serde_json::{Value, json};

const PREFIX: &str = "/extensions/pyo3_bindgen.capture";

fn historical() -> Value {
    serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/historical_capture.json"
    ))
    .expect("historical capture fixture is valid JSON")
}

fn document() -> Value {
    let mut value = historical();
    let manifest = &mut value["extensions"][EXTENSION];
    manifest["packages"] = json!([{"distribution":"capture-fixture", "version":null}]);
    manifest["assessment"]["discovery"] = json!({"complete":false,"observations":[{"code":"capture_unknown_diagnostic", "path":null, "owner":null, "occurrences":1}]});
    manifest["assessment"]["complete"] = false.into();
    value
}

fn read_raw(bytes: &[u8]) -> CaptureMetadata {
    read_external_ir_snapshot(bytes, 64 * 1024 * 1024)
        .expect("historical capture fixture parses as external IR")
        .capture_metadata
}

fn read(value: &Value) -> CaptureMetadata {
    read_raw(&serde_json::to_vec(value).expect("capture metadata fixture serializes"))
}

fn oracle() -> jsonschema::Validator {
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = jsonschema::Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../../../schemas/schema_ir.json"))
                .expect("schema IR schema fixture parses"),
        )
        .expect("schema IR schema is registered")
        .add(
            format!("{base}analysis.json"),
            serde_json::from_str::<Value>(include_str!("../../../../../schemas/analysis.json"))
                .expect("analysis schema fixture parses"),
        )
        .expect("analysis schema is registered")
        .prepare()
        .expect("capture schema registry prepares");
    jsonschema::options()
        .with_registry(&registry)
        .build(
            &serde_json::from_str::<Value>(include_str!("../../../../../schemas/capture.json"))
                .expect("capture schema fixture parses"),
        )
        .expect("capture schema validator builds")
}

#[test]
fn historical_capture_is_associated_and_reports_only_advisory_scalar_facts() {
    let value = historical();
    assert!(oracle().is_valid(&value));
    let metadata = read(&value);
    assert_eq!(
        metadata,
        CaptureMetadata::Recognized {
            source_complete: true,
            representation_complete: false,
            observations: 0,
            losses: 3,
            schema_sha256: "de775e099f0de3ced5113f0add90e12d1c07776bfdcddb4e98c783c4f8eba90f"
                .to_owned(),
        }
    );
    let mut report = GenerationReport::empty();
    report.complete = true;
    report.operation_id = Some("retained-operation".to_owned());
    metadata.attach(&mut report);
    assert!(report.complete);
    assert_eq!(report.operation_id.as_deref(), Some("retained-operation"));
    assert_eq!(report.warning_count(), 1);
    assert_eq!(report.diagnostics.len(), 2);
    assert_eq!(report.diagnostics[0].code, "capture_manifest");
    assert_eq!(report.diagnostics[1].code, "capture_representation_loss");
}

#[test]
fn missing_required_fields_and_unknown_fields_never_claim_recognition() {
    let validator = oracle();
    let base = document();
    assert!(validator.is_valid(&base));
    for object in [
        "",
        "/runtime",
        "/packages/0",
        "/options",
        "/options/acquisition",
        "/schema",
        "/assessment",
        "/assessment/discovery",
        "/assessment/discovery/observations/0",
        "/assessment/representation",
        "/assessment/representation/losses/0",
        "/assessment/representation/losses/0/position",
    ] {
        let path = format!("{PREFIX}{object}");
        let keys: Vec<_> = base
            .pointer(&path)
            .expect("fixture object path exists")
            .as_object()
            .expect("fixture object path refers to an object")
            .keys()
            .cloned()
            .collect();
        for key in keys {
            let mut missing = base.clone();
            missing
                .pointer_mut(&path)
                .expect("fixture object path exists")
                .as_object_mut()
                .expect("fixture object path refers to a mutable object")
                .remove(&key);
            assert!(!validator.is_valid(&missing), "{path}/{key}");
            assert_eq!(read(&missing), CaptureMetadata::Invalid, "{path}/{key}");
        }
        let mut extra = base.clone();
        extra
            .pointer_mut(&path)
            .expect("fixture object path exists")
            .as_object_mut()
            .expect("fixture object path refers to a mutable object")
            .insert("extra".to_owned(), json!(true));
        assert!(!validator.is_valid(&extra), "{path}");
        assert_eq!(read(&extra), CaptureMetadata::Invalid, "{path}");
    }
}

#[test]
fn invalid_shapes_enums_and_metadata_bounds_match_the_oracle() {
    let validator = oracle();
    let cases = [
        ("/generator_version", json!(null)),
        ("/effective_features", json!(["future-feature"])),
        ("/effective_features", json!(["numpy", "numpy"])),
        ("/runtime/implementation", json!("unknown")),
        ("/runtime/version", json!([3, 10])),
        ("/runtime/version", json!([3, 10, 256])),
        ("/runtime/version", json!([3, 10, 0.5])),
        ("/runtime/suffix", json!(42)),
        ("/runtime/suffix", json!("x".repeat(65))),
        ("/runtime/suffix", json!("/path")),
        ("/packages/0/distribution", json!("Mixed_Case")),
        ("/packages/0/distribution", json!("x".repeat(257))),
        ("/packages/0/version", json!("")),
        ("/packages/0/version", json!("/path")),
        ("/packages/0/version", json!("1".repeat(4097))),
        ("/packages/0/version", json!(3)),
        (
            "/options/acquisition/blocklist_names",
            json!(["same", "same"]),
        ),
        ("/options/acquisition/include_private", json!(0)),
        ("/options/allow_partial", json!("true")),
        ("/schema/algorithm", json!("unknown")),
        ("/schema/sha256", json!("A".repeat(64))),
        ("/schema/bytes", json!(-1)),
        ("/schema/bytes", json!(1.5)),
        (
            "/assessment/discovery/observations/0/code",
            json!("Invalid-Code"),
        ),
        ("/assessment/discovery/observations/0/path", json!(1)),
        ("/assessment/discovery/observations/0/owner", json!([])),
        ("/assessment/discovery/observations/0/occurrences", json!(0)),
        (
            "/assessment/representation/losses/0/reason",
            json!("unknown"),
        ),
        ("/assessment/representation/losses/0/symbol", json!(null)),
        ("/provenance", json!({"":"value"})),
        ("/provenance", json!({"key":"x".repeat(4097)})),
    ];
    for (suffix, replacement) in cases {
        let mut value = document();
        *value
            .pointer_mut(&format!("{PREFIX}{suffix}"))
            .expect("capture metadata fixture contains the replacement path") = replacement;
        assert!(!validator.is_valid(&value), "{suffix}");
        assert_eq!(read(&value), CaptureMetadata::Invalid, "{suffix}");
    }
    let mut duplicate = document();
    duplicate["extensions"][EXTENSION]["packages"] = json!([
        {"distribution":"same","version":null},{"distribution":"same","version":null}
    ]);
    assert!(!validator.is_valid(&duplicate));
    assert_eq!(read(&duplicate), CaptureMetadata::Invalid);
}

#[test]
fn every_declared_feature_runtime_and_loss_reason_remains_readable() {
    let schema: Value = serde_json::from_str(include_str!("../../../../../schemas/capture.json"))
        .expect("capture schema fixture parses");
    let validator = oracle();
    for (enumeration, target, array) in [
        (
            "/$defs/manifest/properties/effective_features/items/enum",
            "/effective_features",
            true,
        ),
        (
            "/$defs/manifest/properties/runtime/properties/implementation/enum",
            "/runtime/implementation",
            false,
        ),
        (
            "/$defs/loss/properties/reason/enum",
            "/assessment/representation/losses/0/reason",
            false,
        ),
    ] {
        let enum_items = schema
            .pointer(enumeration)
            .expect("capture schema fixture contains the enum path")
            .as_array()
            .expect("capture schema enum is an array");
        for item in enum_items {
            let mut value = document();
            *value
                .pointer_mut(&format!("{PREFIX}{target}"))
                .expect("capture metadata fixture contains the enum target") =
                if array { json!([item]) } else { item.clone() };
            assert!(validator.is_valid(&value), "{item}");
            assert!(
                matches!(read(&value), CaptureMetadata::Recognized { .. }),
                "{item}"
            );
        }
    }
}

#[test]
fn metadata_byte_and_cardinality_bounds_remain_independent_of_character_counts() {
    let validator = oracle();
    for (key, value) in [
        ("λ".repeat(129), "valid".to_owned()),
        ("key".to_owned(), "λ".repeat(2049)),
    ] {
        let mut document = document();
        document["extensions"][EXTENSION]["provenance"] = json!({key:value});
        assert!(
            validator.is_valid(&document),
            "JSON Schema counts characters"
        );
        assert_eq!(
            read(&document),
            CaptureMetadata::Invalid,
            "producer API counts UTF-8 bytes"
        );
    }
    for count in [256, 257] {
        let mut value = document();
        value["extensions"][EXTENSION]["packages"] = (0..count)
            .map(|i| json!({"distribution":format!("package-{i}"),"version":null}))
            .collect();
        value["extensions"][EXTENSION]["provenance"] = Value::Object(
            (0..count)
                .map(|i| (format!("key-{i}"), json!("value")))
                .collect(),
        );
        assert_eq!(validator.is_valid(&value), count == 256);
        assert_eq!(
            matches!(read(&value), CaptureMetadata::Recognized { .. }),
            count == 256
        );
    }
}

#[test]
fn completeness_and_partial_policy_must_be_internally_consistent() {
    let validator = oracle();
    for source in [false, true] {
        for representation in [false, true] {
            for complete in [false, true] {
                for partial in [false, true] {
                    let mut value = document();
                    let manifest = &mut value["extensions"][EXTENSION];
                    manifest["options"]["allow_partial"] = partial.into();
                    manifest["assessment"]["discovery"]["complete"] = source.into();
                    manifest["assessment"]["representation"]["complete"] = representation.into();
                    if representation {
                        manifest["assessment"]["representation"]["losses"] = json!([]);
                    }
                    manifest["assessment"]["complete"] = complete.into();
                    let valid = complete == (source && representation) && (partial || complete);
                    assert_eq!(validator.is_valid(&value), valid);
                    assert_eq!(
                        matches!(read(&value), CaptureMetadata::Recognized { .. }),
                        valid
                    );
                }
            }
        }
    }
    let mut empty_losses = document();
    empty_losses["extensions"][EXTENSION]["assessment"]["representation"]["losses"] = json!([]);
    assert_eq!(read(&empty_losses), CaptureMetadata::Invalid);
}

#[test]
fn exact_numbers_accept_integer_spellings_without_rounding() {
    let text = serde_json::to_string(&document()).expect("capture document serializes");
    let raw = text
        .replace("\"version\":[3,10,12]", "\"version\":[3.0,10e0,12.0]")
        .replace("\"occurrences\":1", "\"occurrences\":1e0")
        .replace("\"bytes\":1480", "\"bytes\":1480.0");
    assert_ne!(raw, text);
    assert!(matches!(
        read_raw(raw.as_bytes()),
        CaptureMetadata::Recognized { .. }
    ));
    let raw = text.replace("\"occurrences\":1", "\"occurrences\":1.0000000000000000001");
    assert_eq!(read_raw(raw.as_bytes()), CaptureMetadata::Invalid);
}

#[test]
fn position_variants_follow_the_closed_wire_shapes() {
    let validator = oracle();
    for (position, expected) in [
        (json!({"kind":"definition"}), true),
        (json!({"kind":"return"}), true),
        (json!({"kind":"getter"}), true),
        (json!({"kind":"setter"}), true),
        (json!({"kind":"prelude"}), true),
        (json!({"kind":"parameter","value":0}), true),
        (json!({"kind":"base","value":"sample.Base"}), true),
        (json!({"kind":"import","value":"origin"}), true),
        (json!({"kind":"diagnostic","value":"code"}), true),
        (json!({"kind":"unknown"}), false),
        (json!({"kind":"definition","value":null}), false),
        (json!({"kind":"parameter"}), false),
        (json!({"kind":"parameter","value":-1}), false),
        (json!({"kind":"parameter","value":1.5}), false),
        (json!({"kind":"base","value":null}), false),
        (json!({"kind":"import","value":"origin","extra":1}), false),
    ] {
        let mut value = document();
        value["extensions"][EXTENSION]["assessment"]["representation"]["losses"][0]["position"] =
            position;
        assert_eq!(validator.is_valid(&value), expected);
        assert_eq!(
            matches!(read(&value), CaptureMetadata::Recognized { .. }),
            expected
        );
    }
}

#[test]
fn schema_association_and_opaque_extensions_keep_distinct_outcomes() {
    for field in ["sha256", "bytes"] {
        let mut value = document();
        value["extensions"][EXTENSION]["schema"][field] = if field == "sha256" {
            json!("0".repeat(64))
        } else {
            json!(0)
        };
        assert!(oracle().is_valid(&value));
        assert_eq!(read(&value), CaptureMetadata::SchemaMismatch);
    }
    let mut value = historical();
    value["extensions"]["unrelated"] = json!({"ignored_level":999,"arbitrary":[false,null,3]});
    assert_eq!(read(&value), read(&historical()));
    value["extensions"]
        .as_object_mut()
        .expect("extension manifest is an object")
        .remove(EXTENSION);
    assert_eq!(read(&value), CaptureMetadata::Absent);
    value["extensions"][EXTENSION] = json!({"unknown":"invalid"});
    assert_eq!(read(&value), CaptureMetadata::Invalid);
    value["extensions"][EXTENSION] = Value::Null;
    assert_eq!(read(&value), CaptureMetadata::Invalid);
    let mut bare = historical()["schema"].clone();
    bare["extensions"] = historical()["extensions"].clone();
    assert_eq!(read(&bare), CaptureMetadata::Absent);
}

#[test]
fn diagnostics_never_copy_metadata_strings_or_overwrite_generation_completeness() {
    let mut value = document();
    let manifest = &mut value["extensions"][EXTENSION];
    manifest["generator_version"] = json!("NEVER_LOG_THIS_VALUE");
    manifest["provenance"] = json!({"private":"NEVER_LOG_THIS_VALUE"});
    manifest["assessment"]["discovery"]["observations"][0]["path"] = json!("NEVER_LOG_THIS_VALUE");
    manifest["assessment"]["representation"]["losses"][0]["symbol"] = json!("NEVER_LOG_THIS_VALUE");
    let metadata = read(&value);
    assert!(matches!(metadata, CaptureMetadata::Recognized { .. }));
    for complete in [false, true] {
        let mut report = GenerationReport::empty();
        report.complete = complete;
        metadata.attach(&mut report);
        assert_eq!(report.complete, complete);
        assert_eq!(report.diagnostics.len(), 3);
        assert_eq!(report.warning_count(), 2);
        assert!(
            !serde_json::to_string(&report)
                .expect("metadata report serializes")
                .contains("NEVER_LOG_THIS_VALUE")
        );
    }
}
