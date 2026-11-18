//! Exhaustive manifest wire parity, including schema-only precision kinds.
//! Nested under `output` to construct every private `ProducerAssessment` field explicitly.
use super::ProducerAssessment;
use crate::analysis::SymbolKind;
use crate::schema::{EnumAliasIr, EnumKindIr, EnumVariantIr};
use crate::schema_parity_support::schema as schema_support;
use crate::selection::enum_source_facts::EnumSourceFacts;
use crate::selection::manifest::fixtures::full_manifest_fixture;
use crate::selection::manifest::*;
use crate::selection::precision::{
    SelectionFallback as PrecisionFallback, SelectionFallbackReason, SelectionPosition,
    SelectionPositionKind, SelectionPrecision,
};
use serde_json::{Value, json};
#[cfg(test)]
use std::thread;

const SCHEMA: &str = include_str!("../../../../../schemas/semantic_manifest.json");
// Completed envelopes require producer/precision despite the shared DTO's Options.
const OPTIONAL: &[(&str, &[&str])] = &[("/$defs/profile", &["type_families"])];

fn producer(status: &'static str) -> ProducerAssessment {
    let recognized = status == "recognized";
    ProducerAssessment {
        status,
        source_complete: recognized.then_some(true),
        representation_complete: recognized.then_some(false),
        schema_sha256: recognized.then(|| "ab".repeat(32)),
    }
}

fn position_kinds() -> [SelectionPositionKind; 5] {
    [
        SelectionPositionKind::Parameter { ordinal: 0 },
        SelectionPositionKind::SyntheticParameter { ordinal: 1 },
        SelectionPositionKind::Return,
        SelectionPositionKind::Getter,
        SelectionPositionKind::Setter,
    ]
}

fn position_name(kind: SelectionPositionKind) -> &'static str {
    // No wildcard: adding or removing a typed kind requires reviewing this list and
    // the two schema-only kinds in `schema_only_document` together.
    match kind {
        SelectionPositionKind::Parameter { .. } => "parameter",
        SelectionPositionKind::SyntheticParameter { .. } => "synthetic_parameter",
        SelectionPositionKind::Return => "return",
        SelectionPositionKind::Getter => "getter",
        SelectionPositionKind::Setter => "setter",
    }
}

fn precision_fallback(
    kind: SelectionPositionKind,
    symbol_kind: SymbolKind,
    reason: SelectionFallbackReason,
) -> PrecisionFallback {
    match symbol_kind {
        SymbolKind::Function
        | SymbolKind::Method
        | SymbolKind::Closure
        | SymbolKind::Property
        | SymbolKind::TypeAlias => {}
    }
    match reason {
        SelectionFallbackReason::NotSelected | SelectionFallbackReason::Disabled => {}
    }
    PrecisionFallback {
        position: SelectionPosition {
            symbol: format!("parity.{}", position_name(kind)),
            symbol_kind,
            kind,
        },
        target: "parity.Value".into(),
        reason,
    }
}

fn precision() -> SelectionPrecision {
    let fallbacks: Vec<_> = position_kinds()
        .into_iter()
        .flat_map(|kind| {
            [
                SymbolKind::Function,
                SymbolKind::Method,
                SymbolKind::Closure,
                SymbolKind::Property,
                SymbolKind::TypeAlias,
            ]
            .into_iter()
            .flat_map(move |symbol_kind| {
                [
                    SelectionFallbackReason::NotSelected,
                    SelectionFallbackReason::Disabled,
                ]
                .into_iter()
                .map(move |reason| precision_fallback(kind, symbol_kind, reason))
            })
        })
        .collect();
    SelectionPrecision {
        affected_positions: fallbacks.len() / 2,
        omitted_targets: 1,
        fallbacks,
    }
}

fn enum_source(kind: EnumKindIr) -> EnumSourceFacts {
    match kind {
        EnumKindIr::Enum | EnumKindIr::IntEnum | EnumKindIr::StrEnum => {}
    }
    EnumSourceFacts {
        name: "parity.Kind".into(),
        kind,
        is_flag: true,
        is_open: true,
        string_backed: true,
        plain_mirror: true,
        variants: vec![EnumVariantIr {
            py_name: "ONE".into(),
            value_repr: "1".into(),
        }],
        aliases: vec![EnumAliasIr {
            py_name: "ALIAS".into(),
            target_py_name: "ONE".into(),
            value_repr: "1".into(),
        }],
    }
}

fn parameter(kind: &str) -> PythonParameter {
    PythonParameter {
        ordinal: 0,
        original_ordinal: Some(0),
        python_name: "value".into(),
        rust_name: Some("value".into()),
        kind: kind.into(),
        has_default: true,
    }
}

fn selection() -> SelectionSurface {
    let mut causes = Vec::new();
    for extent in ["structure", "surface"] {
        causes.push(SelectionCause {
            symbol: "parity.Value".into(),
            extent: extent.into(),
            cause: "root".into(),
            from: None,
            from_extent: None,
            edge: None,
        });
        for from_extent in ["structure", "surface"] {
            for edge in [
                "alias",
                "ancestor",
                "export",
                "inherited_member",
                "owner",
                "scope_member",
                "shadow",
                "type_reference",
            ] {
                causes.push(SelectionCause {
                    symbol: "parity.Value".into(),
                    extent: extent.into(),
                    cause: "dependency".into(),
                    from: Some("parity.call".into()),
                    from_extent: Some(from_extent.into()),
                    edge: Some(edge.into()),
                });
            }
        }
    }
    SelectionSurface {
        retained: ["structure", "surface"]
            .into_iter()
            .map(|extent| RetainedSymbol {
                symbol: "parity.Value".into(),
                extent: extent.into(),
            })
            .collect(),
        causes,
        fallbacks: ["not_selected", "disabled"]
            .into_iter()
            .map(|reason| SelectionFallback {
                source: "parity.call".into(),
                target: "parity.Value".into(),
                reason: reason.into(),
            })
            .collect(),
    }
}

fn interfaces(manifest: &mut SemanticManifest) {
    let interface = &mut manifest.interfaces[0];
    interface.tuple_shape = Some("tuple".into());
    interface.value = Some("1".into());
    interface.variants[0].fields = interface.fields.clone();
    interface.variants[0].tuple_shape = Some("tuple".into());
    let template = interface.clone();
    manifest.interfaces = [
        "module",
        "trait",
        "trait_fn",
        "trait_type",
        "trait_const",
        "impl",
        "impl_fn",
        "impl_type",
        "impl_const",
        "fn",
        "struct",
        "enum",
        "const",
        "static",
        "type_alias",
        "use",
    ]
    .into_iter()
    .map(|kind| {
        let mut interface = template.clone();
        interface.kind = kind.into();
        interface
    })
    .collect();
}

fn enums(manifest: &mut SemanticManifest) {
    let template = manifest.enums[0].clone();
    manifest.enums = ["Enum", "IntEnum", "StrEnum", "Flag", "IntFlag", "unknown"]
        .into_iter()
        .flat_map(|kind| {
            let template = template.clone();
            ["flag_value_newtype", "named_enum", "class_wrapper"]
                .into_iter()
                .flat_map(move |semantics| {
                    let template = template.clone();
                    [EnumKindIr::Enum, EnumKindIr::IntEnum, EnumKindIr::StrEnum]
                        .into_iter()
                        .map(move |source_kind| {
                            let mut value = template.clone();
                            value.kind = kind.into();
                            value.value_semantics = semantics.into();
                            value.source = Some(enum_source(source_kind));
                            value
                        })
                })
        })
        .collect();
}

fn callables(manifest: &mut SemanticManifest) {
    let template = manifest.callables[0].clone();
    manifest.callables = [
        "function",
        "method",
        "closure",
        "instance_method",
        "class_method",
        "static_method",
        "constructor",
        "callable",
        "unknown",
    ]
    .into_iter()
    .map(|kind| {
        let mut callable = template.clone();
        callable.kind = kind.into();
        callable.parameters = [
            "PositionalOnly",
            "PositionalOrKeyword",
            "VarPositional",
            "KeywordOnly",
            "VarKeyword",
            "synthetic",
        ]
        .into_iter()
        .map(parameter)
        .collect();
        callable
    })
    .collect();
    manifest.builders[0].parameters = [
        "PositionalOnly",
        "PositionalOrKeyword",
        "VarPositional",
        "KeywordOnly",
        "VarKeyword",
    ]
    .into_iter()
    .map(|kind| BuilderParameter {
        python_name: "value".into(),
        kind: kind.into(),
        has_default: true,
        required: false,
    })
    .collect();
    let template = manifest.exports[0].clone();
    manifest.exports = ["import", "prelude"]
        .into_iter()
        .map(|kind| {
            let mut export = template.clone();
            export.kind = kind.into();
            export
        })
        .collect();
}

fn manifest() -> SemanticManifest {
    let mut manifest = full_manifest_fixture();
    manifest.requested.type_families = Some([("explicit_none", 1)].into());
    manifest.effective_features = [
        "numpy",
        "num-complex",
        "limited-api",
        "pypy",
        "graalpy",
        "free-threaded",
        "python>=3.8",
        "python>=3.9",
        "python>=3.10",
        "python>=3.11",
        "python>=3.12",
        "python>=3.13",
        "python>=3.14",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    manifest.producer = Some(producer("recognized"));
    manifest.precision = Some(precision());
    manifest.selection = selection();
    interfaces(&mut manifest);
    enums(&mut manifest);
    callables(&mut manifest);
    manifest
}

fn nullable_interfaces(manifest: &mut SemanticManifest) {
    for interface in &mut manifest.interfaces {
        interface.signature = None;
        interface.tuple_shape = None;
        interface.value = None;
        interface.repr = None;
        interface.impl_self = None;
        interface.impl_trait = None;
        interface.target = None;
        for field in &mut interface.fields {
            field.name = None;
        }
        for variant in &mut interface.variants {
            variant.discriminant = None;
            variant.tuple_shape = None;
            for field in &mut variant.fields {
                field.name = None;
            }
        }
    }
}

fn nullable_surfaces(manifest: &mut SemanticManifest) {
    for wrapper in &mut manifest.wrappers {
        wrapper.rust_path = None;
        wrapper.hierarchy_complete = None;
    }
    for value in &mut manifest.enums {
        value.rust_path = None;
        value.string_backed = None;
        value.repr = None;
        value.source = None;
        for variant in &mut value.variants {
            variant.discriminant = None;
        }
    }
    for callable in &mut manifest.callables {
        callable.signature_readable = None;
        callable.source_member = None;
        for parameter in &mut callable.parameters {
            parameter.original_ordinal = None;
            parameter.rust_name = None;
        }
    }
}

fn nullable(mut manifest: SemanticManifest) -> SemanticManifest {
    manifest.requested.type_families = None;
    manifest.source.transport_sha256 = None;
    manifest.source.transport_bytes = None;
    // operation_id is not nullable: emission/report.rs always supplies Some(identity).
    nullable_interfaces(&mut manifest);
    nullable_surfaces(&mut manifest);
    for builder in &mut manifest.builders {
        builder.call = None;
        builder.class = None;
    }
    for export in &mut manifest.exports {
        export.rust_path = None;
    }
    for alias in &mut manifest.aliases {
        alias.python_path = None;
    }
    manifest
}

fn schema_only_document(manifest: &SemanticManifest) -> Value {
    let mut document = serde_json::to_value(manifest).unwrap();
    // Schema-only kinds with no typed producer. Do not invent production variants.
    let template = document["precision"]["fallbacks"][0].clone();
    document["precision"]["fallbacks"] = ["setter_result", "type_alias"]
        .into_iter()
        .map(|kind| {
            let mut fallback = template.clone();
            fallback["position"]["kind"] = json!({"kind": kind});
            fallback
        })
        .collect();
    document["precision"]["affected_positions"] = json!(2);
    document
}

fn documents() -> Vec<Value> {
    let template = manifest();
    let mut documents = vec![schema_only_document(&template)];
    // Six producer states also cover every envelope enum without a Cartesian product.
    for (index, status) in [
        "not_supplied",
        "absent",
        "invalid",
        "schema_mismatch",
        "recognized",
    ]
    .into_iter()
    .enumerate()
    {
        let mut manifest = template.clone();
        manifest.producer = Some(producer(status));
        manifest.selected_model = ["single", "flat", "deduplicated"][index % 3].into();
        manifest.requested.referenced_types = ["include", "dynamic"][index % 2].into();
        manifest.acquisition.source_kind = ["live", "external_ir"][index % 2].into();
        documents.push(serde_json::to_value(&manifest).unwrap());
    }
    documents.push(serde_json::to_value(nullable(template)).unwrap());
    documents
}

#[test]
fn semantic_manifest_wire_parity() {
    schema_support::check(SCHEMA, &documents(), "/$defs/precision", OPTIONAL);
}

#[test]
fn typed_position_kinds_require_review_of_schema_only_kinds() {
    let names: Vec<_> = position_kinds().into_iter().map(position_name).collect();
    assert_eq!(
        names,
        [
            "parameter",
            "synthetic_parameter",
            "return",
            "getter",
            "setter"
        ]
    );
    for kind in position_kinds() {
        assert_eq!(
            serde_json::to_value(kind).unwrap()["kind"],
            position_name(kind)
        );
    }
}

#[test]
fn semantic_manifest_operation_identity_is_not_nullable() {
    // The shared DTO uses Option, but a successful emission always attaches an identity.
    // Keep the invalid DTO state visible instead of treating it as a nullable wire field.
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    let validator = schema_support::fragment(&schema, "");
    let mut manifest = manifest();
    assert!(validator.is_valid(&serde_json::to_value(&manifest).unwrap()));
    manifest.operation_id = None;
    let document = serde_json::to_value(manifest).unwrap();
    assert!(document["operation_id"].is_null());
    assert!(!validator.is_valid(&document));
}

#[test]
fn semantic_manifest_required_entry_drift_is_detected() {
    let mut schema: Value = serde_json::from_str(SCHEMA).unwrap();
    schema["$defs"]["precision"]["required"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let documents = documents();
    let failure = thread::scope(|scope| {
        scope
            .spawn(|| {
                schema_support::assert_parity(&schema, &documents, OPTIONAL);
            })
            .join()
    });
    assert!(
        failure.is_err(),
        "removing a required field must fail parity"
    );
}
