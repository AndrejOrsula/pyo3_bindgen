//! Exhaustive observed-analysis wire fixtures, including nullable and tagged alternatives.
use super::*;
use crate::analysis::PrecisionPolicy;
use crate::schema_parity_support::schema as schema_support;
use serde_json::Value;
use std::collections::BTreeMap;

fn optional<T>(present: bool, value: T) -> Option<T> {
    present.then_some(value)
}

use crate::schema_parity_support::config as config_fixture;
use config_fixture::config;

fn reasons() -> Vec<Reason> {
    vec![
        Reason::Mapped,
        Reason::ExplicitAny,
        Reason::MissingAnnotation,
        Reason::UnreadableAnnotation,
        Reason::UninspectedAnnotation,
        Reason::UntrustedAnnotation,
        Reason::InvalidAnnotation,
        Reason::MissingTypeInformation,
        Reason::DynamicAnnotation,
        Reason::UnresolvedReference,
        Reason::KnownTypeUnavailable,
        Reason::TypeVariable,
        Reason::NonRuntimeProtocol,
        Reason::UnsupportedUnion,
        Reason::NoneDynamic,
        Reason::UnsupportedBuiltin,
        Reason::AsyncHandle,
        Reason::DictionaryUnhashableKey,
        Reason::DictionaryDynamicValue,
        Reason::SetElementErased,
        Reason::FrozenSetElementErased,
        Reason::TupleElementsErased,
        Reason::CollectionWrapperUnavailable,
        Reason::NumpyUntyped,
        Reason::LocalArgumentsErased,
        Reason::CallableSignatureErased,
        Reason::IpAddressWidened,
        Reason::ConstructorSelf,
        Reason::SetterUnit,
        Reason::LiteralUnionAmbiguous,
        Reason::LiteralUnionLimit,
        Reason::LiteralUnionUnsupported,
    ]
    .into_iter()
    .map(exhaustive_reason)
    .collect()
}

fn causes() -> Vec<AnnotationCause> {
    vec![
        AnnotationCause::ExplicitAny,
        AnnotationCause::Mapping,
        AnnotationCause::Sequence,
        AnnotationCause::Iterable,
        AnnotationCause::Iterator,
        AnnotationCause::Callable,
        AnnotationCause::ForbiddenName,
    ]
    .into_iter()
    .map(exhaustive_annotation_cause)
    .collect()
}

fn annotation(index: usize, present: bool) -> AnnotationInfo {
    let statuses = [
        AnnotationStatus::Absent,
        AnnotationStatus::Inferred,
        AnnotationStatus::Text,
        AnnotationStatus::NoneValue,
        AnnotationStatus::RuntimeObject,
        AnnotationStatus::Unreadable,
        AnnotationStatus::Uninspected,
    ];
    let outcomes = [
        AnnotationOutcome::Parsed,
        AnnotationOutcome::Unmapped,
        AnnotationOutcome::ParseFailed,
        AnnotationOutcome::UntrustedSource,
        AnnotationOutcome::NotLowered,
    ];
    let uninspected = [
        UninspectedReason::Variadic,
        UninspectedReason::AsyncResult,
        UninspectedReason::AsyncSetter,
        UninspectedReason::NoAccessor,
        UninspectedReason::SyntheticParameter,
        UninspectedReason::TypeAlias,
        UninspectedReason::Structural,
    ];
    AnnotationInfo {
        status: exhaustive_annotation_status(statuses[index % statuses.len()]),
        spelling: optional(present, "int".into()),
        outcome: optional(
            present,
            exhaustive_annotation_outcome(outcomes[index % outcomes.len()]),
        ),
        uninspected_reason: optional(
            present,
            exhaustive_uninspected_reason(uninspected[index % uninspected.len()]),
        ),
        causes: causes(),
    }
}

fn scopes(present: bool) -> Vec<RustScope> {
    vec![
        RustScope::Module,
        RustScope::Inherent {
            class: "Class".into(),
            delegate: optional(present, "Trait".into()),
        },
        RustScope::Trait {
            name: "Trait".into(),
        },
        RustScope::TraitImplementation {
            class: "Class".into(),
            trait_name: "Trait".into(),
        },
        RustScope::TypeAlias,
    ]
}

fn positions() -> Vec<PositionKind> {
    vec![
        PositionKind::Parameter { ordinal: 0 },
        PositionKind::SyntheticParameter { ordinal: 0 },
        PositionKind::Return,
        PositionKind::Getter,
        PositionKind::Setter,
        PositionKind::SetterResult,
        PositionKind::AwaitedReturn,
        PositionKind::TypeAlias,
    ]
}

fn mapping(index: usize, present: bool) -> PositionMapping {
    let origins = [
        TypeOrigin::Annotation,
        TypeOrigin::ClassDeclaration,
        TypeOrigin::RuntimeValue,
        TypeOrigin::Getter,
        TypeOrigin::Unknown,
        TypeOrigin::AsyncHandle,
        TypeOrigin::Structural,
    ];
    PositionMapping {
        bound_symbol: "parity.call".into(),
        declaring_member: optional(present, "parity.call".into()),
        rust_module: "parity".into(),
        python_parameter: optional(present, "arg".into()),
        owned_type: "i32".into(),
        parameter_type: "i32".into(),
        emitted_type: "i32".into(),
        direction: exhaustive_direction([Direction::Owned, Direction::Parameter][index % 2]),
        annotation: annotation(index, present),
        effective_annotation: annotation(index, present),
        annotation_source: optional(present, "parity.call".into()),
        origin: exhaustive_type_origin(origins[index % origins.len()]),
        components: vec![TypeComponent {
            path: vec![0],
            owned_reasons: reasons(),
            parameter_reasons: reasons(),
        }],
        enum_references: vec![EnumReference {
            path: vec![0],
            bound_symbol: "parity.Alias".into(),
            symbol: "parity.Enum".into(),
        }],
        locations: scopes(present)
            .into_iter()
            .map(|scope| RustLocation {
                scope: exhaustive_scope(scope),
                member: "call".into(),
                parameter: optional(present, "arg".into()),
            })
            .collect(),
    }
}

fn type_positions(present: bool) -> Vec<TypePosition> {
    let symbols = [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Closure,
        SymbolKind::Property,
        SymbolKind::TypeAlias,
    ];
    (0..35)
        .map(|index| TypePosition {
            identity: PositionIdentity {
                symbol: "parity.call".into(),
                symbol_kind: exhaustive_symbol_kind(symbols[index % symbols.len()]),
                kind: exhaustive_position(positions()[index % 8].clone()),
                signature_ordinal: Some(1),
            },
            mappings: vec![mapping(index, present)],
        })
        .collect()
}

fn overload_locations(present: bool) -> Vec<AnalyzedOverloadLocation> {
    scopes(present)
        .into_iter()
        .map(|scope| AnalyzedOverloadLocation {
            bound_symbol: "parity.call".into(),
            rust_module: "parity".into(),
            scope: exhaustive_scope(scope),
            member: "call".into(),
        })
        .collect()
}

fn overloads(present: bool) -> Vec<AnalyzedOverloadGroup> {
    [
        SymbolKind::Function,
        SymbolKind::Method,
        SymbolKind::Closure,
        SymbolKind::Property,
        SymbolKind::TypeAlias,
    ]
    .into_iter()
    .map(|symbol_kind| AnalyzedOverloadGroup {
        symbol: "parity.call".into(),
        symbol_kind: exhaustive_symbol_kind(symbol_kind),
        signatures: vec![AnalyzedOverloadSignature {
            ordinal: 1,
            parameters: [
                "positional_only",
                "positional_or_keyword",
                "var_positional",
                "keyword_only",
                "var_keyword",
            ]
            .into_iter()
            .map(|kind| AnalyzedOverloadParameter {
                name: kind.into(),
                kind,
                annotation: optional(present, "int".into()),
                has_default: true,
            })
            .collect(),
            return_annotation: optional(present, "int".into()),
            rust_locations: overload_locations(present),
        }],
    })
    .collect()
}

fn enums(present: bool) -> Vec<AnalyzedEnumMapping> {
    let families = [
        AnalyzedEnumFamily::FlagBits,
        AnalyzedEnumFamily::OpenInteger,
        AnalyzedEnumFamily::OpenString,
    ];
    let outcomes = [
        AnalyzedEnumOutcome::Mapped,
        AnalyzedEnumOutcome::Fallback,
        AnalyzedEnumOutcome::Omitted,
    ];
    let reasons = [
        AnalyzedEnumReason::Mapped,
        AnalyzedEnumReason::MetadataAbsent,
        AnalyzedEnumReason::MetadataUnavailable,
        AnalyzedEnumReason::UnsupportedPolicy,
        AnalyzedEnumReason::UnsupportedValue,
        AnalyzedEnumReason::ConfigurationDisabled,
        AnalyzedEnumReason::ClassFallback,
        AnalyzedEnumReason::MirrorFallback,
    ];
    (0..8)
        .map(|index| AnalyzedEnumMapping {
            symbol: "parity.Enum".into(),
            family: exhaustive_analyzed_enum_family(families[index % families.len()]),
            outcome: exhaustive_analyzed_enum_outcome(outcomes[index % outcomes.len()]),
            reason: exhaustive_analyzed_enum_reason(reasons[index]),
            rust_locations: overload_locations(present),
        })
        .collect()
}

fn document(source: &str, model: &str, present: bool, assessed: bool) -> Value {
    let positions = type_positions(present);
    let overloads = overloads(present);
    let enums = enums(present);
    let exports = [
        Export {
            origin: "parity.A".into(),
            target: "parity.B".into(),
            kind: exhaustive_export_kind(ExportKind::Import),
        },
        Export {
            origin: "parity.A".into(),
            target: "parity.B".into(),
            kind: exhaustive_export_kind(ExportKind::Prelude),
        },
    ];
    let config = config();
    // PrecisionIdentity is private to its sibling module; its constructor supplies the literal.
    let policy = PrecisionPolicy::new(100)
        .with_reasons(reasons().into_iter().filter(|reason| {
            !matches!(
                reason,
                Reason::Mapped | Reason::ConstructorSelf | Reason::SetterUnit
            )
        }))
        .unwrap()
        .with_symbols(["parity.call"])
        .unwrap();
    serde_json::to_value(Document {
        operation_id: "op:fnv1a64:0000000000000000",
        generator_version: "0.6.0",
        source_kind: source,
        selected_model: model,
        effective_features: &[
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
        ],
        options: Options {
            mode: "observed",
            capture_ownership: true,
            generation: &config,
            call_builders: Some(true),
            type_families: Some(BTreeMap::from([
                ("overloads", 1),
                ("async_tasks", 1),
                ("flag_enum_values", 1),
                ("enum_alias_identity", 1),
            ])),
        },
        rust: RustIdentity {
            sha256: "0".repeat(64),
            bytes: 1,
        },
        model_nodes: 1,
        positions: WireSlice(&positions),
        exports: WireSlice(&exports),
        overloads: Some(WireSlice(&overloads)),
        enum_mappings: Some(WireSlice(&enums)),
        precision: optional(
            assessed,
            Assessment {
                policy: policy.identity(),
                positions: 1,
                fallback_positions: 1,
                explicit_any_positions: 1,
                matching_positions: 1,
            },
        ),
    })
    .unwrap()
}

#[test]
fn analysis_wire_parity() {
    let documents = [
        document("live", "single", true, true),
        document("external_ir", "flat", false, true),
        document("live", "deduplicated", true, false),
    ];
    schema_support::check(
        include_str!("../../../../../schemas/analysis.json"),
        &documents,
        "/$defs/mapping",
        &[
            ("", &["overloads", "enum_mappings"]),
            ("/properties/options", &["call_builders", "type_families"]),
            ("/$defs/mapping", &["enum_references"]),
            ("/$defs/identity", &["signature_ordinal"]),
        ],
    );
}

// A single exhaustive match template keeps the enum corpora checked without copied wrappers.
macro_rules! exhaustive_enums {
    ($($name:ident($kind:ty) { $($variant:pat_param)|+ })*) => {
        $(fn $name(value: $kind) -> $kind { match value { $($variant)|+ => value } })*
    };
}
exhaustive_enums! {
    exhaustive_reason(Reason) { Reason::Mapped
        | Reason::ExplicitAny
        | Reason::MissingAnnotation
        | Reason::UnreadableAnnotation
        | Reason::UninspectedAnnotation
        | Reason::UntrustedAnnotation
        | Reason::InvalidAnnotation
        | Reason::MissingTypeInformation
        | Reason::DynamicAnnotation
        | Reason::UnresolvedReference
        | Reason::KnownTypeUnavailable
        | Reason::TypeVariable
        | Reason::NonRuntimeProtocol
        | Reason::UnsupportedUnion
        | Reason::NoneDynamic
        | Reason::UnsupportedBuiltin
        | Reason::AsyncHandle
        | Reason::DictionaryUnhashableKey
        | Reason::DictionaryDynamicValue
        | Reason::SetElementErased
        | Reason::FrozenSetElementErased
        | Reason::TupleElementsErased
        | Reason::CollectionWrapperUnavailable
        | Reason::NumpyUntyped
        | Reason::LocalArgumentsErased
        | Reason::CallableSignatureErased
        | Reason::IpAddressWidened
        | Reason::ConstructorSelf
        | Reason::SetterUnit
        | Reason::LiteralUnionAmbiguous
        | Reason::LiteralUnionLimit
        | Reason::LiteralUnionUnsupported }
    exhaustive_annotation_cause(AnnotationCause) { AnnotationCause::ExplicitAny
        | AnnotationCause::Mapping
        | AnnotationCause::Sequence
        | AnnotationCause::Iterable
        | AnnotationCause::Iterator
        | AnnotationCause::Callable
        | AnnotationCause::ForbiddenName }
    exhaustive_annotation_status(AnnotationStatus) { AnnotationStatus::Absent
        | AnnotationStatus::Inferred
        | AnnotationStatus::Text
        | AnnotationStatus::NoneValue
        | AnnotationStatus::RuntimeObject
        | AnnotationStatus::Unreadable
        | AnnotationStatus::Uninspected }
    exhaustive_annotation_outcome(AnnotationOutcome) { AnnotationOutcome::Parsed
        | AnnotationOutcome::Unmapped
        | AnnotationOutcome::ParseFailed
        | AnnotationOutcome::UntrustedSource
        | AnnotationOutcome::NotLowered }
    exhaustive_uninspected_reason(UninspectedReason) { UninspectedReason::Variadic
        | UninspectedReason::AsyncResult
        | UninspectedReason::AsyncSetter
        | UninspectedReason::NoAccessor
        | UninspectedReason::SyntheticParameter
        | UninspectedReason::TypeAlias
        | UninspectedReason::Structural }
    exhaustive_type_origin(TypeOrigin) { TypeOrigin::Annotation
        | TypeOrigin::ClassDeclaration
        | TypeOrigin::RuntimeValue
        | TypeOrigin::Getter
        | TypeOrigin::Unknown
        | TypeOrigin::AsyncHandle
        | TypeOrigin::Structural }
    exhaustive_symbol_kind(SymbolKind) { SymbolKind::Function
        | SymbolKind::Method
        | SymbolKind::Closure
        | SymbolKind::Property
        | SymbolKind::TypeAlias }
    exhaustive_direction(Direction) { Direction::Owned | Direction::Parameter }
    exhaustive_export_kind(ExportKind) { ExportKind::Import | ExportKind::Prelude }
    exhaustive_analyzed_enum_family(AnalyzedEnumFamily) { AnalyzedEnumFamily::FlagBits
        | AnalyzedEnumFamily::OpenInteger
        | AnalyzedEnumFamily::OpenString }
    exhaustive_analyzed_enum_outcome(AnalyzedEnumOutcome) { AnalyzedEnumOutcome::Mapped
        | AnalyzedEnumOutcome::Fallback
        | AnalyzedEnumOutcome::Omitted }
    exhaustive_analyzed_enum_reason(AnalyzedEnumReason) { AnalyzedEnumReason::Mapped
        | AnalyzedEnumReason::MetadataAbsent
        | AnalyzedEnumReason::MetadataUnavailable
        | AnalyzedEnumReason::UnsupportedPolicy
        | AnalyzedEnumReason::UnsupportedValue
        | AnalyzedEnumReason::ConfigurationDisabled
        | AnalyzedEnumReason::ClassFallback
        | AnalyzedEnumReason::MirrorFallback }
}

fn exhaustive_position(value: PositionKind) -> PositionKind {
    match value {
        PositionKind::Parameter { ordinal } => PositionKind::Parameter { ordinal },
        PositionKind::SyntheticParameter { ordinal } => {
            PositionKind::SyntheticParameter { ordinal }
        }
        PositionKind::Return
        | PositionKind::Getter
        | PositionKind::Setter
        | PositionKind::SetterResult
        | PositionKind::AwaitedReturn
        | PositionKind::TypeAlias => value,
    }
}

fn exhaustive_scope(value: RustScope) -> RustScope {
    match value {
        RustScope::Module | RustScope::TypeAlias => value,
        RustScope::Inherent { class, delegate } => RustScope::Inherent { class, delegate },
        RustScope::Trait { name } => RustScope::Trait { name },
        RustScope::TraitImplementation { class, trait_name } => {
            RustScope::TraitImplementation { class, trait_name }
        }
    }
}
