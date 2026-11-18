//! Typed fixtures shared by manifest encoding and schema parity tests.
use super::*;
use crate::analysis::SymbolKind;
use crate::schema_parity_support::config;
use crate::selection::ProducerAssessment;
use crate::selection::precision::{
    SelectionFallback as PrecisionFallback, SelectionFallbackReason, SelectionPosition,
    SelectionPositionKind,
};

pub(crate) fn precision_fixture() -> SelectionPrecision {
    SelectionPrecision {
        affected_positions: 2,
        omitted_targets: 2,
        fallbacks: vec![
            PrecisionFallback {
                position: SelectionPosition {
                    symbol: "pkg.mod.call".to_owned(),
                    symbol_kind: SymbolKind::Function,
                    kind: SelectionPositionKind::Parameter { ordinal: 0 },
                },
                target: "pkg.mod.Value".to_owned(),
                reason: SelectionFallbackReason::NotSelected,
            },
            PrecisionFallback {
                position: SelectionPosition {
                    symbol: "pkg.mod.Prop".to_owned(),
                    symbol_kind: SymbolKind::Property,
                    kind: SelectionPositionKind::Setter,
                },
                target: "pkg.mod.Other".to_owned(),
                reason: SelectionFallbackReason::Disabled,
            },
        ],
    }
}

pub(crate) fn full_manifest_fixture() -> SemanticManifest {
    SemanticManifest {
        generator_version: env!("CARGO_PKG_VERSION"),
        requested: SelectionProfile {
            roots: vec!["pkg.mod".to_owned()],
            referenced_types: "include".to_owned(),
            config: config::config(),
            call_builders: true,
            type_families: Some([("explicit_none", 1)].into()),
        },
        selected_model: "deduplicated".to_owned(),
        effective_features: vec!["pyo3/extension-module".to_owned()],
        acquisition: AcquisitionCompleteness {
            complete: true,
            source_kind: "external_ir".to_owned(),
            provenance: vec!["fixture".to_owned()],
        },
        producer: Some(ProducerAssessment::absent()),
        source: SourceIdentity {
            input_hashes: vec![SourceInputHash {
                path: "schema.json".to_owned(),
                hash: "ab".repeat(32),
            }],
            transport_sha256: Some(format!("sha256:{}", "cd".repeat(32))),
            transport_bytes: Some(512),
        },
        operation_id: Some("op:fnv1a64:0000000000000000".to_owned()),
        rust: RustArtifactIdentity {
            sha256: "ef".repeat(32),
            bytes: 2048,
        },
        interfaces: vec![RustInterface {
            path: "pkg::Item".to_owned(),
            kind: "struct".to_owned(),
            visibility: "pub".to_owned(),
            signature: Some("pub struct Item".to_owned()),
            docs: vec!["An item.".to_owned()],
            exposure: vec!["pkg.Item".to_owned()],
            fields: vec![RustField {
                name: Some("value".to_owned()),
                visibility: "pub".to_owned(),
                ty: "i32".to_owned(),
                docs: vec!["The value.".to_owned()],
            }],
            tuple_shape: None,
            value: None,
            variants: vec![RustVariant {
                name: "Variant".to_owned(),
                discriminant: Some("1".to_owned()),
                fields: Vec::new(),
                tuple_shape: None,
                docs: vec!["A variant.".to_owned()],
            }],
            derives: vec!["Clone".to_owned()],
            repr: Some("C".to_owned()),
            impl_self: Some("Item".to_owned()),
            impl_trait: Some("Debug".to_owned()),
            supertraits: vec!["Send".to_owned()],
            target: Some("pkg.Item".to_owned()),
        }],
        wrappers: vec![WrapperSurface {
            python_path: "pkg.Item".to_owned(),
            rust_path: Some("pkg::Item".to_owned()),
            direct_bases: vec!["pkg.Base".to_owned()],
            ancestors: vec!["pkg.Base".to_owned()],
            hierarchy_complete: Some(true),
            actual_supertraits: vec!["Base".to_owned()],
        }],
        enums: vec![EnumSurface {
            python_path: "pkg.Kind".to_owned(),
            rust_path: Some("pkg::Kind".to_owned()),
            kind: "int".to_owned(),
            string_backed: Some(false),
            variants: vec![EnumVariantSurface {
                python_name: "ONE".to_owned(),
                rust_name: "One".to_owned(),
                value_repr: "1".to_owned(),
                discriminant: Some("1".to_owned()),
            }],
            aliases: vec![EnumAliasSurface {
                python_name: "ALIAS".to_owned(),
                rust_name: "Alias".to_owned(),
                target_python_name: "ONE".to_owned(),
                target_rust_name: "One".to_owned(),
                value_repr: "1".to_owned(),
            }],
            value_semantics: "integer".to_owned(),
            repr: Some("i32".to_owned()),
            ordered: true,
            source: None,
        }],
        properties: vec![PropertySurface {
            python_path: "pkg.Item.value".to_owned(),
            getters: vec!["get_value".to_owned()],
            setters: vec!["set_value".to_owned()],
            mutable: true,
            exposures: vec!["pkg.Item.value".to_owned()],
        }],
        callables: vec![PythonCallable {
            python_path: "pkg.call".to_owned(),
            kind: "function".to_owned(),
            signature_readable: Some(true),
            parameters: vec![PythonParameter {
                ordinal: 0,
                original_ordinal: Some(0),
                python_name: "value".to_owned(),
                rust_name: Some("value".to_owned()),
                kind: "positional".to_owned(),
                has_default: false,
            }],
            rust_paths: vec!["pkg::call".to_owned()],
            source_member: Some("pkg.call".to_owned()),
            exposures: vec!["pkg.call".to_owned()],
        }],
        builders: vec![BuilderSurface {
            python_path: "pkg.Item.__init__".to_owned(),
            source_member: "pkg.Item.__init__".to_owned(),
            class: Some("Item".to_owned()),
            dispatcher: "Item::new".to_owned(),
            parameters: Vec::new(),
            rust_type: "ItemBuilder".to_owned(),
            path: "pkg::ItemBuilder".to_owned(),
            visibility: "pub".to_owned(),
            entry_functions: vec!["new".to_owned()],
            setters: vec!["value".to_owned()],
            call: Some("build".to_owned()),
            exposures: vec!["pkg.Item".to_owned()],
        }],
        exports: vec![ExportSurface {
            origin: "pkg".to_owned(),
            target: "pkg.Item".to_owned(),
            kind: "class".to_owned(),
            rust_path: Some("pkg::Item".to_owned()),
        }],
        aliases: vec![TypeAliasSurface {
            python_path: Some("pkg.Alias".to_owned()),
            path: "pkg.Alias".to_owned(),
            visibility: "pub".to_owned(),
            target: "pkg.Item".to_owned(),
            docs: vec!["Alias docs.".to_owned()],
        }],
        selection: SelectionSurface {
            retained: vec![RetainedSymbol {
                symbol: "pkg.Item".to_owned(),
                extent: "module".to_owned(),
            }],
            causes: vec![SelectionCause {
                symbol: "pkg.Item".to_owned(),
                extent: "module".to_owned(),
                cause: "root".to_owned(),
                from: None,
                from_extent: None,
                edge: None,
            }],
            fallbacks: vec![SelectionFallback {
                source: "pkg.call".to_owned(),
                target: "pkg.Other".to_owned(),
                reason: "not_selected".to_owned(),
            }],
        },
        precision: Some(precision_fixture()),
    }
}
