//! Bounded semantic-manifest encoding.

use super::{CHECKPOINT_BYTES, MAX_MANIFEST_BYTES, SemanticManifest};
use crate::analysis::SymbolKind;
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::selection::precision::{SelectionFallback, SelectionPositionKind, SelectionPrecision};
use serde::ser::{SerializeSeq, SerializeStruct};
use serde::{Serialize, Serializer};
use std::io;

#[derive(Serialize)]
struct WirePrecisionPosition<'a> {
    symbol: &'a str,
    symbol_kind: &'static str,
    kind: SelectionPositionKind,
}

#[derive(Serialize)]
struct WirePrecisionFallback<'a> {
    position: WirePrecisionPosition<'a>,
    target: &'a str,
    reason: &'static str,
}

struct WirePrecisionFallbacks<'a>(&'a [SelectionFallback]);

impl Serialize for WirePrecisionFallbacks<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut output = serializer.serialize_seq(Some(self.0.len()))?;
        for fallback in self.0 {
            let position = fallback.position();
            output.serialize_element(&WirePrecisionFallback {
                position: WirePrecisionPosition {
                    symbol: position.symbol(),
                    symbol_kind: symbol_kind_name(position.symbol_kind()),
                    kind: position.kind(),
                },
                target: fallback.target(),
                reason: fallback.reason().code(),
            })?;
        }
        output.end()
    }
}

impl Serialize for SelectionPrecision {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut output = serializer.serialize_struct("SelectionPrecision", 3)?;
        output.serialize_field("affected_positions", &self.affected_positions())?;
        output.serialize_field("omitted_targets", &self.omitted_targets())?;
        output.serialize_field("fallbacks", &WirePrecisionFallbacks(self.fallbacks()))?;
        output.end()
    }
}

fn symbol_kind_name(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        SymbolKind::Closure => "closure",
        SymbolKind::Property => "property",
        SymbolKind::TypeAlias => "type_alias",
    }
}

impl SemanticManifest {
    /// Serialize deterministically with the independent byte bound.
    pub(crate) fn canonical_bytes(&self, budget: &BudgetTracker) -> crate::Result<Vec<u8>> {
        self.canonical_bytes_with_limit(MAX_MANIFEST_BYTES, budget)
    }

    /// Internal cap seam used to exercise the inclusive envelope boundary without creating a
    /// multi-megabyte test fixture.
    pub(super) fn canonical_bytes_with_limit(
        &self,
        limit: usize,
        budget: &BudgetTracker,
    ) -> crate::Result<Vec<u8>> {
        let mut writer = BoundedWriter::new(limit, budget);
        checkpoint(budget)?;
        let serialization = serde_json::to_writer(&mut writer, self);
        if let Some(error) = writer.failure.take() {
            return Err(error);
        }
        checkpoint(budget)?;
        serialization.map_err(|error| {
            if writer.exceeded {
                crate::PyBindgenError::CodegenError(format!(
                    "semantic manifest exceeds the {limit} byte limit"
                ))
            } else {
                crate::PyBindgenError::CodegenError(format!(
                    "semantic manifest serialization failed: {error}"
                ))
            }
        })?;
        Ok(writer.bytes)
    }
}

struct BoundedWriter<'a> {
    bytes: Vec<u8>,
    limit: usize,
    budget: &'a BudgetTracker,
    since_checkpoint: usize,
    exceeded: bool,
    failure: Option<crate::PyBindgenError>,
}

impl<'a> BoundedWriter<'a> {
    fn new(limit: usize, budget: &'a BudgetTracker) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            budget,
            since_checkpoint: 0,
            exceeded: false,
            failure: None,
        }
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        let result = self
            .budget
            .checkpoint_wall(ResourcePhase::Emission)
            .and_then(|()| {
                self.budget
                    .checkpoint_peak_rss_delta(ResourcePhase::Emission)
            });
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                self.failure = Some(error);
                Err(io::Error::other("semantic manifest resource check failed"))
            }
        }
    }
}

impl io::Write for BoundedWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.failure.is_some() {
            return Err(io::Error::other("semantic manifest resource check failed"));
        }
        let Some(next) = self.bytes.len().checked_add(bytes.len()) else {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "semantic manifest byte limit exceeded",
            ));
        };
        if next > self.limit {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "semantic manifest byte limit exceeded",
            ));
        }
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let available = CHECKPOINT_BYTES - self.since_checkpoint;
            let count = remaining.len().min(available);
            self.bytes.extend_from_slice(&remaining[..count]);
            self.since_checkpoint += count;
            remaining = &remaining[count..];
            if self.since_checkpoint == CHECKPOINT_BYTES {
                self.checkpoint()?;
                self.since_checkpoint = 0;
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn checkpoint(budget: &BudgetTracker) -> crate::Result<()> {
    budget.checkpoint_wall(ResourcePhase::Emission)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::SymbolKind;
    use crate::resource::{BudgetTracker, GenerationBudget, ResourceKind, ResourcePhase};
    use crate::selection::precision::{
        SelectionFallbackReason, SelectionPosition, SelectionPositionKind,
    };
    use crate::{Config, PyBindgenError};
    use serde_json::Value;
    use std::io::Write;
    use std::time::Duration;

    fn budget() -> BudgetTracker {
        BudgetTracker::new(GenerationBudget {
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        })
    }

    fn precision_fixture() -> SelectionPrecision {
        SelectionPrecision {
            affected_positions: 2,
            omitted_targets: 2,
            fallbacks: vec![
                SelectionFallback {
                    position: SelectionPosition {
                        symbol: "pkg.mod.call".to_owned(),
                        symbol_kind: SymbolKind::Function,
                        kind: SelectionPositionKind::Parameter { ordinal: 0 },
                    },
                    target: "pkg.mod.Value".to_owned(),
                    reason: SelectionFallbackReason::NotSelected,
                },
                SelectionFallback {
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

    fn full_manifest_fixture() -> SemanticManifest {
        SemanticManifest {
            generator_version: env!("CARGO_PKG_VERSION"),
            requested: super::super::SelectionProfile {
                roots: vec!["pkg.mod".to_owned()],
                referenced_types: "include".to_owned(),
                config: Config::default(),
                call_builders: true,
                type_families: None,
            },
            selected_model: "deduplicated".to_owned(),
            effective_features: vec!["pyo3/extension-module".to_owned()],
            acquisition: super::super::AcquisitionCompleteness {
                complete: true,
                source_kind: "external_ir".to_owned(),
                provenance: vec!["fixture".to_owned()],
            },
            producer: None,
            source: super::super::SourceIdentity {
                input_hashes: vec![super::super::SourceInputHash {
                    path: "schema.json".to_owned(),
                    hash: "ab".repeat(32),
                }],
                transport_sha256: Some("cd".repeat(32)),
                transport_bytes: Some(512),
            },
            operation_id: Some("op:fixture".to_owned()),
            rust: super::super::RustArtifactIdentity {
                sha256: "ef".repeat(32),
                bytes: 2048,
            },
            interfaces: vec![super::super::RustInterface {
                path: "pkg::Item".to_owned(),
                kind: "struct".to_owned(),
                visibility: "pub".to_owned(),
                signature: Some("pub struct Item".to_owned()),
                docs: vec!["An item.".to_owned()],
                exposure: vec!["pkg.Item".to_owned()],
                fields: vec![super::super::RustField {
                    name: Some("value".to_owned()),
                    visibility: "pub".to_owned(),
                    ty: "i32".to_owned(),
                    docs: vec!["The value.".to_owned()],
                }],
                tuple_shape: None,
                value: None,
                variants: vec![super::super::RustVariant {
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
            wrappers: vec![super::super::WrapperSurface {
                python_path: "pkg.Item".to_owned(),
                rust_path: Some("pkg::Item".to_owned()),
                direct_bases: vec!["pkg.Base".to_owned()],
                ancestors: vec!["pkg.Base".to_owned()],
                hierarchy_complete: Some(true),
                actual_supertraits: vec!["Base".to_owned()],
            }],
            enums: vec![super::super::EnumSurface {
                python_path: "pkg.Kind".to_owned(),
                rust_path: Some("pkg::Kind".to_owned()),
                kind: "int".to_owned(),
                string_backed: Some(false),
                variants: vec![super::super::EnumVariantSurface {
                    python_name: "ONE".to_owned(),
                    rust_name: "One".to_owned(),
                    value_repr: "1".to_owned(),
                    discriminant: Some("1".to_owned()),
                }],
                aliases: vec![super::super::EnumAliasSurface {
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
            properties: vec![super::super::PropertySurface {
                python_path: "pkg.Item.value".to_owned(),
                getters: vec!["get_value".to_owned()],
                setters: vec!["set_value".to_owned()],
                mutable: true,
                exposures: vec!["pkg.Item.value".to_owned()],
            }],
            callables: vec![super::super::PythonCallable {
                python_path: "pkg.call".to_owned(),
                kind: "function".to_owned(),
                signature_readable: Some(true),
                parameters: vec![super::super::PythonParameter {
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
            builders: vec![super::super::BuilderSurface {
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
            exports: vec![super::super::ExportSurface {
                origin: "pkg".to_owned(),
                target: "pkg.Item".to_owned(),
                kind: "class".to_owned(),
                rust_path: Some("pkg::Item".to_owned()),
            }],
            aliases: vec![super::super::TypeAliasSurface {
                python_path: Some("pkg.Alias".to_owned()),
                path: "pkg.Alias".to_owned(),
                visibility: "pub".to_owned(),
                target: "pkg.Item".to_owned(),
                docs: vec!["Alias docs.".to_owned()],
            }],
            selection: super::super::SelectionSurface {
                retained: vec![super::super::RetainedSymbol {
                    symbol: "pkg.Item".to_owned(),
                    extent: "module".to_owned(),
                }],
                causes: vec![super::super::SelectionCause {
                    symbol: "pkg.Item".to_owned(),
                    extent: "module".to_owned(),
                    cause: "root".to_owned(),
                    from: None,
                    from_extent: None,
                    edge: None,
                }],
                fallbacks: vec![super::super::SelectionFallback {
                    source: "pkg.call".to_owned(),
                    target: "pkg.Other".to_owned(),
                    reason: "not_selected".to_owned(),
                }],
            },
            precision: Some(precision_fixture()),
        }
    }

    #[test]
    fn borrowed_precision_preserves_shape_count_and_bytes() {
        let precision = precision_fixture();
        let first = serde_json::to_vec(&precision).expect("precision serializes");
        let second = serde_json::to_vec(&precision).expect("precision serializes twice");
        assert_eq!(first, second);
        let value: Value = serde_json::from_slice(&first).expect("precision JSON");
        assert_eq!(value["affected_positions"], 2);
        assert_eq!(value["omitted_targets"], 2);
        assert_eq!(value["fallbacks"].as_array().map(Vec::len), Some(2));
        assert_eq!(value["fallbacks"][0]["position"]["symbol"], "pkg.mod.call");
        assert_eq!(value["fallbacks"][1]["reason"], "disabled");
    }

    #[test]
    fn precision_positions_nest_their_kind_object() {
        let value = serde_json::to_value(precision_fixture()).expect("precision serializes");
        assert_eq!(
            value["fallbacks"][0]["position"],
            serde_json::json!({
                "symbol": "pkg.mod.call",
                "symbol_kind": "function",
                "kind": {"kind": "parameter", "ordinal": 0}
            })
        );
        assert_eq!(
            value["fallbacks"][1]["position"],
            serde_json::json!({
                "symbol": "pkg.mod.Prop",
                "symbol_kind": "property",
                "kind": {"kind": "setter"}
            })
        );
    }

    #[test]
    fn every_encodable_position_kind_is_a_manifest_schema_kind() {
        let kinds = [
            SelectionPositionKind::Parameter { ordinal: 0 },
            SelectionPositionKind::SyntheticParameter { ordinal: 1 },
            SelectionPositionKind::Return,
            SelectionPositionKind::Getter,
            SelectionPositionKind::Setter,
        ];
        for kind in kinds {
            // No wildcard: a new variant must be added to `kinds` before this compiles.
            match kind {
                SelectionPositionKind::Parameter { .. }
                | SelectionPositionKind::SyntheticParameter { .. }
                | SelectionPositionKind::Return
                | SelectionPositionKind::Getter
                | SelectionPositionKind::Setter => {}
            }
        }
        for schema in [include_str!(
            "../../../../../schemas/semantic_manifest.json"
        )] {
            let schema: Value = serde_json::from_str(schema).expect("manifest schema JSON");
            let fragment = schema
                .pointer("/$defs/precision/properties/fallbacks/items/properties/position/properties/kind")
                .expect("position kind schema");
            let validator =
                jsonschema::validator_for(fragment).expect("position kind schema compiles");
            for kind in &kinds {
                let value = serde_json::to_value(kind).expect("position kind serializes");
                assert!(
                    validator.is_valid(&value),
                    "{value} is not a manifest position kind"
                );
            }
        }
    }

    #[test]
    fn full_manifest_encoding_matches_unbounded_serde_bytes() {
        let manifest = full_manifest_fixture();
        let expected = serde_json::to_vec(&manifest).expect("manifest serializes");
        let actual = manifest
            .canonical_bytes(&budget())
            .expect("manifest remains within the default cap");
        assert_eq!(actual, expected);
        assert_ne!((actual).len(), 0);
    }

    #[test]
    fn byte_cap_accepts_exact_and_plus_one_but_rejects_zero() {
        let manifest = full_manifest_fixture();
        let expected = serde_json::to_vec(&manifest).expect("manifest serializes");
        let exact = manifest
            .canonical_bytes_with_limit(expected.len(), &budget())
            .expect("the inclusive boundary must be accepted");
        let plus_one = manifest
            .canonical_bytes_with_limit(
                expected.len().checked_add(1).expect("fixture length fits"),
                &budget(),
            )
            .expect("one byte of headroom must be accepted");
        assert_eq!(exact, expected);
        assert_eq!(plus_one, expected);
        assert!(matches!(
            manifest.canonical_bytes_with_limit(expected.len() - 1, &budget()),
            Err(PyBindgenError::CodegenError(message)) if message.contains("byte limit")
        ));
        let error = manifest
            .canonical_bytes_with_limit(0, &budget())
            .expect_err("zero cap must reject the first byte");
        assert!(
            matches!(error, PyBindgenError::CodegenError(message) if message.contains("0 byte limit"))
        );
    }

    #[test]
    fn large_write_checkpoints_at_cumulative_byte_boundaries() {
        let tracker = BudgetTracker::new(GenerationBudget {
            max_wall_time: Duration::ZERO,
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let mut writer = BoundedWriter::new(CHECKPOINT_BYTES * 2, &tracker);
        let input = vec![b'x'; CHECKPOINT_BYTES + 1];
        assert!(writer.write_all(&input).is_err());
        assert_eq!(writer.bytes.len(), CHECKPOINT_BYTES);
        assert!(matches!(
            writer.failure,
            Some(PyBindgenError::ResourceLimitExceeded(error))
                if error.kind == ResourceKind::WallTime
                    && error.phase == ResourcePhase::Emission
        ));
    }

    #[test]
    fn zero_wall_budget_returns_typed_emission_error_at_entry() {
        let manifest = full_manifest_fixture();
        let tracker = BudgetTracker::new(GenerationBudget {
            max_wall_time: Duration::ZERO,
            max_peak_rss_delta_bytes: None,
            ..GenerationBudget::default()
        });
        let error = manifest
            .canonical_bytes(&tracker)
            .expect_err("zero wall budget must fail before encoding");
        assert!(matches!(
            error,
            PyBindgenError::ResourceLimitExceeded(resource)
                if resource.kind == ResourceKind::WallTime
                    && resource.phase == ResourcePhase::Emission
        ));
    }
}
