use std::collections::BTreeMap;
use std::io::Write;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    CaptureAssessment, CaptureByteLimitExceeded, CaptureDiscovery, CaptureFailure, CaptureLoss,
    CaptureManifest, CaptureOptions, CaptureOutput, CapturePackage, CapturePolicy, CaptureRuntime,
    FailureData, SchemaIdentity,
};
use crate::resource::{BudgetTracker, ResourceKind, ResourcePhase};
use crate::{Config, PyBindgenError, SchemaIr, TextArtifact};

impl Serialize for CaptureAssessment {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Representation<'a> {
            complete: bool,
            losses: &'a [CaptureLoss],
        }
        #[derive(Serialize)]
        struct Assessment<'a> {
            discovery: &'a CaptureDiscovery,
            representation: Representation<'a>,
            complete: bool,
        }
        Assessment {
            discovery: &self.discovery,
            representation: Representation {
                complete: self.representation_complete(),
                losses: &self.losses,
            },
            complete: self.complete(),
        }
        .serialize(serializer)
    }
}

fn checkpoint(budget: &BudgetTracker) -> crate::PyBindgenResult<()> {
    budget.checkpoint_wall(ResourcePhase::Emission)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)
}

struct Sink<'a> {
    bytes: Option<Vec<u8>>,
    hash: Sha256,
    length: usize,
    maximum: usize,
    budget: &'a BudgetTracker,
    since_checkpoint: usize,
    failure: Option<FailureData>,
}

impl<'a> Sink<'a> {
    fn new(retain: bool, maximum: usize, budget: &'a BudgetTracker) -> Self {
        Self {
            bytes: retain.then(Vec::new),
            hash: Sha256::new(),
            length: 0,
            maximum,
            budget,
            since_checkpoint: 0,
            failure: None,
        }
    }
    fn serialize(&mut self, value: &impl Serialize, newline: bool) -> Result<(), FailureData> {
        checkpoint(self.budget).map_err(FailureData::Engine)?;
        let result = serde_json::to_writer(&mut *self, value).and_then(|()| {
            if newline {
                self.write_all(b"\n").map_err(serde_json::Error::io)
            } else {
                Ok(())
            }
        });
        if let Some(failure) = self.failure.take() {
            return Err(failure);
        }
        result.map_err(|error| {
            FailureData::Engine(PyBindgenError::CodegenError(format!(
                "failed to serialize capture: {error}"
            )))
        })?;
        checkpoint(self.budget).map_err(FailureData::Engine)
    }
}

impl Write for Sink<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let observed = self.length as u128 + bytes.len() as u128;
        if observed > self.maximum as u128 {
            self.failure = Some(FailureData::ByteLimit(CaptureByteLimitExceeded {
                observed,
                limit: self.maximum,
            }));
            return Err(std::io::Error::other("capture byte limit exceeded"));
        }
        if let Err(error) = self.budget.check_whole_resource(
            ResourceKind::OutputBytes,
            ResourcePhase::Emission,
            observed,
        ) {
            self.failure = Some(FailureData::Engine(error));
            return Err(std::io::Error::other("capture output budget exceeded"));
        }
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let count = remaining.len().min(65_536 - self.since_checkpoint);
            let chunk = &remaining[..count];
            if let Some(retained) = &mut self.bytes {
                retained.extend_from_slice(chunk);
            }
            self.hash.update(chunk);
            self.length += count;
            remaining = &remaining[count..];
            self.since_checkpoint += count;
            if self.since_checkpoint == 65_536 {
                if let Err(error) = checkpoint(self.budget) {
                    self.failure = Some(FailureData::Engine(error));
                    return Err(std::io::Error::other("capture resource check failed"));
                }
                self.since_checkpoint = 0;
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn finish(
    projection: crate::syntax::capture::Projection,
    mut cfg: Config,
    options: CaptureOptions,
    runtime: CaptureRuntime,
    packages: Vec<CapturePackage>,
    budget: &BudgetTracker,
    enum_value_entries: &BTreeMap<String, crate::enum_metadata::EnumValueEntry>,
) -> Result<CaptureOutput, CaptureFailure> {
    let assessment = CaptureAssessment {
        discovery: projection.discovery,
        losses: projection.losses,
    };
    if !options.allow_partial && !assessment.complete() {
        return Err(CaptureFailure::incomplete(assessment));
    }
    let mut schema_sink = Sink::new(false, options.max_bytes, budget);
    if let Err(inner) = schema_sink.serialize(&projection.schema, false) {
        return Err(CaptureFailure {
            inner,
            assessment: Some(Box::new(assessment)),
        });
    }
    let schema_identity = SchemaIdentity {
        algorithm: "pyo3_bindgen.schema_ir.serde_json",
        sha256: format!("{:x}", schema_sink.hash.finalize()),
        bytes: schema_sink.length,
    };
    cfg.blocklist_names.sort();
    cfg.blocklist_names.dedup();
    cfg.enum_raw_fallback_paths.sort();
    cfg.enum_raw_fallback_paths.dedup();
    let manifest = CaptureManifest {
        generator_version: env!("CARGO_PKG_VERSION"),
        effective_features: crate::analysis::effective_features(),
        runtime,
        packages,
        options: CapturePolicy {
            acquisition: cfg,
            allow_partial: options.allow_partial,
        },
        schema: schema_identity,
        assessment,
        provenance: options.provenance,
    };
    #[derive(Serialize)]
    struct Extensions<'a> {
        #[serde(rename = "pyo3_bindgen.capture")]
        capture: &'a CaptureManifest,
        #[serde(
            rename = "pyo3_bindgen.overloads",
            skip_serializing_if = "Option::is_none"
        )]
        overloads: Option<OverloadManifest<'a>>,
        #[serde(rename = "pyo3_bindgen.async", skip_serializing_if = "Option::is_none")]
        asynchronous: Option<AsyncManifest<'a>>,
        #[serde(
            rename = "pyo3_bindgen.enum_values",
            skip_serializing_if = "Option::is_none"
        )]
        enum_values: Option<EnumValuesManifest<'a>>,
        #[serde(
            rename = "pyo3_bindgen.nested_classes",
            skip_serializing_if = "Option::is_none"
        )]
        nested_classes: Option<NestedManifest<'a>>,
    }
    #[derive(Serialize)]
    struct AsyncManifest<'a> {
        schema: SchemaIdentity,
        callables: Vec<AsyncRecord<'a>>,
    }
    #[derive(Serialize)]
    struct AsyncRecord<'a> {
        path: &'a str,
        role: crate::async_metadata::AsyncRole,
        kind: &'static str,
        awaited_return: &'a Option<String>,
    }
    #[derive(Serialize)]
    struct OverloadGroup<'a> {
        path: &'a str,
        kind: &'a crate::schema::FunctionKindIr,
        signatures: Vec<OverloadSignature<'a>>,
    }
    #[derive(Serialize)]
    struct OverloadSignature<'a> {
        parameters: Vec<OverloadParameter<'a>>,
        return_type: &'a str,
    }
    #[derive(Serialize)]
    struct OverloadParameter<'a> {
        name: &'a str,
        kind: &'static str,
        annotation: &'a str,
        has_default: bool,
    }
    #[derive(Serialize)]
    struct OverloadManifest<'a> {
        schema_identity: SchemaIdentity,
        groups: &'a [OverloadGroup<'a>],
    }
    #[derive(Serialize)]
    struct NestedOwner<'a> {
        class_path: &'a str,
        owner_class_path: &'a str,
    }
    #[derive(Serialize)]
    struct NestedManifest<'a> {
        schema_identity: SchemaIdentity,
        owners: Vec<NestedOwner<'a>>,
    }
    #[derive(Serialize)]
    struct Envelope<'a> {
        schema: &'a SchemaIr,
        extensions: Extensions<'a>,
    }
    #[derive(Serialize)]
    struct EnumValuesManifest<'a> {
        schema_identity: SchemaIdentity,
        enums: Vec<EnumValueRecord<'a>>,
    }
    #[derive(Serialize)]
    struct EnumValueRecord<'a> {
        path: &'a str,
        family: &'static str,
        storage: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        class_kind: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary: Option<&'static str>,
        members: Vec<EnumValueMember<'a>>,
    }
    #[derive(Serialize)]
    struct EnumValueMember<'a> {
        name: &'a str,
        value: WireEnumValue<'a>,
        alias_of: Option<&'a str>,
    }
    struct WireEnumValue<'a>(&'a crate::enum_metadata::EnumValue);
    impl Serialize for WireEnumValue<'_> {
        fn serialize<S: serde::Serializer>(
            &self,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            use crate::enum_metadata::EnumValue;
            match self.0 {
                EnumValue::Integer {
                    negative: false,
                    magnitude,
                } => serializer.serialize_str(&magnitude.to_string()),
                EnumValue::Integer {
                    negative: true,
                    magnitude,
                } => serializer.serialize_str(&format!("-{magnitude}")),
                EnumValue::String(value) => serializer.serialize_str(value),
            }
        }
    }
    impl<'a> EnumValueRecord<'a> {
        fn from_entry(entry: &'a crate::enum_metadata::EnumValueEntry) -> Self {
            use crate::enum_metadata::{EnumFamily, EnumStorage, FlagBoundary, FlagClassKind};
            let (family, class_kind, boundary) = match &entry.family {
                EnumFamily::FlagBits {
                    class_kind,
                    boundary,
                } => (
                    "flag_bits",
                    Some(match class_kind {
                        FlagClassKind::Flag => "Flag",
                        FlagClassKind::IntFlag => "IntFlag",
                    }),
                    Some(match boundary {
                        FlagBoundary::Legacy => "legacy",
                        FlagBoundary::Strict => "strict",
                        FlagBoundary::Conform => "conform",
                        FlagBoundary::Eject => "eject",
                        FlagBoundary::Keep => "keep",
                    }),
                ),
                EnumFamily::OpenInteger => ("open_integer", None, None),
                EnumFamily::OpenString => ("open_string", None, None),
            };
            Self {
                path: &entry.path,
                family,
                storage: match entry.storage {
                    EnumStorage::U64 => "u64",
                    EnumStorage::I64 => "i64",
                    EnumStorage::String => "string",
                },
                class_kind,
                boundary,
                members: entry
                    .members
                    .iter()
                    .map(|member| EnumValueMember {
                        name: &member.name,
                        value: WireEnumValue(&member.value),
                        alias_of: member.alias_of.as_deref(),
                    })
                    .collect(),
            }
        }
    }
    let overload_groups = projection.overloads.as_ref().map(|groups| {
        groups
            .iter()
            .map(|group| OverloadGroup {
                path: &group.path,
                kind: &group.kind,
                signatures: group
                    .signatures
                    .iter()
                    .map(|signature| OverloadSignature {
                        parameters: signature
                            .parameters
                            .iter()
                            .map(|parameter| OverloadParameter {
                                name: &parameter.name,
                                kind: match parameter.kind {
                                    crate::schema::ParameterKindIr::PositionalOnly => {
                                        "positional_only"
                                    }
                                    crate::schema::ParameterKindIr::PositionalOrKeyword => {
                                        "positional_or_keyword"
                                    }
                                    crate::schema::ParameterKindIr::VarPositional => {
                                        "var_positional"
                                    }
                                    crate::schema::ParameterKindIr::KeywordOnly => "keyword_only",
                                    crate::schema::ParameterKindIr::VarKeyword => "var_keyword",
                                },
                                annotation: &parameter.annotation,
                                has_default: parameter.has_default,
                            })
                            .collect(),
                        return_type: &signature.return_type,
                    })
                    .collect(),
            })
            .collect::<Vec<_>>()
    });
    let async_metadata = projection
        .async_callables
        .as_ref()
        .map(|callables| AsyncManifest {
            schema: manifest.schema.clone(),
            callables: callables
                .iter()
                .map(|callable| AsyncRecord {
                    path: &callable.path,
                    role: callable.role,
                    kind: "coroutine",
                    awaited_return: &callable.awaited_return,
                })
                .collect(),
        });
    let mut projected_enums = Vec::new();
    let mut pending = projection.schema.modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        projected_enums.extend(module.enums.iter());
        pending.extend(module.submodules.iter());
    }
    projected_enums.sort_by(|left, right| left.name.cmp(&right.name));
    let enum_value_records = projected_enums
        .iter()
        .filter_map(|ir| {
            enum_value_entries.get(&ir.name).filter(|entry| {
                entry.path == ir.name
                    && entry.support == crate::enum_metadata::MetadataSupport::Supported
                    && match &entry.family {
                        crate::enum_metadata::EnumFamily::FlagBits { .. } => {
                            ir.is_flag && !ir.is_open && !ir.string_backed && !ir.plain_mirror
                        }
                        crate::enum_metadata::EnumFamily::OpenInteger => {
                            ir.is_open && !ir.is_flag && !ir.string_backed && !ir.plain_mirror
                        }
                        crate::enum_metadata::EnumFamily::OpenString => {
                            ir.is_open && !ir.is_flag && ir.string_backed && !ir.plain_mirror
                        }
                    }
            })
        })
        .map(EnumValueRecord::from_entry)
        .collect::<Vec<_>>();
    let enum_values = (!enum_value_records.is_empty()).then(|| EnumValuesManifest {
        schema_identity: manifest.schema.clone(),
        enums: enum_value_records,
    });
    let envelope = Envelope {
        schema: &projection.schema,
        extensions: Extensions {
            capture: &manifest,
            overloads: overload_groups.as_deref().map(|groups| OverloadManifest {
                schema_identity: manifest.schema.clone(),
                groups,
            }),
            asynchronous: async_metadata,
            enum_values,
            nested_classes: projection
                .nested_owners
                .as_ref()
                .map(|owners| NestedManifest {
                    schema_identity: manifest.schema.clone(),
                    owners: owners
                        .iter()
                        .map(|(class_path, owner_class_path)| NestedOwner {
                            class_path,
                            owner_class_path,
                        })
                        .collect(),
                }),
        },
    };
    let mut sink = Sink::new(true, options.max_bytes, budget);
    if let Err(inner) = sink.serialize(&envelope, true) {
        return Err(CaptureFailure {
            inner,
            assessment: Some(Box::new(manifest.assessment)),
        });
    }
    let raw_sha256 = format!("{:x}", sink.hash.finalize());
    let contents =
        String::from_utf8(sink.bytes.unwrap_or_default()).map_err(|error| CaptureFailure {
            inner: FailureData::Engine(PyBindgenError::CodegenError(format!(
                "invalid capture UTF-8: {error}"
            ))),
            assessment: Some(Box::new(manifest.assessment.clone())),
        })?;
    checkpoint(budget).map_err(|error| CaptureFailure {
        inner: FailureData::Engine(error),
        assessment: Some(Box::new(manifest.assessment.clone())),
    })?;
    Ok(CaptureOutput {
        schema: projection.schema,
        manifest,
        artifact: TextArtifact::new(contents),
        raw_sha256,
    })
}
