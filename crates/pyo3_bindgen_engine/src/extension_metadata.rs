//! Bounded interpretation of metadata carried beside external `SchemaIr`.
//!
//! This module deliberately does not retain transport bytes. The CLI remains responsible
//! for accepted transport snapshots and warning policy.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Write},
    slice,
};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

use crate::{PyBindgenError, PyBindgenResult, SchemaIr};

const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_MODULE_DEPTH: usize = 256;

/// Parsed external-IR family metadata, without retaining the caller's JSON buffer.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct ExternalIrMetadata {
    association: SchemaAssociation,
    overloads: MetadataState<OverloadFacts>,
    asynchronous: MetadataState<crate::async_metadata::AsyncMetadata>,
    enum_values: MetadataState<crate::enum_metadata::EnumMetadata>,
    nested_classes: MetadataState<crate::nested_metadata::NestedOwnerValidation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SchemaAssociation {
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone)]
enum MetadataState<T> {
    Absent,
    Recognized(T),
    Invalid,
    SchemaMismatch,
}

#[derive(Debug, Clone)]
pub(crate) struct OverloadFacts {
    pub(crate) universal: Option<crate::overload::OverloadMetadata>,
    pub(crate) stub: Option<crate::overload::OverloadMetadata>,
}

/// Stable names callers may select when deriving a metadata identity.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MetadataFamily {
    Overloads,
    Async,
    EnumValues,
    NestedClasses,
}

/// Family state exposed without exposing parser or wire implementation details.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataStatus {
    Absent,
    Recognized,
    Invalid,
    SchemaMismatch,
}

impl ExternalIrMetadata {
    /// Interpret a JSON object containing extension names and values.
    pub fn from_extensions_json(schema: &SchemaIr, input: &[u8]) -> PyBindgenResult<Self> {
        Self::from_json(schema, input, JsonInput::Extensions)
    }

    /// Interpret `extensions` from an already accepted external-IR envelope.
    pub fn from_envelope_json(schema: &SchemaIr, input: &[u8]) -> PyBindgenResult<Self> {
        Self::from_json(schema, input, JsonInput::Envelope)
    }

    /// Return the family status without exposing retained parser models.
    #[must_use]
    pub fn status(&self, family: MetadataFamily) -> MetadataStatus {
        match family {
            MetadataFamily::Overloads => state_status(&self.overloads),
            MetadataFamily::Async => state_status(&self.asynchronous),
            MetadataFamily::EnumValues => state_status(&self.enum_values),
            MetadataFamily::NestedClasses => state_status(&self.nested_classes),
        }
    }

    pub(crate) fn overload_facts(&self) -> Option<&OverloadFacts> {
        recognized(&self.overloads)
    }

    pub(crate) fn async_facts(&self) -> Option<&crate::async_metadata::AsyncMetadata> {
        recognized(&self.asynchronous)
    }

    pub(crate) fn enum_facts(&self) -> Option<&crate::enum_metadata::EnumMetadata> {
        recognized(&self.enum_values)
    }

    /// Check whether these facts still describe the terminal registered schema.
    pub(crate) fn matches_schema(&self, schema: &SchemaIr) -> bool {
        schema_association(schema).is_ok_and(|association| association == self.association)
    }

    /// Count retained model records with overflow-safe accounting.
    pub(crate) fn model_nodes(&self) -> Option<usize> {
        let mut total = 0usize;
        add_nodes(&mut total, overload_state_nodes(&self.overloads)?)?;
        add_nodes(
            &mut total,
            recognized_nodes(&self.asynchronous, |value| value.model_nodes()),
        )?;
        add_nodes(
            &mut total,
            recognized_nodes(&self.enum_values, |value| value.model_nodes()),
        )?;
        add_nodes(
            &mut total,
            recognized_nodes(&self.nested_classes, |value| value.model_nodes),
        )?;
        Some(total)
    }

    pub(crate) fn overload_recursion_depth(&self) -> Option<usize> {
        let MetadataState::Recognized(facts) = &self.overloads else {
            return Some(0);
        };
        let stub = facts.stub.as_ref().map_or(
            Some(0),
            crate::overload::OverloadMetadata::max_recursion_depth,
        )?;
        let universal = facts.universal.as_ref().map_or(
            Some(0),
            crate::overload::OverloadMetadata::max_recursion_depth,
        )?;
        Some(stub.max(universal))
    }

    fn from_json(schema: &SchemaIr, input: &[u8], kind: JsonInput) -> PyBindgenResult<Self> {
        let (extensions, duplicate_root_extensions) = match kind {
            JsonInput::Extensions => {
                check_input_bound(input.len())?;
                let object = RawObject::parse(input)?;
                (Some(object), false)
            }
            JsonInput::Envelope => {
                let root = BorrowedRawObject::parse(input)?;
                let object = if let Some(raw) = root.extensions {
                    let bytes = raw.get().as_bytes();
                    check_input_bound(bytes.len())?;
                    Some(RawObject::parse(bytes)?)
                } else {
                    None
                };
                (object, root.duplicate_extensions)
            }
        };
        let association = schema_association(schema)?;
        let Some(extensions) = extensions else {
            return Ok(Self {
                association,
                overloads: MetadataState::Absent,
                asynchronous: MetadataState::Absent,
                enum_values: MetadataState::Absent,
                nested_classes: MetadataState::Absent,
            });
        };
        let raw = |key: &str| {
            extensions
                .fields
                .get(key)
                .map(|value| value.get().as_bytes())
        };
        let duplicate = |key: &str| extensions.duplicates.contains(key);

        let all_invalid = duplicate_root_extensions;
        let overloads =
            if all_invalid || duplicate("pyo3_bindgen.stub") || duplicate("pyo3_bindgen.overloads")
            {
                MetadataState::Invalid
            } else {
                parse_overloads(
                    raw("pyo3_bindgen.stub"),
                    raw("pyo3_bindgen.overloads"),
                    schema,
                )
            };
        let asynchronous = if all_invalid || duplicate("pyo3_bindgen.async") {
            MetadataState::Invalid
        } else {
            parse_async(raw("pyo3_bindgen.async"), schema)
        };
        let enum_values = if all_invalid || duplicate("pyo3_bindgen.enum_values") {
            MetadataState::Invalid
        } else {
            parse_enum_values(raw("pyo3_bindgen.enum_values"), schema)
        };
        let nested_classes = if all_invalid || duplicate("pyo3_bindgen.nested_classes") {
            MetadataState::Invalid
        } else {
            parse_nested(raw("pyo3_bindgen.nested_classes"), schema)
        };
        Ok(Self {
            association,
            overloads,
            asynchronous,
            enum_values,
            nested_classes,
        })
    }
}

#[derive(Clone, Copy)]
enum JsonInput {
    Extensions,
    Envelope,
}

fn state_status<T>(state: &MetadataState<T>) -> MetadataStatus {
    match state {
        MetadataState::Absent => MetadataStatus::Absent,
        MetadataState::Recognized(_) => MetadataStatus::Recognized,
        MetadataState::Invalid => MetadataStatus::Invalid,
        MetadataState::SchemaMismatch => MetadataStatus::SchemaMismatch,
    }
}

fn recognized<T>(state: &MetadataState<T>) -> Option<&T> {
    match state {
        MetadataState::Recognized(value) => Some(value),
        _ => None,
    }
}

fn parse_async(
    raw: Option<&[u8]>,
    schema: &SchemaIr,
) -> MetadataState<crate::async_metadata::AsyncMetadata> {
    let Some(raw) = raw else {
        return MetadataState::Absent;
    };
    match crate::async_metadata::parse_extension(raw, schema) {
        Ok(metadata) => MetadataState::Recognized(metadata),
        Err(crate::async_metadata::AsyncMetadataError::SchemaMismatch) => {
            MetadataState::SchemaMismatch
        }
        Err(_) => MetadataState::Invalid,
    }
}

fn parse_enum_values(
    raw: Option<&[u8]>,
    schema: &SchemaIr,
) -> MetadataState<crate::enum_metadata::EnumMetadata> {
    let Some(raw) = raw else {
        return MetadataState::Absent;
    };
    match crate::enum_metadata::parse(raw, schema) {
        Ok(metadata) => MetadataState::Recognized(metadata),
        Err(crate::enum_metadata::EnumMetadataError::SchemaMismatch) => {
            MetadataState::SchemaMismatch
        }
        Err(_) => MetadataState::Invalid,
    }
}

fn parse_nested(
    raw: Option<&[u8]>,
    schema: &SchemaIr,
) -> MetadataState<crate::nested_metadata::NestedOwnerValidation> {
    let Some(raw) = raw else {
        return MetadataState::Absent;
    };
    match crate::nested_metadata::parse_extension(raw, schema) {
        Ok(metadata) => MetadataState::Recognized(metadata),
        Err(crate::nested_metadata::NestedMetadataError::SchemaMismatch) => {
            MetadataState::SchemaMismatch
        }
        Err(_) => MetadataState::Invalid,
    }
}

fn parse_overloads(
    stub: Option<&[u8]>,
    universal: Option<&[u8]>,
    schema: &SchemaIr,
) -> MetadataState<OverloadFacts> {
    let stub = stub.map(|raw| parse_stub_overloads(raw, schema));
    let universal = universal.map(|raw| parse_universal_overloads(raw, schema));
    for state in [stub.as_ref(), universal.as_ref()].into_iter().flatten() {
        if matches!(
            state,
            MetadataState::Invalid | MetadataState::SchemaMismatch
        ) {
            return match state {
                MetadataState::Invalid => MetadataState::Invalid,
                MetadataState::SchemaMismatch => MetadataState::SchemaMismatch,
                _ => unreachable!(),
            };
        }
    }
    let stub = match stub {
        Some(MetadataState::Recognized(value)) => Some(value),
        _ => None,
    };
    let universal = match universal {
        Some(MetadataState::Recognized(value)) => Some(value),
        _ => None,
    };
    if stub.is_none() && universal.is_none() {
        return MetadataState::Absent;
    }
    if let (Some(stub), Some(universal)) = (&stub, &universal) {
        if !overload_groups_agree(stub, universal) || stub.union(universal).is_err() {
            return MetadataState::Invalid;
        }
    }
    MetadataState::Recognized(OverloadFacts { universal, stub })
}

fn parse_universal_overloads(
    raw: &[u8],
    schema: &SchemaIr,
) -> MetadataState<crate::overload::OverloadMetadata> {
    let raw = match std::str::from_utf8(raw) {
        Ok(value) => value,
        Err(_) => return MetadataState::Invalid,
    };
    match crate::overload::OverloadMetadata::parse_associated_manifest(raw, schema) {
        Ok(metadata) => MetadataState::Recognized(metadata),
        Err(crate::overload::OverloadError::SchemaMismatch) => MetadataState::SchemaMismatch,
        Err(_) => MetadataState::Invalid,
    }
}

fn parse_stub_overloads(
    raw: &[u8],
    schema: &SchemaIr,
) -> MetadataState<crate::overload::OverloadMetadata> {
    match crate::stub_manifest::read_stub_manifest(raw, schema) {
        Ok(facts) => MetadataState::Recognized(facts.overloads),
        Err(crate::stub_manifest::StubManifestError::SchemaMismatch) => {
            MetadataState::SchemaMismatch
        }
        Err(
            crate::stub_manifest::StubManifestError::Invalid
            | crate::stub_manifest::StubManifestError::SchemaTooDeep,
        ) => MetadataState::Invalid,
    }
}

fn overload_groups_agree(
    stub: &crate::overload::OverloadMetadata,
    universal: &crate::overload::OverloadMetadata,
) -> bool {
    let universal_groups: BTreeMap<_, _> = universal
        .groups()
        .iter()
        .map(|group| (group.path.as_str(), group))
        .collect();
    stub.groups().iter().all(|group| {
        universal_groups
            .get(group.path.as_str())
            .is_none_or(|other| group.signatures == other.signatures && group.kind == other.kind)
    })
}

fn schema_association(schema: &SchemaIr) -> PyBindgenResult<SchemaAssociation> {
    check_schema_graph(schema)?;
    let mut sink = SchemaIdentitySink {
        hash: Sha256::new(),
        bytes: 0,
    };
    serde_json::to_writer(&mut sink, schema)
        .map_err(|error| input_error(format!("cannot serialize associated SchemaIr: {error}")))?;
    Ok(SchemaAssociation {
        bytes: sink.bytes,
        sha256: format!("{:x}", sink.hash.finalize()),
    })
}

fn check_schema_graph(schema: &SchemaIr) -> PyBindgenResult<()> {
    let mut pending: Vec<(slice::Iter<'_, crate::ModuleIr>, usize)> =
        vec![(schema.modules.iter(), 0)];
    while let Some((modules, depth)) = pending.last_mut() {
        let Some(module) = modules.next() else {
            pending.pop();
            continue;
        };
        if *depth > MAX_MODULE_DEPTH {
            return Err(input_error(
                "SchemaIr exceeds the 256-level module nesting limit",
            ));
        }
        if !module.submodules.is_empty() {
            let child_depth = depth
                .checked_add(1)
                .ok_or_else(|| input_error("SchemaIr module depth overflow"))?;
            if child_depth > MAX_MODULE_DEPTH {
                return Err(input_error(
                    "SchemaIr exceeds the 256-level module nesting limit",
                ));
            }
            pending.push((module.submodules.iter(), child_depth));
        }
    }
    Ok(())
}

struct SchemaIdentitySink {
    hash: Sha256,
    bytes: u64,
}

impl Write for SchemaIdentitySink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = u64::try_from(bytes.len())
            .map_err(|_| io::Error::other("SchemaIr byte count overflow"))?;
        self.bytes = self
            .bytes
            .checked_add(count)
            .ok_or_else(|| io::Error::other("SchemaIr byte count overflow"))?;
        self.hash.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn input_error(message: impl Into<String>) -> PyBindgenError {
    PyBindgenError::CodegenError(message.into())
}

fn check_input_bound(length: usize) -> PyBindgenResult<()> {
    if length > MAX_INPUT_BYTES {
        Err(input_error(
            "external metadata exceeds the 64 MiB input limit",
        ))
    } else {
        Ok(())
    }
}

fn add_nodes(total: &mut usize, count: usize) -> Option<()> {
    *total = total.checked_add(count)?;
    Some(())
}

fn recognized_nodes<T>(state: &MetadataState<T>, count: impl FnOnce(&T) -> usize) -> usize {
    match state {
        MetadataState::Recognized(value) => count(value),
        _ => 0,
    }
}

fn overload_state_nodes(state: &MetadataState<OverloadFacts>) -> Option<usize> {
    let MetadataState::Recognized(facts) = state else {
        return Some(0);
    };
    let stub = facts
        .stub
        .as_ref()
        .map_or(Some(0), crate::overload::OverloadMetadata::model_nodes)?;
    let universal = facts
        .universal
        .as_ref()
        .map_or(Some(0), crate::overload::OverloadMetadata::model_nodes)?;
    stub.checked_add(universal)
}

#[derive(Debug)]
struct RawObject {
    fields: BTreeMap<String, Box<RawValue>>,
    duplicates: BTreeSet<String>,
}

struct BorrowedRawObject<'a> {
    extensions: Option<&'a RawValue>,
    duplicate_extensions: bool,
}

impl<'a> BorrowedRawObject<'a> {
    fn parse(raw: &'a [u8]) -> PyBindgenResult<Self> {
        serde_json::from_slice(raw)
            .map_err(|error| input_error(format!("invalid external-IR envelope JSON: {error}")))
    }
}

impl<'de> Deserialize<'de> for BorrowedRawObject<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BorrowedRawObjectVisitor;

        impl<'de> Visitor<'de> for BorrowedRawObjectVisitor {
            type Value = BorrowedRawObject<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an external-IR envelope object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut extensions = None;
                let mut duplicate_extensions = false;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "extensions" {
                        let value = map.next_value::<&'de RawValue>()?;
                        if extensions.replace(value).is_some() {
                            duplicate_extensions = true;
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(BorrowedRawObject {
                    extensions,
                    duplicate_extensions,
                })
            }
        }

        deserializer.deserialize_map(BorrowedRawObjectVisitor)
    }
}

impl RawObject {
    fn parse(raw: &[u8]) -> PyBindgenResult<Self> {
        serde_json::from_slice(raw)
            .map_err(|error| input_error(format!("invalid external metadata JSON object: {error}")))
    }
}

impl<'de> Deserialize<'de> for RawObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RawObjectVisitor;
        impl<'de> Visitor<'de> for RawObjectVisitor {
            type Value = RawObject;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                let mut duplicates = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if fields.insert(key.clone(), value).is_some() {
                        duplicates.insert(key);
                    }
                }
                Ok(RawObject { fields, duplicates })
            }
        }
        deserializer.deserialize_map(RawObjectVisitor)
    }
}

#[cfg(test)]
mod aggregate_boundary_tests {
    use super::*;
    use crate::{ClassIr, ModuleIr};

    fn empty_module(name: String) -> ModuleIr {
        ModuleIr {
            name,
            docstring: None,
            is_package: true,
            classes: Vec::new(),
            enums: Vec::new(),
            functions: Vec::new(),
            properties: Vec::new(),
            submodules: Vec::new(),
            prelude: Vec::new(),
            imports: Vec::new(),
            type_vars: Vec::new(),
        }
    }

    fn module_chain(depth: usize) -> SchemaIr {
        let mut root = empty_module("pkg".into());
        let mut current = &mut root;
        for index in 0..depth {
            let name = format!("{}.m{index}", current.name);
            current.submodules.push(empty_module(name));
            current = current.submodules.last_mut().unwrap();
        }
        SchemaIr {
            modules: vec![root],
        }
    }

    #[test]
    fn envelope_without_extensions_is_associated_with_absent_families() {
        let schema = SchemaIr {
            modules: vec![empty_module("pkg".into())],
        };
        let envelope = serde_json::json!({"schema": &schema});
        let metadata = ExternalIrMetadata::from_envelope_json(
            &schema,
            &serde_json::to_vec(&envelope).unwrap(),
        )
        .unwrap();
        for family in [
            MetadataFamily::Overloads,
            MetadataFamily::Async,
            MetadataFamily::EnumValues,
            MetadataFamily::NestedClasses,
        ] {
            assert_eq!(metadata.status(family), MetadataStatus::Absent);
        }
        assert!(metadata.matches_schema(&schema));
    }

    #[test]
    fn accepted_envelope_skips_large_schema_and_caps_only_extensions() {
        let schema = SchemaIr {
            modules: vec![empty_module("pkg".into())],
        };
        let mut direct_extensions = vec![b' '; MAX_INPUT_BYTES + 1];
        assert!(ExternalIrMetadata::from_extensions_json(&schema, &direct_extensions).is_err());
        direct_extensions.clear();

        for include_extensions in [false, true] {
            let mut envelope =
                br#"{"schema":{"modules":[{"name":"pkg","is_package":true,"docstring":""#.to_vec();
            envelope.resize(envelope.len() + MAX_INPUT_BYTES + 1, b'x');
            if include_extensions {
                envelope.extend_from_slice(b"\"}]},\"extensions\":{}}");
            } else {
                envelope.extend_from_slice(b"\"}]}}");
            }
            assert!(envelope.len() > MAX_INPUT_BYTES);
            let metadata = ExternalIrMetadata::from_envelope_json(&schema, &envelope).unwrap();
            for family in [
                MetadataFamily::Overloads,
                MetadataFamily::Async,
                MetadataFamily::EnumValues,
                MetadataFamily::NestedClasses,
            ] {
                assert_eq!(metadata.status(family), MetadataStatus::Absent);
            }
        }

        let mut oversized_extensions = br#"{"schema":{},"extensions":{"padding":""#.to_vec();
        oversized_extensions.resize(oversized_extensions.len() + MAX_INPUT_BYTES + 1, b'x');
        oversized_extensions.extend_from_slice(b"\"}}");
        assert!(ExternalIrMetadata::from_envelope_json(&schema, &oversized_extensions).is_err());
    }

    #[test]
    fn borrowed_envelope_still_detects_duplicate_and_escaped_extensions_keys() {
        let schema = SchemaIr {
            modules: vec![empty_module("pkg".into())],
        };
        let duplicate_container = ExternalIrMetadata::from_envelope_json(
            &schema,
            br#"{"extensions":{},"extensions":{}}"#,
        )
        .unwrap();
        assert_eq!(
            duplicate_container.status(MetadataFamily::Async),
            MetadataStatus::Invalid
        );

        let duplicate_extension = ExternalIrMetadata::from_envelope_json(
            &schema,
            br#"{"extensions":{"pyo3_bindgen.async":{},"pyo3_bindgen.\u0061sync":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            duplicate_extension.status(MetadataFamily::Async),
            MetadataStatus::Invalid
        );
    }

    #[test]
    fn aggregate_depth_matches_leaf_boundary_and_flat_graphs_have_no_extra_node_cap() {
        let boundary = module_chain(MAX_MODULE_DEPTH);
        assert!(ExternalIrMetadata::from_extensions_json(&boundary, b"{}").is_ok());
        assert!(crate::nested_metadata::derive_owner_map(&boundary).is_ok());

        let too_deep = module_chain(MAX_MODULE_DEPTH + 1);
        assert!(ExternalIrMetadata::from_extensions_json(&too_deep, b"{}").is_err());
        assert!(crate::nested_metadata::derive_owner_map(&too_deep).is_err());

        let mut flat = SchemaIr {
            modules: vec![empty_module("pkg".into())],
        };
        flat.modules[0].classes = (0..100_001)
            .map(|index| ClassIr {
                name: format!("pkg.C{index}"),
                base_classes: Vec::new(),
                docstring: None,
                methods: Vec::new(),
                properties: Vec::new(),
            })
            .collect();
        assert!(ExternalIrMetadata::from_extensions_json(&flat, b"{}").is_ok());
    }
}
