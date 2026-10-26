//! Bounded correlated overload facts shared by live inspection, stubs, capture, and emission.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::schema::{
    ClassIr, FunctionKindIr, MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, SchemaIr,
};

const MAX_BYTES: usize = crate::stub_manifest::MAX_BYTES;
pub(crate) const MAX_GROUPS: usize = 1_024;
pub(crate) const MAX_SIGNATURES_PER_GROUP: usize = 64;
pub(crate) const MAX_SIGNATURES_TOTAL: usize = 4_096;
const MAX_PARAMETERS: usize = 256;
const MAX_NAME_BYTES: usize = 256;
pub(crate) const MAX_PATH_BYTES: usize = 4_096;
const MAX_ANNOTATION_BYTES: usize = 4_096;
const MAX_JSON_DEPTH: usize = 64;
const MAX_MODULE_DEPTH: usize = 256;

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum OverloadError {
    #[error("overload metadata exceeds the {MAX_BYTES}-byte input limit")]
    InputTooLarge,
    #[error("overload metadata JSON is invalid: {0}")]
    Json(String),
    #[error("overload metadata must be a JSON array")]
    NotArray,
    #[error("overload metadata exceeds a structural limit: {0}")]
    Limit(&'static str),
    #[error("overload metadata has invalid group at index {0}: {1}")]
    InvalidGroup(usize, String),
    #[error("overload sources disagree for callable {0}")]
    ConflictingSources(String),
    #[error("overload metadata does not match SchemaIr: {0}")]
    Schema(String),
    #[error("overload metadata schema identity does not match SchemaIr")]
    SchemaMismatch,
    #[error("SchemaIr exceeds the {MAX_MODULE_DEPTH}-level explicit module nesting limit")]
    SchemaTooDeep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OverloadMetadata {
    groups: Vec<OverloadGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OverloadGroup {
    pub(crate) path: String,
    pub(crate) kind: FunctionKindIr,
    pub(crate) signatures: Vec<OverloadSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct OverloadSignature {
    pub(crate) parameters: Vec<ParameterIr>,
    pub(crate) return_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedOverloadGroup {
    pub(crate) path: String,
    pub(crate) owner: CallableOwner,
    pub(crate) kind: Option<FunctionKindIr>,
    pub(crate) signatures: Vec<OverloadSignature>,
    /// Live declarations may emit from retained parsed signatures but fail the portable
    /// overload wire contract when an annotation was a non-text runtime object.
    pub(crate) capture_representable: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OverloadEmissionMap {
    pub(crate) groups: Vec<OverloadEmissionGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverloadEmissionGroup {
    pub(crate) path: String,
    pub(crate) owner: CallableOwner,
    pub(crate) kind: FunctionKindIr,
    pub(crate) signatures: Vec<OverloadEmissionSignature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverloadEmissionSignature {
    pub(crate) ordinal: usize,
    pub(crate) source: Option<OverloadSignature>,
    pub(crate) function: crate::syntax::Function,
    pub(crate) observations: crate::annotation::CallableObservations,
}

pub(crate) fn allocate_overload_name(
    function: &crate::syntax::Function,
    ordinal: usize,
    names: &mut crate::syntax::naming::NameAllocator,
) -> syn::Ident {
    allocate_overload_name_for_python_name(function.name.name(), ordinal, names)
}

fn allocate_overload_name_for_python_name(
    function_name: &crate::syntax::Ident,
    ordinal: usize,
    names: &mut crate::syntax::naming::NameAllocator,
) -> syn::Ident {
    // The suffix makes a keyword base valid, so a raw `r#` escape is dropped.
    let base_name = crate::syntax::naming::rust_ident(
        function_name,
        crate::syntax::naming::SymbolKind::Function,
    )
    .map_or_else(
        || {
            format!(
                "f_{}",
                function_name
                    .as_py()
                    .replace(|character: char| !character.is_ascii_alphanumeric(), "_")
            )
        },
        |ident| syn::ext::IdentExt::unraw(&ident).to_string(),
    );
    names.allocate(&format!("{base_name}_overload_{ordinal}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallableOwner {
    Module(String),
    Class(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireGroup {
    path: String,
    kind: serde_json::Value,
    signatures: Vec<WireSignature>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireSignature {
    parameters: Vec<WireParameter>,
    return_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssociatedManifest {
    schema_identity: AssociatedSchemaIdentity,
    groups: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssociatedSchemaIdentity {
    algorithm: String,
    sha256: String,
    bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireParameter {
    name: String,
    kind: WireParameterKind,
    annotation: String,
    has_default: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Clone, Copy)]
enum WireParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    VarPositional,
    KeywordOnly,
    VarKeyword,
}

impl From<WireParameter> for ParameterIr {
    fn from(parameter: WireParameter) -> Self {
        Self {
            name: parameter.name,
            kind: match parameter.kind {
                WireParameterKind::PositionalOnly => ParameterKindIr::PositionalOnly,
                WireParameterKind::PositionalOrKeyword => ParameterKindIr::PositionalOrKeyword,
                WireParameterKind::VarPositional => ParameterKindIr::VarPositional,
                WireParameterKind::KeywordOnly => ParameterKindIr::KeywordOnly,
                WireParameterKind::VarKeyword => ParameterKindIr::VarKeyword,
            },
            annotation: parameter.annotation,
            has_default: parameter.has_default,
        }
    }
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool(bool),
    Number(u64),
    String(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

struct JsonSeed<'a> {
    depth: usize,
    groups_depth: usize,
    string_limit: usize,
    signatures: &'a Cell<usize>,
}

impl<'a> JsonSeed<'a> {
    fn new(groups_depth: usize, signatures: &'a Cell<usize>) -> Self {
        Self {
            depth: 0,
            groups_depth,
            string_limit: MAX_ANNOTATION_BYTES,
            signatures,
        }
    }
}

impl<'de> DeserializeSeed<'de> for JsonSeed<'_> {
    type Value = Json;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Json, D::Error> {
        struct JsonVisitor<'a>(JsonSeed<'a>);
        impl<'de> Visitor<'de> for JsonVisitor<'_> {
            type Value = Json;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bounded overload JSON")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Json, E> {
                Ok(Json::Bool(value))
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Json, E> {
                Ok(Json::Number(value))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Json, E> {
                u64::try_from(value)
                    .map(Json::Number)
                    .map_err(|_| E::custom("negative integer"))
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Json, E> {
                Err(E::custom("floating number"))
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Json, E> {
                if value.len() > self.0.string_limit {
                    return Err(E::custom("overlong overload string"));
                }
                Ok(Json::String(value.to_owned()))
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Json, E> {
                if value.len() > self.0.string_limit {
                    return Err(E::custom("overlong overload string"));
                }
                Ok(Json::String(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let maximum = array_limit(self.0.depth, self.0.groups_depth)
                    .ok_or_else(|| serde::de::Error::custom("array at invalid overload depth"))?;
                let mut values = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(maximum));
                while let Some(value) = seq.next_element_seed(JsonSeed {
                    depth: self.0.depth + 1,
                    groups_depth: self.0.groups_depth,
                    string_limit: MAX_ANNOTATION_BYTES,
                    signatures: self.0.signatures,
                })? {
                    if values.len() == maximum {
                        return Err(serde::de::Error::custom("overload array limit"));
                    }
                    if self.0.depth == self.0.groups_depth + 2 {
                        let total =
                            self.0.signatures.get().checked_add(1).ok_or_else(|| {
                                serde::de::Error::custom("signature count overflow")
                            })?;
                        if total > MAX_SIGNATURES_TOTAL {
                            return Err(serde::de::Error::custom("total signature limit"));
                        }
                        self.0.signatures.set(total);
                    }
                    values.push(value);
                }
                Ok(Json::Array(values))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut values = BTreeMap::new();
                while let Some(key) = map.next_key_seed(JsonKeySeed)? {
                    if key.len() > MAX_PATH_BYTES || values.len() == 16 {
                        return Err(serde::de::Error::custom("overload object field limit"));
                    }
                    let string_limit = if self.0.depth == self.0.groups_depth + 5 && key == "name" {
                        MAX_NAME_BYTES
                    } else {
                        MAX_ANNOTATION_BYTES
                    };
                    let value = map.next_value_seed(JsonSeed {
                        depth: self.0.depth + 1,
                        groups_depth: self.0.groups_depth,
                        string_limit,
                        signatures: self.0.signatures,
                    })?;
                    if values.insert(key.clone(), value).is_some() {
                        return Err(serde::de::Error::custom(format!("duplicate key {key:?}")));
                    }
                }
                Ok(Json::Object(values))
            }
        }
        if self.depth > MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("overload JSON depth limit"));
        }
        deserializer.deserialize_any(JsonVisitor(self))
    }
}

struct JsonKeySeed;

impl<'de> DeserializeSeed<'de> for JsonKeySeed {
    type Value = String;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        struct KeyVisitor;
        impl Visitor<'_> for KeyVisitor {
            type Value = String;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("bounded JSON object key")
            }
            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<String, E> {
                if value.len() > MAX_PATH_BYTES {
                    return Err(E::custom("overlong JSON object key"));
                }
                Ok(value.to_owned())
            }
            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<String, E> {
                if value.len() > MAX_PATH_BYTES {
                    return Err(E::custom("overlong JSON object key"));
                }
                Ok(value)
            }
        }
        deserializer.deserialize_string(KeyVisitor)
    }
}

fn array_limit(depth: usize, groups_depth: usize) -> Option<usize> {
    match depth.checked_sub(groups_depth)? {
        0 => Some(MAX_GROUPS),
        2 => Some(MAX_SIGNATURES_PER_GROUP),
        4 => Some(MAX_PARAMETERS),
        _ => None,
    }
}

impl Json {
    fn into_value(self) -> serde_json::Value {
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Bool(value) => serde_json::Value::Bool(value),
            Self::Number(value) => serde_json::Value::Number(value.into()),
            Self::String(value) => serde_json::Value::String(value),
            Self::Array(values) => {
                serde_json::Value::Array(values.into_iter().map(Self::into_value).collect())
            }
            Self::Object(values) => serde_json::Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| (key, value.into_value()))
                    .collect(),
            ),
        }
    }
}

impl OverloadMetadata {
    #[cfg(feature = "stubs")]
    pub(crate) fn resolve_stub_groups(
        schema: &SchemaIr,
        groups: &[crate::stub::StubOverload],
    ) -> Result<Vec<ResolvedOverloadGroup>, OverloadError> {
        let json = serde_json::to_string(groups)
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        Self::parse_json_array(&json)?.validate_against(schema)
    }

    #[cfg(feature = "stubs")]
    pub(crate) fn validate_stub_group(
        group: &crate::stub::StubOverload,
    ) -> Result<(), OverloadError> {
        if group.path().is_empty()
            || group.path().len() > MAX_PATH_BYTES
            || !valid_path(group.path())
        {
            return Err(OverloadError::Limit("callable path bytes"));
        }
        if !(2..=MAX_SIGNATURES_PER_GROUP).contains(&group.signatures().len()) {
            return Err(OverloadError::Limit("signatures per group"));
        }
        let signatures_with_indices = group.signatures().iter().enumerate();
        for (index, signature) in signatures_with_indices {
            if signature.parameters().len() > MAX_PARAMETERS {
                return Err(OverloadError::Limit("parameters per signature"));
            }
            // Stub lowering spells kinds with the same serde names as overload JSON.
            let parameters = signature
                .parameters()
                .iter()
                .map(|parameter| {
                    let kind = WireParameterKind::deserialize(
                        serde::de::IntoDeserializer::into_deserializer(parameter.kind()),
                    )
                    .map_err(|error: serde::de::value::Error| {
                        OverloadError::Json(error.to_string())
                    })?;
                    Ok((
                        parameter.name(),
                        kind,
                        parameter.annotation(),
                        parameter.has_default(),
                    ))
                })
                .collect::<Result<Vec<_>, OverloadError>>()?;
            validate_parameter_values(
                group.path(),
                index,
                signature.return_type().len(),
                signature.parameters().len(),
                parameters.into_iter(),
            )?;
        }
        Ok(())
    }

    /// Decode the overload array used by stub manifests.
    pub(crate) fn parse_json_array(input: &str) -> Result<Self, OverloadError> {
        if input.len() > MAX_BYTES {
            return Err(OverloadError::InputTooLarge);
        }

        let normalized = crate::raw_json_number::normalize_integral_numbers(input.as_bytes());
        let mut deserializer = serde_json::Deserializer::from_slice(&normalized);
        let signatures = Cell::new(0);
        let parsed = JsonSeed::new(0, &signatures)
            .deserialize(&mut deserializer)
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        deserializer
            .end()
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        let value = parsed.into_value();
        Self::parse_value(value)
    }

    fn parse_value(value: serde_json::Value) -> Result<Self, OverloadError> {
        let Some(raw_groups) = value.as_array() else {
            return Err(OverloadError::NotArray);
        };
        if raw_groups.len() > MAX_GROUPS {
            return Err(OverloadError::Limit("groups"));
        }
        let mut signatures_total = 0usize;
        let groups_with_indices = raw_groups.iter().enumerate();
        for (index, group) in groups_with_indices {
            let signatures = group
                .get("signatures")
                .and_then(serde_json::Value::as_array)
                .ok_or_else(|| {
                    OverloadError::InvalidGroup(index, "signatures must be an array".into())
                })?;
            if !(2..=MAX_SIGNATURES_PER_GROUP).contains(&signatures.len()) {
                return Err(OverloadError::Limit("signatures per group"));
            }
            signatures_total = signatures_total
                .checked_add(signatures.len())
                .ok_or(OverloadError::Limit("total signatures"))?;
            if signatures_total > MAX_SIGNATURES_TOTAL {
                return Err(OverloadError::Limit("total signatures"));
            }
            for signature in signatures {
                let parameters = signature
                    .get("parameters")
                    .and_then(serde_json::Value::as_array)
                    .ok_or_else(|| {
                        OverloadError::InvalidGroup(index, "parameters must be an array".into())
                    })?;
                if parameters.len() > MAX_PARAMETERS {
                    return Err(OverloadError::Limit("parameters per signature"));
                }
            }
        }

        let groups: Vec<WireGroup> = serde_json::from_value(value)
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        let mut parsed = Vec::with_capacity(groups.len());
        let mut previous_path: Option<String> = None;
        let groups_with_indices = groups.into_iter().enumerate();
        for (index, group) in groups_with_indices {
            let kind = parse_function_kind(&group.kind)?;
            if group.path.is_empty()
                || group.path.len() > MAX_PATH_BYTES
                || !valid_path(&group.path)
            {
                return Err(OverloadError::InvalidGroup(
                    index,
                    "path must be a bounded canonical dotted path".into(),
                ));
            }
            if previous_path
                .as_ref()
                .is_some_and(|path| path >= &group.path)
            {
                return Err(OverloadError::InvalidGroup(
                    index,
                    "paths must be unique and strictly ordered".into(),
                ));
            }
            previous_path = Some(group.path.clone());
            let mut signatures = Vec::with_capacity(group.signatures.len());
            let signatures_with_indices = group.signatures.into_iter().enumerate();
            for (signature_index, signature) in signatures_with_indices {
                validate_signature(&group.path, signature_index, &signature)?;
                signatures.push(OverloadSignature {
                    parameters: signature
                        .parameters
                        .into_iter()
                        .map(ParameterIr::from)
                        .collect(),
                    return_type: signature.return_type,
                });
            }
            parsed.push(OverloadGroup {
                path: group.path,
                kind,
                signatures,
            });
        }
        Ok(Self { groups: parsed })
    }

    /// Parse `extensions["pyo3_bindgen.overloads"]` and bind its digest to this schema.
    pub(crate) fn parse_associated_manifest(
        input: &str,
        schema: &SchemaIr,
    ) -> Result<Self, OverloadError> {
        if input.len() > MAX_BYTES {
            return Err(OverloadError::InputTooLarge);
        }
        let normalized = crate::raw_json_number::normalize_integral_numbers(input.as_bytes());
        let mut deserializer = serde_json::Deserializer::from_slice(&normalized);
        let signatures = Cell::new(0);
        let parsed = JsonSeed::new(1, &signatures)
            .deserialize(&mut deserializer)
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        deserializer
            .end()
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        validate_module_depth(schema)?;
        let manifest: AssociatedManifest = serde_json::from_value(parsed.into_value())
            .map_err(|error| OverloadError::Json(error.to_string()))?;
        if manifest.schema_identity.algorithm != "pyo3_bindgen.schema_ir.serde_json"
            || manifest.schema_identity.sha256.len() != 64
            || !manifest
                .schema_identity
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !schema_identity_matches(schema, &manifest.schema_identity)?
        {
            return Err(OverloadError::SchemaMismatch);
        }
        Self::parse_value(manifest.groups)
    }

    pub(crate) fn groups(&self) -> &[OverloadGroup] {
        &self.groups
    }

    pub(crate) fn union(&self, other: &Self) -> Result<Self, OverloadError> {
        let mut groups = BTreeMap::<String, OverloadGroup>::new();
        let combined_groups = self.groups.iter().chain(&other.groups);
        for group in combined_groups {
            match groups.entry(group.path.clone()) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let previous = entry.get_mut();
                    if previous.signatures != group.signatures || previous.kind != group.kind {
                        return Err(OverloadError::ConflictingSources(group.path.clone()));
                    }
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(group.clone());
                }
            }
        }
        if groups.len() > MAX_GROUPS {
            return Err(OverloadError::Limit("groups across extensions"));
        }
        let signatures = groups.values().try_fold(0usize, |total, group| {
            total.checked_add(group.signatures.len())
        });
        if signatures.is_none_or(|count| count > MAX_SIGNATURES_TOTAL) {
            return Err(OverloadError::Limit("total signatures across extensions"));
        }
        Ok(Self {
            groups: groups.into_values().collect(),
        })
    }

    pub(crate) fn model_nodes(&self) -> Option<usize> {
        group_resource_shape(
            self.groups
                .iter()
                .map(|group| (group.path.as_str(), group.signatures.as_slice())),
        )
        .map(|(nodes, _)| nodes)
    }

    pub(crate) fn max_recursion_depth(&self) -> Option<usize> {
        group_resource_shape(
            self.groups
                .iter()
                .map(|group| (group.path.as_str(), group.signatures.as_slice())),
        )
        .map(|(_, depth)| depth)
    }

    pub(crate) fn validate_against(
        &self,
        schema: &SchemaIr,
    ) -> Result<Vec<ResolvedOverloadGroup>, OverloadError> {
        let schema_index = SchemaIndex::new(schema)?;
        let mut resolved = Vec::with_capacity(self.groups.len());
        for group in &self.groups {
            let owner_path = group
                .path
                .rsplit_once('.')
                .map(|(owner, _)| owner)
                .ok_or_else(|| OverloadError::Schema(format!("{} has no owner", group.path)))?;
            let module_owner = schema_index.modules.contains_key(owner_path);
            let class_owner = schema_index.classes.contains_key(owner_path);
            let owner = match (module_owner, class_owner) {
                (true, false) => CallableOwner::Module(owner_path.to_owned()),
                (false, true) => CallableOwner::Class(owner_path.to_owned()),
                (false, false) => {
                    return Err(OverloadError::Schema(format!(
                        "{} has no module or class owner",
                        group.path
                    )));
                }
                (true, true) => {
                    return Err(OverloadError::Schema(format!(
                        "{} has ambiguous owner",
                        group.path
                    )));
                }
            };
            let kind = &group.kind;
            if schema_index.noncallables.contains(&group.path) {
                return Err(OverloadError::Schema(format!(
                    "{} conflicts with a non-callable SchemaIr definition",
                    group.path
                )));
            }
            match (&owner, kind) {
                (CallableOwner::Module(_), FunctionKindIr::Function | FunctionKindIr::Closure) => {}
                (CallableOwner::Class(_), FunctionKindIr::Method { method_type })
                    if *method_type != MethodKindIr::Unknown => {}
                _ => {
                    return Err(OverloadError::Schema(format!(
                        "{} kind does not match its owner",
                        group.path
                    )));
                }
            }
            if let Some(existing_kind) = schema_index.callables.get(&group.path) {
                if existing_kind != kind {
                    return Err(OverloadError::Schema(format!(
                        "{} overload kind conflicts with its SchemaIr callable",
                        group.path
                    )));
                }
            }
            validate_receivers(group, kind)?;
            resolved.push(ResolvedOverloadGroup {
                path: group.path.clone(),
                owner,
                kind: Some(kind.clone()),
                signatures: group.signatures.clone(),
                capture_representable: true,
            });
        }
        Ok(resolved)
    }
}

#[cfg(feature = "stubs")]
pub(crate) fn resolved_resource_shape(groups: &[ResolvedOverloadGroup]) -> Option<(usize, usize)> {
    group_resource_shape(
        groups
            .iter()
            .map(|group| (group.path.as_str(), group.signatures.as_slice())),
    )
}

fn group_resource_shape<'a>(
    groups: impl IntoIterator<Item = (&'a str, &'a [OverloadSignature])>,
) -> Option<(usize, usize)> {
    fn annotation_shape(annotation: &str) -> Option<(usize, usize)> {
        let mut nodes = 1usize;
        let mut depth = 1usize;
        let mut maximum = 1usize;
        for character in annotation.chars() {
            match character {
                '[' | '(' => {
                    nodes = nodes.checked_add(1)?;
                    depth = depth.checked_add(1)?;
                    maximum = maximum.max(depth);
                }
                ']' | ')' => depth = depth.saturating_sub(1).max(1),
                ',' | ';' => nodes = nodes.checked_add(1)?,
                '|' => nodes = nodes.checked_add(2)?,
                _ => {}
            }
        }
        Some((nodes, maximum))
    }

    let mut nodes = 0usize;
    let mut maximum_depth = 0usize;
    for (path, signatures) in groups {
        nodes = nodes.checked_add(1)?;
        let owner_depth = path
            .rsplit_once('.')?
            .0
            .matches('.')
            .count()
            .checked_add(1)?;
        for signature in signatures {
            nodes = nodes.checked_add(1)?;
            let (return_nodes, return_depth) = annotation_shape(&signature.return_type)?;
            nodes = nodes.checked_add(return_nodes)?;
            maximum_depth = maximum_depth.max(owner_depth.checked_add(return_depth)?);
            for parameter in &signature.parameters {
                nodes = nodes.checked_add(1)?;
                let (annotation_nodes, annotation_depth) = annotation_shape(&parameter.annotation)?;
                nodes = nodes.checked_add(annotation_nodes)?;
                maximum_depth = maximum_depth.max(owner_depth.checked_add(annotation_depth)?);
            }
        }
    }
    Some((nodes, maximum_depth))
}

pub(crate) fn lower_for_emission(
    cfg: &crate::Config,
    schema: &SchemaIr,
    resolved: &[ResolvedOverloadGroup],
    facts: &mut crate::annotation::AnnotationFacts,
) -> crate::Result<OverloadEmissionMap> {
    let schema_annotations = crate::syntax::module::IrSchemaAnnotations::new(&schema.modules);
    let mut modules = BTreeMap::new();
    let mut classes = BTreeMap::new();
    let mut pending = schema.modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        modules.insert(module.name.as_str(), module);
        for class in &module.classes {
            classes.insert(class.name.as_str(), (module, class));
        }
        pending.extend(module.submodules.iter());
    }

    let mut result = OverloadEmissionMap::default();
    for group in resolved {
        facts.record_selection_overload_group(group.clone());
        let Some(kind) = group.kind.clone() else {
            continue;
        };
        let (module, class_path) = match &group.owner {
            CallableOwner::Module(owner_path) => {
                let module = modules.get(owner_path.as_str()).copied().ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "overload owner module '{owner_path}' disappeared during lowering"
                    ))
                })?;
                (module, None)
            }
            CallableOwner::Class(owner_path) => {
                let (module, _) = classes.get(owner_path.as_str()).copied().ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "overload owner class '{owner_path}' disappeared during lowering"
                    ))
                })?;
                let class_path = crate::planning::Path::from_py(owner_path);
                (module, Some(class_path))
            }
        };
        let local_types = crate::syntax::Module::ir_annotation_types(module, &schema_annotations);
        let local_types = crate::syntax::IrAnnotationTypes::new(local_types);
        let method_kind = match &kind {
            FunctionKindIr::Method { method_type } => Some(*method_type),
            FunctionKindIr::Function | FunctionKindIr::Closure => None,
        };
        let mut signatures = Vec::with_capacity(group.signatures.len());
        let signatures_with_indices = group.signatures.iter().enumerate();
        for (index, signature) in signatures_with_indices {
            let function_ir = crate::schema::FunctionIr {
                name: group.path.clone(),
                kind: kind.clone(),
                docstring: None,
                params: signature.parameters.clone(),
                return_type: signature.return_type.clone(),
            };
            let mut signature_facts = crate::annotation::AnnotationFacts::default();
            signature_facts.set_typed_numpy_normalization(
                cfg!(feature = "numpy") && facts.typed_numpy_normalization(),
            );
            signature_facts.set_literal_union_normalization(facts.literal_union_normalization());
            let typ = crate::syntax::FunctionType::from_ir_kind(&kind, class_path.as_ref());
            let function = crate::syntax::Function::from_ir(
                cfg,
                &function_ir,
                typ,
                &mut Vec::new(),
                &local_types,
                &mut signature_facts,
            )?;
            let callable_kind = function.annotation_kind();
            let observations = signature_facts
                .get_selected_callable(&group.path, callable_kind)
                .cloned()
                .ok_or_else(|| {
                    crate::PyBindgenError::CodegenError(format!(
                        "overload signature observations missing for '{}' ordinal {}",
                        group.path,
                        index + 1
                    ))
                })?;
            facts.record_overload_callable(
                &group.path,
                callable_kind,
                index + 1,
                method_kind,
                observations.clone(),
            );
            signatures.push(OverloadEmissionSignature {
                ordinal: index + 1,
                source: Some(signature.clone()),
                function,
                observations,
            });
        }
        let emission_group = OverloadEmissionGroup {
            path: group.path.clone(),
            owner: group.owner.clone(),
            kind,
            signatures,
        };
        facts.record_overload_emission_group(emission_group.clone());
        result.groups.push(emission_group);
    }
    Ok(result)
}

fn schema_identity_matches(
    schema: &SchemaIr,
    identity: &AssociatedSchemaIdentity,
) -> Result<bool, OverloadError> {
    let (bytes, sha256) =
        crate::schema_identity::serialized_schema_identity(schema, "schema length overflow")
            .map_err(|error| OverloadError::Schema(error.to_string()))?;
    Ok(identity.bytes == bytes && identity.sha256 == sha256)
}

#[cfg(test)]
impl OverloadGroup {
    pub(crate) const fn kind(&self) -> &FunctionKindIr {
        &self.kind
    }
}

fn validate_signature(
    path: &str,
    index: usize,
    signature: &WireSignature,
) -> Result<(), OverloadError> {
    validate_parameter_values(
        path,
        index,
        signature.return_type.len(),
        signature.parameters.len(),
        signature.parameters.iter().map(|parameter| {
            (
                parameter.name.as_str(),
                parameter.kind,
                parameter.annotation.as_str(),
                parameter.has_default,
            )
        }),
    )
}

fn validate_parameter_values<'a>(
    path: &str,
    index: usize,
    return_type_bytes: usize,
    parameter_count: usize,
    parameters: impl Iterator<Item = (&'a str, WireParameterKind, &'a str, bool)>,
) -> Result<(), OverloadError> {
    if return_type_bytes > MAX_ANNOTATION_BYTES {
        return Err(OverloadError::Limit("return annotation bytes"));
    }
    if parameter_count > MAX_PARAMETERS {
        return Err(OverloadError::Limit("parameters per signature"));
    }
    let mut names = rustc_hash::FxHashSet::default();
    let mut rust_names = rustc_hash::FxHashSet::default();
    let mut rank = 0;
    let mut variadic_positional = false;
    let mut variadic_keyword = false;
    for (name, kind, annotation, has_default) in parameters {
        if name.is_empty() || name.len() > MAX_NAME_BYTES {
            return Err(OverloadError::Limit("parameter name bytes"));
        }
        if annotation.len() > MAX_ANNOTATION_BYTES {
            return Err(OverloadError::Limit("parameter annotation bytes"));
        }
        if !names.insert(name) {
            return Err(OverloadError::InvalidGroup(
                index,
                format!("{path} has duplicate parameter names"),
            ));
        }
        let generated_name = crate::syntax::Ident::from_py(&format!("p_{name}"));
        let generated_ident: syn::Ident = (&generated_name).try_into().map_err(|_| {
            OverloadError::InvalidGroup(
                index,
                format!("{path} parameter cannot be represented as a Rust identifier"),
            )
        })?;
        let canonical_name =
            crate::syntax::naming::canonical_rust_name(&generated_ident.to_string());
        if !rust_names.insert(canonical_name.clone()) {
            return Err(OverloadError::InvalidGroup(
                index,
                format!("{path} has colliding Rust parameter name '{canonical_name}'"),
            ));
        }
        let current = match kind {
            WireParameterKind::PositionalOnly => 0,
            WireParameterKind::PositionalOrKeyword => 1,
            WireParameterKind::VarPositional => 2,
            WireParameterKind::KeywordOnly => 3,
            WireParameterKind::VarKeyword => 4,
        };
        if current < rank {
            return Err(OverloadError::InvalidGroup(
                index,
                format!("{path} parameter kinds are out of order"),
            ));
        }
        rank = current;
        match kind {
            WireParameterKind::VarPositional
                if std::mem::replace(&mut variadic_positional, true) =>
            {
                return Err(OverloadError::InvalidGroup(
                    index,
                    format!("{path} has multiple *args"),
                ));
            }
            WireParameterKind::VarKeyword if std::mem::replace(&mut variadic_keyword, true) => {
                return Err(OverloadError::InvalidGroup(
                    index,
                    format!("{path} has multiple **kwargs"),
                ));
            }
            WireParameterKind::VarPositional | WireParameterKind::VarKeyword if has_default => {
                return Err(OverloadError::InvalidGroup(
                    index,
                    format!("{path} variadic has a default"),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_receivers(group: &OverloadGroup, kind: &FunctionKindIr) -> Result<(), OverloadError> {
    let needs_receiver = matches!(
        kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Instance
                | MethodKindIr::Constructor
                | MethodKindIr::Callable
        }
    );
    if !needs_receiver {
        return Ok(());
    }
    let signatures_with_indices = group.signatures.iter().enumerate();
    for (index, signature) in signatures_with_indices {
        let valid = signature.parameters.first().is_some_and(|parameter| {
            matches!(
                parameter.kind,
                ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword
            ) && matches!(parameter.name.as_str(), "self" | "cls")
        });
        if !valid {
            return Err(OverloadError::InvalidGroup(
                index,
                format!(
                    "{} requires a leading positional self/cls receiver",
                    group.path
                ),
            ));
        }
    }
    Ok(())
}

fn valid_path(path: &str) -> bool {
    !path.contains('\0') && !path.contains("::") && path.split('.').all(|part| !part.is_empty())
}

fn parse_function_kind(value: &serde_json::Value) -> Result<FunctionKindIr, OverloadError> {
    match value {
        serde_json::Value::String(name) if name == "Function" => Ok(FunctionKindIr::Function),
        serde_json::Value::String(name) if name == "Closure" => Ok(FunctionKindIr::Closure),
        serde_json::Value::Object(outer) if outer.len() == 1 => {
            let method = outer
                .get("Method")
                .and_then(serde_json::Value::as_object)
                .filter(|method| method.len() == 1)
                .and_then(|method| method.get("method_type"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| OverloadError::Schema("invalid FunctionKindIr shape".into()))?;
            let method_type = match method {
                "Instance" => MethodKindIr::Instance,
                "Class" => MethodKindIr::Class,
                "Static" => MethodKindIr::Static,
                "Constructor" => MethodKindIr::Constructor,
                "Callable" => MethodKindIr::Callable,
                "Unknown" => MethodKindIr::Unknown,
                _ => return Err(OverloadError::Schema("invalid method_type".into())),
            };
            Ok(FunctionKindIr::Method { method_type })
        }
        _ => Err(OverloadError::Schema("invalid FunctionKindIr shape".into())),
    }
}

struct SchemaIndex<'a> {
    modules: BTreeMap<&'a str, &'a ModuleIr>,
    classes: BTreeMap<&'a str, &'a ClassIr>,
    callables: BTreeMap<String, FunctionKindIr>,
    noncallables: BTreeSet<String>,
}

impl<'a> SchemaIndex<'a> {
    fn new(schema: &'a SchemaIr) -> Result<Self, OverloadError> {
        validate_module_depth(schema)?;
        let mut index = Self {
            modules: BTreeMap::new(),
            classes: BTreeMap::new(),
            callables: BTreeMap::new(),
            noncallables: BTreeSet::new(),
        };
        let mut pending = schema
            .modules
            .iter()
            .map(|module| (module, 1usize))
            .collect::<Vec<_>>();
        while let Some((module, depth)) = pending.pop() {
            if depth > MAX_MODULE_DEPTH {
                return Err(OverloadError::SchemaTooDeep);
            }
            if index.modules.insert(module.name.as_str(), module).is_some() {
                return Err(OverloadError::Schema(format!(
                    "duplicate module path {}",
                    module.name
                )));
            }
            index.noncallables.insert(module.name.clone());
            for class in &module.classes {
                if index.classes.insert(class.name.as_str(), class).is_some() {
                    return Err(OverloadError::Schema(format!(
                        "duplicate class path {}",
                        class.name
                    )));
                }
                index.noncallables.insert(class.name.clone());
                for property in &class.properties {
                    index
                        .noncallables
                        .insert(member_path(&class.name, &property.name));
                }
                for method in &class.methods {
                    insert_callable(
                        &mut index.callables,
                        member_path(&class.name, &method.name),
                        method.kind.clone(),
                    )?;
                }
            }
            for function in &module.functions {
                insert_callable(
                    &mut index.callables,
                    member_path(&module.name, &function.name),
                    function.kind.clone(),
                )?;
            }
            for property in &module.properties {
                index
                    .noncallables
                    .insert(member_path(&module.name, &property.name));
            }
            index
                .noncallables
                .extend(module.enums.iter().map(|item| item.name.clone()));
            index
                .noncallables
                .extend(module.imports.iter().map(|item| item.target.clone()));
            pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
        }
        if index
            .modules
            .keys()
            .any(|path| index.classes.contains_key(path))
        {
            return Err(OverloadError::Schema(
                "module and class paths overlap".into(),
            ));
        }
        Ok(index)
    }
}

fn insert_callable(
    callables: &mut BTreeMap<String, FunctionKindIr>,
    path: String,
    kind: FunctionKindIr,
) -> Result<(), OverloadError> {
    if callables.insert(path.clone(), kind).is_some() {
        return Err(OverloadError::Schema(format!(
            "duplicate callable path {path}"
        )));
    }
    Ok(())
}

fn member_path(owner: &str, member: &str) -> String {
    if member.contains('.') {
        member.to_owned()
    } else {
        format!("{owner}.{member}")
    }
}

fn validate_module_depth(schema: &SchemaIr) -> Result<(), OverloadError> {
    let mut pending = schema
        .modules
        .iter()
        .map(|module| (module, 1usize))
        .collect::<Vec<_>>();
    while let Some((module, depth)) = pending.pop() {
        if depth > MAX_MODULE_DEPTH {
            return Err(OverloadError::SchemaTooDeep);
        }
        pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn schema() -> SchemaIr {
        serde_json::from_value(serde_json::json!({
            "modules": [{
                "name": "pkg",
                "is_package": false,
                "functions": [{"name": "pkg.f", "kind": "Function"}],
                "classes": [{
                    "name": "pkg.C",
                    "methods": [{
                        "name": "pkg.C.method",
                        "kind": {"Method": {"method_type": "Static"}}
                    }]
                }]
            }]
        }))
        .unwrap()
    }

    fn schema_with_module_depth(depth: usize) -> SchemaIr {
        let mut nested: ModuleIr = serde_json::from_value(serde_json::json!({
            "name": format!("m{}", depth - 1),
            "is_package": false
        }))
        .unwrap();
        let indices = (0..depth - 1).rev();
        for index in indices {
            let mut parent: ModuleIr = serde_json::from_value(serde_json::json!({
                "name": format!("m{index}"),
                "is_package": true
            }))
            .unwrap();
            parent.submodules.push(nested);
            nested = parent;
        }
        SchemaIr {
            modules: vec![nested],
        }
    }

    fn wire_group(path: &str, kind: &str) -> String {
        format!(
            r#"[{{"path":"{path}","kind":{kind},"signatures":[{{"parameters":[],"return_type":"int"}},{{"parameters":[],"return_type":"str"}}]}}]"#
        )
    }

    #[test]
    fn live_callable_can_be_augmented_only_by_matching_kind() {
        let schema = schema();
        let free =
            OverloadMetadata::parse_json_array(&wire_group("pkg.f", r#""Function""#)).unwrap();
        assert_eq!(free.validate_against(&schema).unwrap().len(), 1);

        let class_method = OverloadMetadata::parse_json_array(&wire_group(
            "pkg.C.method",
            r#"{"Method":{"method_type":"Static"}}"#,
        ))
        .unwrap();
        assert_eq!(class_method.validate_against(&schema).unwrap().len(), 1);

        let mismatch =
            OverloadMetadata::parse_json_array(&wire_group("pkg.f", r#""Closure""#)).unwrap();
        assert!(mismatch.validate_against(&schema).is_err());
    }

    #[test]
    fn non_callable_collisions_and_kind_object_extras_reject() {
        let schema: SchemaIr = serde_json::from_value(serde_json::json!({
            "modules": [{"name":"pkg","is_package":false,
                "properties":[{"name":"prop","py_type":"int","readonly":true}]}]
        }))
        .unwrap();
        let property =
            OverloadMetadata::parse_json_array(&wire_group("pkg.prop", r#""Function""#)).unwrap();
        assert!(property.validate_against(&schema).is_err());

        for kind in [
            r#"{"Method":{"method_type":"Static","extra":true}}"#,
            r#"{"Method":{"method_type":"Static"},"Closure":null}"#,
            r#"{"Method":{"method_type":"Static","method_type":"Class"}}"#,
        ] {
            assert!(OverloadMetadata::parse_json_array(&wire_group("pkg.C.method", kind)).is_err());
        }
    }

    #[test]
    fn nested_duplicates_and_field_array_bounds_reject() {
        let duplicate = r#"[{"path":"pkg.f","kind":{"Method":{"method_type":"Static","method_type":"Class"}},"signatures":[{"parameters":[],"return_type":""},{"parameters":[],"return_type":""}]}]"#;
        assert!(OverloadMetadata::parse_json_array(duplicate).is_err());

        let oversized_name = format!("n{}", "n".repeat(MAX_NAME_BYTES));
        let params = format!(
            r#"[{{"name":"{oversized_name}","kind":"positional_or_keyword","annotation":"","has_default":false}}]"#
        );
        assert!(
            OverloadMetadata::parse_json_array(
                &wire_group("pkg.f", r#""Function""#)
                    .replace("\"parameters\":[]", &format!("\"parameters\":{params}")),
            )
            .is_err()
        );

        let oversized_parameters = format!(
            "[{}]",
            (0..=MAX_PARAMETERS)
                .map(|index| format!(r#"{{"name":"p{index}","kind":"positional_or_keyword","annotation":"","has_default":false}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{oversized_parameters}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_err());

        let valid_annotation = format!(
            r#"[{{"name":"p","kind":"positional_or_keyword","annotation":"{}","has_default":false}}]"#,
            "a".repeat(MAX_NAME_BYTES + 1)
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{valid_annotation}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_ok());
    }

    #[test]
    fn total_signature_bound_is_global_across_groups() {
        let signatures = (0..MAX_SIGNATURES_PER_GROUP)
            .map(|_| r#"{"parameters":[],"return_type":""}"#)
            .collect::<Vec<_>>()
            .join(",");
        let groups = (0..65)
            .map(|index| {
                format!(
                    r#"{{"path":"pkg.f{index:03}","kind":"Function","signatures":[{signatures}]}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        assert!(OverloadMetadata::parse_json_array(&format!("[{groups}]")).is_err());
    }

    #[test]
    fn module_depth_is_bounded_before_hashing_and_indexing() {
        let deep = schema_with_module_depth(MAX_MODULE_DEPTH + 1);
        let manifest = r#"{"schema_identity":{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"0000000000000000000000000000000000000000000000000000000000000000","bytes":0},"groups":[]}"#;
        assert_eq!(
            OverloadMetadata::parse_associated_manifest(manifest, &deep),
            Err(OverloadError::SchemaTooDeep)
        );
        let metadata = OverloadMetadata::parse_json_array("[]").unwrap();
        assert_eq!(
            metadata.validate_against(&deep),
            Err(OverloadError::SchemaTooDeep)
        );

        let boundary = schema_with_module_depth(MAX_MODULE_DEPTH);
        assert!(matches!(
            metadata.validate_against(&boundary),
            Ok(ref groups) if groups.is_empty()
        ));
        let bytes = serde_json::to_vec(&boundary).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let boundary_manifest = format!(
            r#"{{"schema_identity":{{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"{sha}","bytes":{}}},"groups":[]}}"#,
            bytes.len()
        );
        assert!(OverloadMetadata::parse_associated_manifest(&boundary_manifest, &boundary).is_ok());
    }

    #[test]
    fn associated_manifest_integer_spellings_are_exact() {
        let schema = SchemaIr {
            modules: Vec::new(),
        };
        let bytes = serde_json::to_vec(&schema).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        for count in [format!("{}.0", bytes.len()), format!("{}e0", bytes.len())] {
            let manifest = format!(
                r#"{{"schema_identity":{{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"{sha}","bytes":{count}}},"groups":[]}}"#
            );
            assert!(OverloadMetadata::parse_associated_manifest(&manifest, &schema).is_ok());
        }
        for token in [
            "1.5",
            "1.0000000000000001",
            "-1.0",
            "18446744073709551616.0",
        ] {
            let manifest = format!(
                r#"{{"schema_identity":{{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"{sha}","bytes":{token}}},"groups":[]}}"#,
            );
            assert!(
                OverloadMetadata::parse_associated_manifest(&manifest, &schema).is_err(),
                "{token}"
            );
        }
        let bad_count = format!(
            r#"{{"schema_identity":{{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"{sha}","bytes":1.5}},"groups":[]}}"#
        );
        assert!(OverloadMetadata::parse_associated_manifest(&bad_count, &schema).is_err());
    }

    #[test]
    fn string_limits_count_utf8_bytes_without_ascii_restriction() {
        let at_name_limit = format!(
            r#"[{{"name":"{}","kind":"positional_or_keyword","annotation":"","has_default":false}}]"#,
            "é".repeat(MAX_NAME_BYTES / 2)
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{at_name_limit}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_ok());

        let over_name_limit = format!(
            r#"[{{"name":"{}","kind":"positional_or_keyword","annotation":"","has_default":false}}]"#,
            "é".repeat(MAX_NAME_BYTES / 2 + 1)
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{over_name_limit}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_err());

        let at_annotation_limit = format!(
            r#"[{{"name":"p","kind":"positional_or_keyword","annotation":"{}","has_default":false}}]"#,
            "é".repeat(MAX_ANNOTATION_BYTES / 2)
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{at_annotation_limit}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_ok());

        let over_annotation_limit = format!(
            r#"[{{"name":"p","kind":"positional_or_keyword","annotation":"{}","has_default":false}}]"#,
            "é".repeat(MAX_ANNOTATION_BYTES / 2 + 1)
        );
        let input = wire_group("pkg.f", r#""Function""#).replace(
            "\"parameters\":[]",
            &format!("\"parameters\":{over_annotation_limit}"),
        );
        assert!(OverloadMetadata::parse_json_array(&input).is_err());
    }

    #[test]
    fn associated_extension_binds_schema_identity() {
        let schema = schema();
        let bytes = serde_json::to_vec(&schema).unwrap();
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest = format!(
            r#"{{"schema_identity":{{"algorithm":"pyo3_bindgen.schema_ir.serde_json","sha256":"{sha}","bytes":{}}},"groups":{}}}"#,
            bytes.len(),
            wire_group("pkg.f", r#""Function""#)
        );
        assert!(OverloadMetadata::parse_associated_manifest(&manifest, &schema).is_ok());
        let mismatch = manifest.replace(&sha, &"0".repeat(64));
        assert_eq!(
            OverloadMetadata::parse_associated_manifest(&mismatch, &schema),
            Err(OverloadError::SchemaMismatch)
        );
    }

    #[test]
    fn overload_name_sanitizes_hyphenated_python_attribute() {
        let name = crate::syntax::Ident::from_py("my-f");
        let mut names = crate::syntax::naming::NameAllocator::default();
        assert_eq!(
            allocate_overload_name_for_python_name(&name, 0, &mut names).to_string(),
            "f_my_f_overload_0"
        );
        assert_eq!(
            allocate_overload_name_for_python_name(
                &crate::syntax::Ident::from_py("type"),
                1,
                &mut names
            )
            .to_string(),
            "type_overload_1"
        );
    }
}
