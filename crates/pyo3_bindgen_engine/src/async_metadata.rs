//! Strict, Python-free reader for `pyo3_bindgen.async` metadata.

use crate::{ClassIr, SchemaIr};
use serde::Serialize;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub(crate) const SCHEMA_HASH_ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";
pub(crate) const MAX_METADATA_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_RECORDS: usize = 100_000;
pub(crate) const MAX_PATH_BYTES: usize = 4_096;
pub(crate) const MAX_ANNOTATION_BYTES: usize = 4_096;
pub(crate) const MAX_JSON_DEPTH: usize = 64;
pub(crate) const MAX_MODULE_DEPTH: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AsyncRole {
    Callable,
    Getter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AsyncCallable {
    pub(crate) path: String,
    pub(crate) role: AsyncRole,
    /// `None` records an absent awaited-return annotation; `Some("None")` is distinct.
    pub(crate) awaited_return: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AsyncMetadata {
    pub(crate) callables: Vec<AsyncCallable>,
    pub(crate) schema_sha256: String,
}

impl AsyncMetadata {
    pub(crate) fn model_nodes(&self) -> usize {
        self.callables
            .iter()
            .map(|callable| 1usize.saturating_add(usize::from(callable.awaited_return.is_some())))
            .fold(0usize, usize::saturating_add)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AsyncMetadataError {
    #[error("async metadata exceeds 64 MiB")]
    TooManyBytes,
    #[error("async metadata exceeds JSON depth 64")]
    JsonTooDeep,
    #[error("async metadata is not valid closed JSON")]
    InvalidJson,
    #[error("async metadata records are invalid or unsorted")]
    InvalidMetadata,
    #[error("async metadata schema identity does not match the supplied SchemaIr")]
    SchemaMismatch,
    #[error("SchemaIr has invalid async callable/getter ownership")]
    InvalidSchema,
    #[error("async metadata exceeds 100,000 callable records")]
    TooManyRecords,
    #[error("SchemaIr exceeds the 256-level module depth limit")]
    ModuleTooDeep,
}

/// Parse `extensions["pyo3_bindgen.async"]` and associate it with the exact compact
/// serialization of `schema`. Absence is owned by the caller.
pub(crate) fn parse_extension(
    raw: &[u8],
    schema: &SchemaIr,
) -> Result<AsyncMetadata, AsyncMetadataError> {
    if raw.len() > MAX_METADATA_BYTES {
        return Err(AsyncMetadataError::TooManyBytes);
    }
    check_json_depth(raw)?;
    let normalized = crate::raw_json_number::normalize_integral_numbers(raw);
    let mut deserializer = serde_json::Deserializer::from_slice(&normalized);
    let root = JsonSeed {
        depth: 0,
        callable_array: false,
    }
    .deserialize(&mut deserializer)
    .map_err(map_json_error)?;
    deserializer
        .end()
        .map_err(|_| AsyncMetadataError::InvalidJson)?;

    let root = object(&root)?;
    exact_fields(root, &["schema", "callables"])?;

    let identity = object(required(root, "schema")?)?;
    exact_fields(identity, &["algorithm", "sha256", "bytes"])?;
    let algorithm = string(required(identity, "algorithm")?)?;
    let claimed_sha = string(required(identity, "sha256")?)?;
    let claimed_bytes = unsigned(required(identity, "bytes")?)?;
    if algorithm != SCHEMA_HASH_ALGORITHM || !valid_sha256(claimed_sha) {
        return Err(AsyncMetadataError::SchemaMismatch);
    }

    let raw_records = array(required(root, "callables")?)?;
    if raw_records.len() > MAX_RECORDS {
        return Err(AsyncMetadataError::TooManyRecords);
    }
    let mut callables = Vec::with_capacity(raw_records.len());
    let mut previous: Option<(String, AsyncRole)> = None;
    for raw_record in raw_records {
        let record = object(raw_record)?;
        exact_fields(record, &["path", "role", "kind", "awaited_return"])?;
        let path = string(required(record, "path")?)?.to_owned();
        validate_path(&path).map_err(|()| AsyncMetadataError::InvalidMetadata)?;
        let role = match string(required(record, "role")?)? {
            "callable" => AsyncRole::Callable,
            "getter" => AsyncRole::Getter,
            _ => return Err(AsyncMetadataError::InvalidMetadata),
        };
        if string(required(record, "kind")?)? != "coroutine" {
            return Err(AsyncMetadataError::InvalidMetadata);
        }
        let awaited_return = match required(record, "awaited_return")? {
            Json::Null => None,
            Json::String(annotation) if annotation.len() <= MAX_ANNOTATION_BYTES => {
                Some(annotation.clone())
            }
            _ => return Err(AsyncMetadataError::InvalidMetadata),
        };
        if previous.as_ref().is_some_and(|(prior_path, prior_role)| {
            (prior_path.as_str(), *prior_role) >= (path.as_str(), role) || prior_path == &path
        }) {
            return Err(AsyncMetadataError::InvalidMetadata);
        }
        previous = Some((path.clone(), role));
        callables.push(AsyncCallable {
            path,
            role,
            awaited_return,
        });
    }

    // This iterative pass validates module depth and owner paths before the recursive
    // serde serializer walks SchemaIr for its compact identity.
    let sites = schema_sites(schema)?;
    let (actual_bytes, actual_sha) = schema_identity(schema)?;
    if actual_bytes != claimed_bytes || actual_sha != claimed_sha {
        return Err(AsyncMetadataError::SchemaMismatch);
    }
    for record in &callables {
        let actual_role = sites
            .get(&record.path)
            .ok_or(AsyncMetadataError::InvalidMetadata)?;
        let expected = match record.role {
            AsyncRole::Callable => SiteKind::Callable,
            AsyncRole::Getter => SiteKind::Getter,
        };
        if *actual_role != expected {
            return Err(AsyncMetadataError::InvalidMetadata);
        }
    }

    Ok(AsyncMetadata {
        callables,
        schema_sha256: actual_sha,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SiteKind {
    Callable,
    Getter,
    Other,
}

fn schema_sites(schema: &SchemaIr) -> Result<BTreeMap<String, SiteKind>, AsyncMetadataError> {
    let mut sites = BTreeMap::new();
    let mut modules = BTreeSet::new();
    let mut classes = BTreeMap::<String, String>::new();
    let mut class_refs = Vec::<&ClassIr>::new();
    let mut pending = schema
        .modules
        .iter()
        .map(|module| (module, None::<&str>, 1usize))
        .collect::<Vec<_>>();

    while let Some((module, parent, depth)) = pending.pop() {
        if depth > MAX_MODULE_DEPTH {
            return Err(AsyncMetadataError::ModuleTooDeep);
        }
        validate_path(&module.name).map_err(|()| AsyncMetadataError::InvalidSchema)?;
        if parent.is_some_and(|parent| parent_path(&module.name) != Some(parent))
            || !modules.insert(module.name.clone())
        {
            return Err(AsyncMetadataError::InvalidSchema);
        }
        insert_site(&mut sites, &module.name, SiteKind::Other)?;

        for class in &module.classes {
            validate_path(&class.name).map_err(|()| AsyncMetadataError::InvalidSchema)?;
            if classes
                .insert(class.name.clone(), module.name.clone())
                .is_some()
            {
                return Err(AsyncMetadataError::InvalidSchema);
            }
            insert_site(&mut sites, &class.name, SiteKind::Other)?;
            class_refs.push(class);
        }
        for function in &module.functions {
            let path = member_path(&module.name, &function.name)?;
            insert_owned_site(&mut sites, &path, &module.name, SiteKind::Callable)?;
        }
        for property in &module.properties {
            let path = member_path(&module.name, &property.name)?;
            insert_owned_site(&mut sites, &path, &module.name, SiteKind::Getter)?;
        }
        for enum_ir in &module.enums {
            insert_owned_site(&mut sites, &enum_ir.name, &module.name, SiteKind::Other)?;
        }
        for import in &module.imports {
            validate_path(&import.target).map_err(|()| AsyncMetadataError::InvalidSchema)?;
            insert_site(&mut sites, &import.target, SiteKind::Other)?;
        }
        for type_var in &module.type_vars {
            let path = member_path(&module.name, type_var)?;
            insert_owned_site(&mut sites, &path, &module.name, SiteKind::Other)?;
        }
        for submodule in &module.submodules {
            pending.push((submodule, Some(module.name.as_str()), depth + 1));
        }
    }

    if modules.iter().any(|path| classes.contains_key(path)) {
        return Err(AsyncMetadataError::InvalidSchema);
    }
    for (class_path, module_path) in &classes {
        let parent = parent_path(class_path).ok_or(AsyncMetadataError::InvalidSchema)?;
        if parent != module_path
            && classes.get(parent).map(String::as_str) != Some(module_path.as_str())
        {
            return Err(AsyncMetadataError::InvalidSchema);
        }
    }
    for class in class_refs {
        for method in &class.methods {
            let path = member_path(&class.name, &method.name)?;
            insert_owned_site(&mut sites, &path, &class.name, SiteKind::Callable)?;
        }
        for property in &class.properties {
            let path = member_path(&class.name, &property.name)?;
            insert_owned_site(&mut sites, &path, &class.name, SiteKind::Getter)?;
        }
    }
    Ok(sites)
}

fn member_path(owner: &str, member: &str) -> Result<String, AsyncMetadataError> {
    let path = if member.contains('.') {
        member.to_owned()
    } else if member.is_empty() {
        return Err(AsyncMetadataError::InvalidSchema);
    } else {
        format!("{owner}.{member}")
    };
    validate_path(&path).map_err(|()| AsyncMetadataError::InvalidSchema)?;
    Ok(path)
}

fn insert_owned_site(
    sites: &mut BTreeMap<String, SiteKind>,
    path: &str,
    owner: &str,
    kind: SiteKind,
) -> Result<(), AsyncMetadataError> {
    if parent_path(path) != Some(owner) {
        return Err(AsyncMetadataError::InvalidSchema);
    }
    insert_site(sites, path, kind)
}

fn insert_site(
    sites: &mut BTreeMap<String, SiteKind>,
    path: &str,
    kind: SiteKind,
) -> Result<(), AsyncMetadataError> {
    validate_path(path).map_err(|()| AsyncMetadataError::InvalidSchema)?;
    if sites.insert(path.to_owned(), kind).is_some() {
        return Err(AsyncMetadataError::InvalidSchema);
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), ()> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.contains('\0')
        || path.contains("::")
        || path.split('.').any(str::is_empty)
    {
        return Err(());
    }
    Ok(())
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('.').map(|(parent, _)| parent)
}

fn schema_identity(schema: &SchemaIr) -> Result<(u64, String), AsyncMetadataError> {
    crate::schema_identity::serialized_schema_identity(schema, "schema length overflow")
        .map_err(|_| AsyncMetadataError::InvalidSchema)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool,
    Unsigned(u64),
    String(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

struct JsonSeed {
    depth: usize,
    callable_array: bool,
}

impl<'de> DeserializeSeed<'de> for JsonSeed {
    type Value = Json;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Json, D::Error> {
        if self.depth > MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("async JSON depth limit"));
        }
        deserializer.deserialize_any(JsonVisitor {
            depth: self.depth,
            callable_array: self.callable_array,
        })
    }
}

struct JsonVisitor {
    depth: usize,
    callable_array: bool,
}

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Json;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded duplicate-free JSON")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_none<E: serde::de::Error>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Json, E> {
        Ok(Json::Bool)
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Json, E> {
        Ok(Json::Unsigned(value))
    }

    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Json, E> {
        if value < 0 {
            Err(E::custom("negative async metadata integer"))
        } else {
            Ok(Json::Unsigned(value as u64))
        }
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Json, E> {
        Err(E::custom("non-integer async metadata number"))
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Json, E> {
        if value.len() > MAX_PATH_BYTES {
            return Err(E::custom("async string byte limit"));
        }
        Ok(Json::String(value.to_owned()))
    }

    fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Json, E> {
        if value.len() > MAX_PATH_BYTES {
            return Err(E::custom("async string byte limit"));
        }
        Ok(Json::String(value))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Json, A::Error> {
        let limit = MAX_RECORDS;
        let mut values = Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(limit));
        while let Some(value) = sequence.next_element_seed(JsonSeed {
            depth: self.depth + 1,
            callable_array: false,
        })? {
            if values.len() == limit {
                return Err(serde::de::Error::custom(if self.callable_array {
                    "async record limit"
                } else {
                    "async array limit"
                }));
            }
            values.push(value);
        }
        Ok(Json::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        let mut values = BTreeMap::new();
        while let Some(key) = map.next_key_seed(JsonKeySeed)? {
            if values.len() == 32 {
                return Err(serde::de::Error::custom("async object field limit"));
            }
            let value = map.next_value_seed(JsonSeed {
                depth: self.depth + 1,
                callable_array: key == "callables",
            })?;
            if values.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate async metadata key"));
            }
        }
        Ok(Json::Object(values))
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
                formatter.write_str("bounded async metadata object key")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<String, E> {
                if value.len() > MAX_PATH_BYTES {
                    return Err(E::custom("async key byte limit"));
                }
                Ok(value.to_owned())
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<String, E> {
                if value.len() > MAX_PATH_BYTES {
                    return Err(E::custom("async key byte limit"));
                }
                Ok(value)
            }
        }
        deserializer.deserialize_string(KeyVisitor)
    }
}

fn check_json_depth(raw: &[u8]) -> Result<(), AsyncMetadataError> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in raw {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(AsyncMetadataError::JsonTooDeep);
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn map_json_error(error: serde_json::Error) -> AsyncMetadataError {
    let message = error.to_string();
    if message.contains("async record limit") {
        AsyncMetadataError::TooManyRecords
    } else if message.contains("async JSON depth") {
        AsyncMetadataError::JsonTooDeep
    } else {
        AsyncMetadataError::InvalidJson
    }
}

fn object(value: &Json) -> Result<&BTreeMap<String, Json>, AsyncMetadataError> {
    match value {
        Json::Object(value) => Ok(value),
        _ => Err(AsyncMetadataError::InvalidJson),
    }
}

fn array(value: &Json) -> Result<&[Json], AsyncMetadataError> {
    match value {
        Json::Array(value) => Ok(value),
        _ => Err(AsyncMetadataError::InvalidJson),
    }
}

fn required<'a>(
    object: &'a BTreeMap<String, Json>,
    field: &str,
) -> Result<&'a Json, AsyncMetadataError> {
    object.get(field).ok_or(AsyncMetadataError::InvalidJson)
}

fn exact_fields(
    object: &BTreeMap<String, Json>,
    fields: &[&str],
) -> Result<(), AsyncMetadataError> {
    if object.len() != fields.len() || fields.iter().any(|field| !object.contains_key(*field)) {
        return Err(AsyncMetadataError::InvalidJson);
    }
    Ok(())
}

fn string(value: &Json) -> Result<&str, AsyncMetadataError> {
    match value {
        Json::String(value) => Ok(value),
        _ => Err(AsyncMetadataError::InvalidJson),
    }
}

fn unsigned(value: &Json) -> Result<u64, AsyncMetadataError> {
    match value {
        Json::Unsigned(value) => Ok(*value),
        _ => Err(AsyncMetadataError::InvalidJson),
    }
}

#[cfg(test)]
mod numeric_wire_tests {
    use super::*;
    use sha2::Digest;

    #[test]
    fn counts_accept_integral_spellings_and_reject_fractional_spellings() {
        let schema = SchemaIr {
            modules: Vec::new(),
        };
        let bytes = serde_json::to_vec(&schema).unwrap();
        let sha = format!("{:x}", sha2::Sha256::digest(&bytes));
        for token in [format!("{}.0", bytes.len()), format!("{}e0", bytes.len())] {
            let input = format!(
                r#"{{"schema":{{"algorithm":"{SCHEMA_HASH_ALGORITHM}","sha256":"{sha}","bytes":{token}}},"callables":[]}}"#,
            );
            assert!(
                parse_extension(input.as_bytes(), &schema).is_ok(),
                "{token}"
            );
        }
        for token in [
            "1.5",
            "1.0000000000000001",
            "-1.0",
            "18446744073709551616.0",
        ] {
            let input = format!(
                r#"{{"schema":{{"algorithm":"{SCHEMA_HASH_ALGORITHM}","sha256":"{sha}","bytes":{token}}},"callables":[]}}"#,
            );
            assert!(
                parse_extension(input.as_bytes(), &schema).is_err(),
                "{token}"
            );
        }
    }
}

#[cfg(test)]
mod validation_order_tests {
    use super::*;
    use crate::ModuleIr;
    use std::fmt::Write as _;

    #[test]
    fn module_depth_errors_precede_invalid_class_member_ownership() {
        let names = (1..=MAX_MODULE_DEPTH)
            .scan("pkg".to_owned(), |path, depth| {
                write!(path, ".deep{depth}").expect("writing to a String cannot fail");
                Some(path.clone())
            })
            .collect::<Vec<_>>();
        let mut nested = None;
        for name in names.into_iter().rev() {
            nested = Some(ModuleIr {
                name,
                docstring: None,
                is_package: true,
                classes: Vec::new(),
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: nested.into_iter().collect(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            });
        }
        let schema = SchemaIr {
            modules: vec![ModuleIr {
                name: "pkg".to_owned(),
                docstring: None,
                is_package: true,
                classes: vec![ClassIr {
                    name: "pkg.Widget".to_owned(),
                    base_classes: Vec::new(),
                    docstring: None,
                    methods: Vec::new(),
                    properties: vec![crate::PropertyIr {
                        name: "Other.value".to_owned(),
                        py_type: "int".to_owned(),
                        setter_type: None,
                        readonly: true,
                        docstring: None,
                        setter_docstring: None,
                    }],
                }],
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: nested.into_iter().collect(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            }],
        };

        assert_eq!(
            schema_sites(&schema),
            Err(AsyncMetadataError::ModuleTooDeep)
        );
    }
}
