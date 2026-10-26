//! Strict enum-value metadata reader.

use crate::schema::{EnumIr, EnumKindIr, SchemaIr};
use serde::Serialize;
use serde::de::DeserializeSeed;
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::rc::Rc;

pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_ENUMS: usize = 100_000;
pub(crate) const MAX_MEMBERS: usize = 100_000;
pub(crate) const MAX_STRING_BYTES: usize = 4_096;
pub(crate) const MAX_JSON_DEPTH: usize = 64;
const IDENTITY_ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnumMetadataError {
    Invalid(&'static str),
    SchemaMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MetadataSupport {
    Supported,
    UnsupportedBoundary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum EnumValue {
    Integer { negative: bool, magnitude: u64 },
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumMember {
    pub(crate) name: String,
    pub(crate) value: EnumValue,
    pub(crate) alias_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "family", rename_all = "snake_case")]
pub(crate) enum EnumFamily {
    FlagBits {
        class_kind: FlagClassKind,
        boundary: FlagBoundary,
    },
    OpenInteger,
    OpenString,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FlagClassKind {
    Flag,
    IntFlag,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FlagBoundary {
    Legacy,
    Strict,
    Conform,
    Eject,
    Keep,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnumStorage {
    U64,
    I64,
    String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumValueEntry {
    pub(crate) path: String,
    pub(crate) family: EnumFamily,
    pub(crate) storage: EnumStorage,
    pub(crate) members: Vec<EnumMember>,
    pub(crate) support: MetadataSupport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EnumMetadata {
    pub(crate) entries: Vec<EnumValueEntry>,
    pub(crate) schema_sha256: String,
    model_nodes: usize,
}
impl EnumMetadata {
    pub(crate) fn model_nodes(&self) -> usize {
        self.model_nodes
    }
}

/// Parse one `extensions["pyo3_bindgen.enum_values"]` value. Absence is caller-owned.
pub(crate) fn parse(bytes: &[u8], schema: &SchemaIr) -> Result<EnumMetadata, EnumMetadataError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return invalid("input exceeds byte limit");
    }
    let normalized = crate::raw_json_number::normalize_integral_numbers(bytes);
    let mut de = serde_json::Deserializer::from_slice(&normalized);
    let root = JsonSeed {
        depth: 0,
        kind: ArrayKind::Other,
        counters: Rc::new(ArrayCounters::default()),
    }
    .deserialize(&mut de)
    .map_err(|_| EnumMetadataError::Invalid("malformed, duplicate-key, or over-limit JSON"))?;
    de.end()
        .map_err(|_| EnumMetadataError::Invalid("trailing JSON data"))?;
    let mut root = as_object(root)?;
    fields(&root, &["schema_identity", "enums"])?;

    let identity = as_object(take_required(&mut root, "schema_identity")?)?;
    fields(&identity, &["algorithm", "bytes", "sha256"])?;
    if as_str(required(&identity, "algorithm")?)? != IDENTITY_ALGORITHM {
        return invalid("unknown schema identity algorithm");
    }
    let expected_len = as_u64(required(&identity, "bytes")?)?;
    let expected_sha = as_str(required(&identity, "sha256")?)?;
    if expected_sha.len() != 64
        || !expected_sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return invalid("invalid schema SHA-256");
    }
    let ir_enums = enum_index(schema)?;
    let raw_entries = as_array(take_required(&mut root, "enums")?)?;
    if raw_entries.len() > MAX_ENUMS {
        return invalid("enum count exceeds limit");
    }
    let mut entries = Vec::with_capacity(raw_entries.len());
    let mut member_count = 0usize;
    let mut previous: Option<String> = None;
    for raw in raw_entries {
        let mut item = as_object(raw)?;
        let path = as_str(required(&item, "path")?)?.to_owned();
        if previous.as_deref().is_some_and(|p| p >= path.as_str()) {
            return invalid("enum paths are not strictly sorted");
        }
        previous = Some(path.clone());
        let ir = ir_enums
            .get(path.as_str())
            .ok_or(EnumMetadataError::Invalid("metadata names an unknown enum"))?;
        let family_name = as_str(required(&item, "family")?)?;
        let storage = parse_storage(as_str(required(&item, "storage")?)?)?;
        let family = match family_name {
            "flag_bits" => {
                fields(
                    &item,
                    &[
                        "path",
                        "family",
                        "storage",
                        "members",
                        "class_kind",
                        "boundary",
                    ],
                )?;
                let class_kind = match as_str(required(&item, "class_kind")?)? {
                    "Flag" => FlagClassKind::Flag,
                    "IntFlag" => FlagClassKind::IntFlag,
                    _ => return invalid("invalid flag class kind"),
                };
                let boundary = match as_str(required(&item, "boundary")?)? {
                    "legacy" => FlagBoundary::Legacy,
                    "strict" => FlagBoundary::Strict,
                    "conform" => FlagBoundary::Conform,
                    "eject" => FlagBoundary::Eject,
                    "keep" => FlagBoundary::Keep,
                    _ => return invalid("invalid flag boundary"),
                };
                EnumFamily::FlagBits {
                    class_kind,
                    boundary,
                }
            }
            "open_integer" => {
                fields(&item, &["path", "family", "storage", "members"])?;
                EnumFamily::OpenInteger
            }
            "open_string" => {
                fields(&item, &["path", "family", "storage", "members"])?;
                EnumFamily::OpenString
            }
            _ => return invalid("invalid enum family"),
        };
        check_ir(&family, storage, ir)?;
        let raw_members = as_array(take_required(&mut item, "members")?)?;
        if raw_members.is_empty() {
            return invalid("enum metadata has no members");
        }
        member_count = member_count
            .checked_add(raw_members.len())
            .ok_or(EnumMetadataError::Invalid("member count overflow"))?;
        if member_count > MAX_MEMBERS {
            return invalid("member count exceeds limit");
        }
        let members = parse_members(raw_members, &family, storage, ir)?;
        let support = if matches!(
            family,
            EnumFamily::FlagBits {
                boundary: FlagBoundary::Conform | FlagBoundary::Eject,
                ..
            }
        ) {
            MetadataSupport::UnsupportedBoundary
        } else {
            MetadataSupport::Supported
        };
        entries.push(EnumValueEntry {
            path,
            family,
            storage,
            members,
            support,
        });
    }
    let (actual_len, actual_sha) = schema_identity(schema)?;
    if actual_len != expected_len || actual_sha != expected_sha {
        return Err(EnumMetadataError::SchemaMismatch);
    }
    let model_nodes = entries
        .iter()
        .try_fold(entries.len(), |n, e| n.checked_add(e.members.len()))
        .ok_or(EnumMetadataError::Invalid("model node count overflow"))?;
    Ok(EnumMetadata {
        entries,
        schema_sha256: actual_sha,
        model_nodes,
    })
}

fn parse_members(
    raw: Vec<Json>,
    family: &EnumFamily,
    storage: EnumStorage,
    ir: &EnumIr,
) -> Result<Vec<EnumMember>, EnumMetadataError> {
    let mut members: Vec<EnumMember> = Vec::with_capacity(raw.len());
    let mut canonical = BTreeMap::<String, usize>::new();
    let mut names = BTreeSet::new();
    let mut canonical_order = Vec::new();
    let mut alias_order = Vec::new();
    for raw_member in raw {
        let item = as_object(raw_member)?;
        fields(&item, &["name", "value", "alias_of"])?;
        let name = as_str(required(&item, "name")?)?.to_owned();
        if name.is_empty() || !names.insert(name.clone()) {
            return invalid("empty or duplicate member name");
        }
        let value = parse_value(required(&item, "value")?, family, storage)?;
        let alias_of = match required(&item, "alias_of")? {
            Json::Null => None,
            Json::String(v) => Some(v.clone()),
            _ => return invalid("alias_of must be string or null"),
        };
        if let Some(target) = alias_of.as_deref() {
            let Some(&canonical_index) = canonical.get(target) else {
                return invalid("alias is not an earlier canonical member with the same value");
            };
            if members[canonical_index].value != value {
                return invalid("alias is not an earlier canonical member with the same value");
            }
            alias_order.push(name.clone());
        } else {
            canonical_order.push(name.clone());
            canonical.insert(name.clone(), members.len());
        }
        members.push(EnumMember {
            name,
            value,
            alias_of,
        });
    }
    let expected_canonical = ir
        .variants
        .iter()
        .map(|v| v.py_name.as_str())
        .collect::<Vec<_>>();
    let expected_aliases = ir
        .aliases
        .iter()
        .map(|v| v.py_name.as_str())
        .collect::<Vec<_>>();
    if canonical_order
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        != expected_canonical
        || alias_order.iter().map(String::as_str).collect::<Vec<_>>() != expected_aliases
    {
        return invalid("member names or order differ from IR");
    }
    let alias_targets = alias_target_index(&ir.aliases, || {});
    for member in &members {
        let expected = alias_targets.get(member.name.as_str()).copied();
        if member.alias_of.as_deref() != expected {
            return invalid("alias target differs from IR");
        }
    }
    Ok(members)
}

fn alias_target_index(
    aliases: &[crate::schema::EnumAliasIr],
    mut on_visit: impl FnMut(),
) -> BTreeMap<&str, &str> {
    let mut index = BTreeMap::new();
    for alias in aliases {
        on_visit();
        // Preserve `.find()` semantics if malformed IR repeats a Python alias name.
        index
            .entry(alias.py_name.as_str())
            .or_insert(alias.target_py_name.as_str());
    }
    index
}

fn parse_value(
    v: &Json,
    family: &EnumFamily,
    storage: EnumStorage,
) -> Result<EnumValue, EnumMetadataError> {
    match (family, storage, v) {
        (EnumFamily::OpenString, EnumStorage::String, Json::String(s)) => {
            Ok(EnumValue::String(s.clone()))
        }
        (
            EnumFamily::FlagBits { .. } | EnumFamily::OpenInteger,
            EnumStorage::U64,
            Json::String(s),
        ) => Ok(EnumValue::Integer {
            negative: false,
            magnitude: unsigned_decimal(s)?,
        }),
        (EnumFamily::OpenInteger, EnumStorage::I64, Json::String(s)) => {
            let (negative, magnitude) = signed_decimal(s)?;
            if (negative && magnitude > i64::MAX as u64 + 1)
                || (!negative && magnitude > i64::MAX as u64)
            {
                return invalid("integer outside i64 storage");
            }
            Ok(EnumValue::Integer {
                negative,
                magnitude,
            })
        }
        _ => invalid("member value does not match family storage"),
    }
}

fn check_ir(f: &EnumFamily, s: EnumStorage, ir: &EnumIr) -> Result<(), EnumMetadataError> {
    let ok = match f {
        EnumFamily::FlagBits { class_kind, .. } => {
            s == EnumStorage::U64
                && ir.is_flag
                && !ir.is_open
                && !ir.string_backed
                && !ir.plain_mirror
                && match class_kind {
                    FlagClassKind::Flag => ir.kind == EnumKindIr::Enum,
                    FlagClassKind::IntFlag => ir.kind == EnumKindIr::IntEnum,
                }
        }
        EnumFamily::OpenInteger => {
            matches!(s, EnumStorage::I64 | EnumStorage::U64)
                && ir.is_open
                && !ir.is_flag
                && !ir.string_backed
                && !ir.plain_mirror
        }
        EnumFamily::OpenString => {
            s == EnumStorage::String
                && ir.is_open
                && !ir.is_flag
                && ir.string_backed
                && !ir.plain_mirror
        }
    };
    if ok {
        Ok(())
    } else {
        invalid("family/storage conflicts with enum IR flags")
    }
}

fn parse_storage(s: &str) -> Result<EnumStorage, EnumMetadataError> {
    match s {
        "u64" => Ok(EnumStorage::U64),
        "i64" => Ok(EnumStorage::I64),
        "string" => Ok(EnumStorage::String),
        _ => invalid("invalid storage"),
    }
}
fn unsigned_decimal(s: &str) -> Result<u64, EnumMetadataError> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return invalid("noncanonical decimal integer");
    }
    s.parse()
        .map_err(|_| EnumMetadataError::Invalid("integer outside u64 storage"))
}
fn signed_decimal(s: &str) -> Result<(bool, u64), EnumMetadataError> {
    let (neg, digits) = s.strip_prefix('-').map_or((false, s), |rest| (true, rest));
    if digits.is_empty()
        || (digits.len() > 1 && digits.starts_with('0'))
        || (neg && digits == "0")
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return invalid("noncanonical decimal integer");
    }
    let n = digits
        .parse()
        .map_err(|_| EnumMetadataError::Invalid("integer outside i64 storage"))?;
    Ok((neg, n))
}

fn enum_index(schema: &SchemaIr) -> Result<BTreeMap<&str, &EnumIr>, EnumMetadataError> {
    let mut result = BTreeMap::new();
    let mut stack = schema
        .modules
        .iter()
        .map(|module| (module, 0usize))
        .collect::<Vec<_>>();
    while let Some((module, depth)) = stack.pop() {
        if depth > 256 {
            return invalid("schema module nesting exceeds the supported depth (256)");
        }
        for item in &module.enums {
            if item.name.is_empty()
                || item.name.contains('\0')
                || item.name.contains("::")
                || item.name.split('.').any(str::is_empty)
                || item.name.rsplit_once('.').map(|(owner, _)| owner) != Some(module.name.as_str())
            {
                return invalid("enum path is malformed or has the wrong module owner");
            }
            if result.insert(item.name.as_str(), item).is_some() {
                return invalid("duplicate enum path in schema");
            }
        }
        stack.extend(module.submodules.iter().map(|child| (child, depth + 1)));
    }
    Ok(result)
}
fn schema_identity(schema: &SchemaIr) -> Result<(u64, String), EnumMetadataError> {
    crate::schema_identity::serialized_schema_identity(schema, "length overflow")
        .map_err(|_| EnumMetadataError::Invalid("schema serialization failed"))
}

#[derive(Debug, Clone)]
enum Json {
    Null,
    Bool,
    Number(u64),
    String(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}
#[derive(Default)]
struct ArrayCounters {
    enums: Cell<usize>,
    members: Cell<usize>,
}
#[derive(Clone, Copy)]
enum ArrayKind {
    Other,
    Enums,
    Members,
}
struct JsonSeed {
    depth: usize,
    kind: ArrayKind,
    counters: Rc<ArrayCounters>,
}
impl<'de> DeserializeSeed<'de> for JsonSeed {
    type Value = Json;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Json, D::Error> {
        use serde::de::{MapAccess, SeqAccess, Visitor};
        use std::fmt;
        struct V {
            depth: usize,
            kind: ArrayKind,
            counters: Rc<ArrayCounters>,
        }
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("bounded JSON")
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
            fn visit_u64<E: serde::de::Error>(self, n: u64) -> Result<Json, E> {
                Ok(Json::Number(n))
            }
            fn visit_i64<E: serde::de::Error>(self, n: i64) -> Result<Json, E> {
                if n < 0 {
                    Err(E::custom("negative structural number"))
                } else {
                    Ok(Json::Number(n as u64))
                }
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Json, E> {
                Err(E::custom("floating number"))
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Json, E> {
                if s.len() > MAX_STRING_BYTES {
                    Err(E::custom("string limit"))
                } else {
                    Ok(Json::String(s.to_owned()))
                }
            }
            fn visit_string<E: serde::de::Error>(self, s: String) -> Result<Json, E> {
                if s.len() > MAX_STRING_BYTES {
                    Err(E::custom("string limit"))
                } else {
                    Ok(Json::String(s))
                }
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = seq.next_element_seed(JsonSeed {
                    depth: self.depth + 1,
                    kind: ArrayKind::Other,
                    counters: self.counters.clone(),
                })? {
                    let (counter, limit) = match self.kind {
                        ArrayKind::Enums => (&self.counters.enums, MAX_ENUMS),
                        ArrayKind::Members => (&self.counters.members, MAX_MEMBERS),
                        ArrayKind::Other => (&self.counters.enums, MAX_ENUMS.max(MAX_MEMBERS)),
                    };
                    let next = counter
                        .get()
                        .checked_add(1)
                        .ok_or_else(|| serde::de::Error::custom("array count overflow"))?;
                    if next > limit {
                        return Err(serde::de::Error::custom("array limit"));
                    }
                    counter.set(next);
                    v.push(x);
                }
                Ok(Json::Array(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut v = BTreeMap::new();
                while let Some(k) = map.next_key_seed(KeySeed)? {
                    let kind = match k.as_str() {
                        "enums" => ArrayKind::Enums,
                        "members" => ArrayKind::Members,
                        _ => ArrayKind::Other,
                    };
                    let x = map.next_value_seed(JsonSeed {
                        depth: self.depth + 1,
                        kind,
                        counters: self.counters.clone(),
                    })?;
                    if v.insert(k, x).is_some() {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                }
                Ok(Json::Object(v))
            }
        }
        if self.depth > MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("JSON depth limit"));
        }
        d.deserialize_any(V {
            depth: self.depth,
            kind: self.kind,
            counters: self.counters,
        })
    }
}
struct KeySeed;
impl<'de> DeserializeSeed<'de> for KeySeed {
    type Value = String;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<String, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = String;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("bounded object key")
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<String, E> {
                if s.len() > MAX_STRING_BYTES {
                    Err(E::custom("key limit"))
                } else {
                    Ok(s.to_owned())
                }
            }
            fn visit_string<E: serde::de::Error>(self, s: String) -> Result<String, E> {
                if s.len() > MAX_STRING_BYTES {
                    Err(E::custom("key limit"))
                } else {
                    Ok(s)
                }
            }
        }
        d.deserialize_string(V)
    }
}

fn as_object(v: Json) -> Result<BTreeMap<String, Json>, EnumMetadataError> {
    if let Json::Object(v) = v {
        Ok(v)
    } else {
        invalid("expected object")
    }
}
fn as_array(v: Json) -> Result<Vec<Json>, EnumMetadataError> {
    if let Json::Array(v) = v {
        Ok(v)
    } else {
        invalid("expected array")
    }
}
fn as_str(v: &Json) -> Result<&str, EnumMetadataError> {
    if let Json::String(v) = v {
        Ok(v)
    } else {
        invalid("expected string")
    }
}
fn as_u64(v: &Json) -> Result<u64, EnumMetadataError> {
    if let Json::Number(v) = v {
        Ok(*v)
    } else {
        invalid("expected unsigned integer")
    }
}
fn required<'a>(m: &'a BTreeMap<String, Json>, k: &str) -> Result<&'a Json, EnumMetadataError> {
    m.get(k).ok_or(EnumMetadataError::Invalid("missing field"))
}
fn take_required(m: &mut BTreeMap<String, Json>, k: &str) -> Result<Json, EnumMetadataError> {
    m.remove(k)
        .ok_or(EnumMetadataError::Invalid("missing field"))
}
fn fields(m: &BTreeMap<String, Json>, allowed: &[&str]) -> Result<(), EnumMetadataError> {
    if m.keys().any(|k| !allowed.contains(&k.as_str())) {
        invalid("unknown field")
    } else {
        Ok(())
    }
}
fn invalid<T>(why: &'static str) -> Result<T, EnumMetadataError> {
    Err(EnumMetadataError::Invalid(why))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn empty_module(name: String) -> crate::schema::ModuleIr {
        crate::schema::ModuleIr {
            name,
            docstring: None,
            is_package: false,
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

    fn drain_modules_iteratively(schema: &mut SchemaIr) {
        let mut pending = std::mem::take(&mut schema.modules);
        while let Some(mut module) = pending.pop() {
            pending.extend(std::mem::take(&mut module.submodules));
        }
    }

    #[test]
    fn deep_programmatic_schema_is_rejected_before_recursive_hashing() {
        let mut schema = SchemaIr {
            modules: vec![empty_module("root".to_owned())],
        };
        let mut cursor = &mut schema.modules[0];
        for depth in 0..10_000 {
            cursor.submodules.push(empty_module(format!("m{depth}")));
            cursor = cursor.submodules.last_mut().expect("inserted child");
        }

        let metadata = br#"{"schema_identity":{"algorithm":"pyo3_bindgen.schema_ir.serde_json","bytes":0,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"},"enums":[]}"#;
        assert!(matches!(
            parse(metadata, &schema),
            Err(EnumMetadataError::Invalid(
                "schema module nesting exceeds the supported depth (256)"
            ))
        ));
        drain_modules_iteratively(&mut schema);
    }

    #[test]
    fn string_limit_measures_utf8_bytes() {
        let parse_json_string = |value: String| {
            let bytes = serde_json::to_vec(&value).expect("encode test string");
            let mut deserializer = serde_json::Deserializer::from_slice(&bytes);
            let decoded = JsonSeed {
                depth: 0,
                kind: ArrayKind::Other,
                counters: Rc::new(ArrayCounters::default()),
            }
            .deserialize(&mut deserializer);
            decoded.is_ok()
        };

        assert!(parse_json_string("é".repeat(2_048)));
        assert!(!parse_json_string("é".repeat(2_049)));
    }

    #[test]
    fn canonical_schema_identity_and_enum_owner_validate() {
        let mut module = empty_module("pkg".to_owned());
        module.enums.push(EnumIr {
            name: "pkg.Mode".to_owned(),
            kind: EnumKindIr::Enum,
            variants: vec![crate::schema::EnumVariantIr {
                py_name: "READ".to_owned(),
                value_repr: "documentation only".to_owned(),
            }],
            aliases: Vec::new(),
            docstring: None,
            is_flag: true,
            is_open: false,
            string_backed: false,
            plain_mirror: false,
        });
        let schema = SchemaIr {
            modules: vec![module],
        };
        let bytes = serde_json::to_vec(&schema).expect("serialize test schema");
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let manifest = format!(
            r#"{{"schema_identity":{{"algorithm":"{IDENTITY_ALGORITHM}","bytes":{},"sha256":"{sha}"}},"enums":[{{"path":"pkg.Mode","family":"flag_bits","storage":"u64","class_kind":"Flag","boundary":"strict","members":[{{"name":"READ","value":"1","alias_of":null}}]}}]}}"#,
            bytes.len()
        );
        let result = parse(manifest.as_bytes(), &schema);
        assert!(result.is_ok(), "valid enum metadata rejected: {result:?}");
    }

    #[test]
    fn manifest_integer_spellings_use_exact_mathematical_semantics() {
        let schema = SchemaIr {
            modules: Vec::new(),
        };
        let bytes = serde_json::to_vec(&schema).expect("serialize schema");
        let sha = format!("{:x}", Sha256::digest(&bytes));
        for token in [
            "1.5",
            "1.0000000000000001",
            "-1.0",
            "18446744073709551616.0",
        ] {
            let input = format!(
                r#"{{"schema_identity":{{"algorithm":"{IDENTITY_ALGORITHM}","bytes":{token},"sha256":"{sha}"}},"enums":[]}}"#,
            );
            assert!(parse(input.as_bytes(), &schema).is_err(), "{token}");
        }
        for token in [format!("{}.0", bytes.len()), format!("{}e0", bytes.len())] {
            let input = format!(
                r#"{{"schema_identity":{{"algorithm":"{IDENTITY_ALGORITHM}","bytes":{token},"sha256":"{sha}"}},"enums":[]}}"#
            );
            assert!(parse(input.as_bytes(), &schema).is_ok(), "{token}");
        }
    }

    #[test]
    fn alias_target_index_visits_maximum_adversarial_alias_set_once() {
        let aliases = (0..MAX_MEMBERS)
            .map(|index| crate::schema::EnumAliasIr {
                py_name: format!("ALIAS_{index:06}"),
                target_py_name: format!("CANONICAL_{index:06}"),
                value_repr: String::new(),
            })
            .collect::<Vec<_>>();
        let mut visits = 0;
        let index = alias_target_index(&aliases, || visits += 1);

        assert_eq!(visits, MAX_MEMBERS);
        assert_eq!(index.len(), MAX_MEMBERS);
        assert_eq!(index.get("ALIAS_099999"), Some(&"CANONICAL_099999"));
    }
}
