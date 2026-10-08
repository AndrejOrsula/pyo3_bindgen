//! Strict, bounded reader for static-stub producer manifests.
//!
//! This module is intentionally not registered from `lib.rs` yet. CLI diagnostics,
//! events, and producer assessment remain owned by the CLI; this reader exposes
//! only validated, Python-free facts for later engine registration.

use crate::SchemaIr;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;

const ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_SOURCES: usize = 1_024;
const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TOTAL_SOURCE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DIAGNOSTICS: usize = 100_000;
const MAX_DIAGNOSTIC_TEXT_BYTES: usize = 32 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 4_096;
const MAX_TEXT_BYTES: usize = 4_096;
const MAX_JSON_DEPTH: usize = 64;
const MAX_MODULE_DEPTH: usize = 256;

/// Failure to read or associate a static-stub manifest.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StubManifestError {
    /// The manifest is syntactically or semantically invalid.
    Invalid,
    /// The checked schema byte length or SHA-256 does not match.
    SchemaMismatch,
    /// The supplied schema exceeds the iterative preflight depth limit.
    SchemaTooDeep,
}

/// Validated producer summary and correlated overload facts.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubManifestFacts {
    python_major: u64,
    python_minor: u64,
    platform: String,
    producer_version: String,
    source_files: usize,
    source_bytes: u64,
    complete: bool,
    diagnostic_count: usize,
    schema_sha256: String,
    pub(crate) overloads: crate::overload::OverloadMetadata,
}

impl StubManifestFacts {
    /// Return the producer's Python major version.
    #[must_use]
    pub const fn python_major(&self) -> u64 {
        self.python_major
    }

    /// Return the producer's Python minor version.
    #[must_use]
    pub const fn python_minor(&self) -> u64 {
        self.python_minor
    }

    /// Return the producer's bounded target platform spelling.
    #[must_use]
    pub fn platform(&self) -> &str {
        &self.platform
    }

    /// Return the producer version string.
    #[must_use]
    pub fn producer_version(&self) -> &str {
        &self.producer_version
    }

    /// Return the number of associated source files.
    #[must_use]
    pub const fn source_files(&self) -> usize {
        self.source_files
    }

    /// Return the associated source byte total.
    #[must_use]
    pub const fn source_bytes(&self) -> u64 {
        self.source_bytes
    }

    /// Return whether the producer claims complete representation.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Return the number of retained producer diagnostics.
    #[must_use]
    pub const fn diagnostic_count(&self) -> usize {
        self.diagnostic_count
    }

    /// Return the number of correlated overload groups.
    #[must_use]
    pub fn overload_count(&self) -> usize {
        self.overloads.groups().len()
    }

    /// Return the checked compact-schema SHA-256 digest.
    #[must_use]
    pub fn schema_sha256(&self) -> &str {
        &self.schema_sha256
    }
}

/// Read a complete stub manifest and associate it with `schema`.
///
/// The input is the value of `extensions["pyo3_bindgen.stub"]`, not the complete
/// IR envelope. Duplicate keys and excessive JSON nesting are rejected first.
#[doc(hidden)]
pub fn read_stub_manifest(
    bytes: &[u8],
    schema: &SchemaIr,
) -> Result<StubManifestFacts, StubManifestError> {
    if bytes.len() > MAX_BYTES {
        return Err(StubManifestError::Invalid);
    }
    check_unique_json(bytes)?;
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|_| StubManifestError::Invalid)?;
    if !manifest.valid() {
        return Err(StubManifestError::Invalid);
    }

    // Check module nesting iteratively before serde's recursive compact serializer.
    check_module_depth(schema)?;
    let (schema_bytes, schema_sha256) = schema_identity(schema)?;
    if schema_bytes != manifest.schema_identity.bytes.0
        || schema_sha256 != manifest.schema_identity.sha256
    {
        return Err(StubManifestError::SchemaMismatch);
    }

    let overloads = crate::overload::OverloadMetadata::parse_json_array(manifest.overloads.get())
        .map_err(|_| StubManifestError::Invalid)?;
    validate_overloads(&overloads, schema)?;

    let source_bytes = manifest
        .sources
        .iter()
        .try_fold(0_u64, |sum, source| sum.checked_add(source.bytes.0))
        .ok_or(StubManifestError::Invalid)?;
    Ok(StubManifestFacts {
        python_major: manifest.target.python_major.0,
        python_minor: manifest.target.python_minor.0,
        platform: manifest.target.platform,
        producer_version: manifest.producer_version,
        source_files: manifest.sources.len(),
        source_bytes,
        complete: manifest.complete,
        diagnostic_count: manifest.diagnostics.len(),
        schema_sha256,
        overloads,
    })
}

fn validate_overloads(
    overloads: &crate::overload::OverloadMetadata,
    schema: &SchemaIr,
) -> Result<(), StubManifestError> {
    overloads
        .validate_against(schema)
        .map_err(|_| StubManifestError::Invalid)?;
    Ok(())
}

fn check_module_depth(schema: &SchemaIr) -> Result<(), StubManifestError> {
    let mut pending = schema
        .modules
        .iter()
        .map(|module| (module, 1_usize))
        .collect::<Vec<_>>();
    while let Some((module, depth)) = pending.pop() {
        if depth > MAX_MODULE_DEPTH {
            return Err(StubManifestError::SchemaTooDeep);
        }
        pending.extend(module.submodules.iter().map(|child| (child, depth + 1)));
    }
    Ok(())
}

fn schema_identity(schema: &SchemaIr) -> Result<(u64, String), StubManifestError> {
    struct Sink {
        hash: Sha256,
        bytes: u64,
    }
    impl std::io::Write for Sink {
        fn write(&mut self, input: &[u8]) -> std::io::Result<usize> {
            self.bytes = self
                .bytes
                .checked_add(u64::try_from(input.len()).map_err(std::io::Error::other)?)
                .ok_or_else(|| std::io::Error::other("schema byte length overflow"))?;
            self.hash.update(input);
            Ok(input.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = Sink {
        hash: Sha256::new(),
        bytes: 0,
    };
    serde_json::to_writer(&mut sink, schema).map_err(|_| StubManifestError::Invalid)?;
    Ok((sink.bytes, format!("{:x}", sink.hash.finalize())))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    producer_version: String,
    target: Target,
    schema_identity: SchemaIdentity,
    sources: BoundedVec<Source, MAX_SOURCES>,
    complete: bool,
    diagnostics: BoundedVec<Diagnostic, MAX_DIAGNOSTICS>,
    overloads: Box<RawValue>,
}

impl Manifest {
    fn valid(&self) -> bool {
        !self.producer_version.is_empty()
            && self.producer_version.len() <= MAX_TEXT_BYTES
            && self.target.valid()
            && self.schema_identity.valid()
            && self.sources.iter().all(Source::valid)
            && self
                .sources
                .windows(2)
                .all(|pair| pair[0].path < pair[1].path)
            && source_bytes(&self.sources).is_some_and(|bytes| bytes <= MAX_TOTAL_SOURCE_BYTES)
            && self.diagnostics.iter().all(Diagnostic::valid)
            && diagnostic_text_bytes(&self.diagnostics)
                .is_some_and(|bytes| bytes <= MAX_DIAGNOSTIC_TEXT_BYTES)
            && self.complete == self.diagnostics.is_empty()
    }
}

struct BoundedVec<T, const LIMIT: usize>(Vec<T>);

impl<T, const LIMIT: usize> Deref for BoundedVec<T, LIMIT> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'de, T, const LIMIT: usize> Deserialize<'de> for BoundedVec<T, LIMIT>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BoundedVecVisitor<T, const LIMIT: usize>(PhantomData<T>);

        impl<'de, T, const LIMIT: usize> Visitor<'de> for BoundedVecVisitor<T, LIMIT>
        where
            T: Deserialize<'de>,
        {
            type Value = BoundedVec<T, LIMIT>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "an array with at most {LIMIT} entries")
            }

            fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let capacity = sequence.size_hint().unwrap_or(0).min(LIMIT);
                let mut values = Vec::with_capacity(capacity);
                loop {
                    if values.len() == LIMIT {
                        if sequence.next_element::<IgnoredAny>()?.is_some() {
                            return Err(serde::de::Error::custom("array record limit exceeded"));
                        }
                        break;
                    }
                    let Some(value) = sequence.next_element()? else {
                        break;
                    };
                    values.push(value);
                }
                Ok(BoundedVec(values))
            }
        }

        deserializer.deserialize_seq(BoundedVecVisitor::<T, LIMIT>(PhantomData))
    }
}

fn diagnostic_text_bytes(diagnostics: &[Diagnostic]) -> Option<usize> {
    diagnostics.iter().try_fold(0_usize, |sum, diagnostic| {
        sum.checked_add(diagnostic.code.len())?
            .checked_add(diagnostic.message.len())?
            .checked_add(diagnostic.path.as_ref().map_or(0, String::len))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    python_major: Unsigned,
    python_minor: Unsigned,
    platform: String,
}

impl Target {
    fn valid(&self) -> bool {
        self.python_major.0 > 0
            && self.python_major.0 <= u8::MAX.into()
            && self.python_minor.0 <= u8::MAX.into()
            && !self.platform.is_empty()
            && self.platform.len() <= MAX_TEXT_BYTES
            && self
                .platform
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchemaIdentity {
    algorithm: String,
    sha256: String,
    bytes: Unsigned,
}

impl SchemaIdentity {
    fn valid(&self) -> bool {
        self.algorithm == ALGORITHM && valid_sha256(&self.sha256)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    path: String,
    sha256: String,
    bytes: Unsigned,
}

impl Source {
    fn valid(&self) -> bool {
        valid_relative_path(&self.path)
            && self.path.len() <= MAX_PATH_BYTES
            && valid_sha256(&self.sha256)
            && self.bytes.0 <= MAX_SOURCE_BYTES
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Diagnostic {
    code: String,
    message: String,
    path: Option<String>,
    #[serde(deserialize_with = "optional_positive_integer")]
    line: Option<Unsigned>,
    #[serde(deserialize_with = "optional_positive_integer")]
    column: Option<Unsigned>,
}

impl Diagnostic {
    fn valid(&self) -> bool {
        !self.code.is_empty()
            && self.code.len() <= MAX_TEXT_BYTES
            && self
                .code
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_lowercase())
            && self
                .code
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            && self.message.len() <= MAX_TEXT_BYTES
            && self
                .path
                .as_ref()
                .is_none_or(|path| path.len() <= MAX_PATH_BYTES)
            && self.line.as_ref().is_none_or(|line| line.0 > 0)
            && self.column.as_ref().is_none_or(|column| column.0 > 0)
    }
}

fn optional_positive_integer<'de, D>(deserializer: D) -> Result<Option<Unsigned>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<Box<RawValue>>::deserialize(deserializer)?;
    raw.map(|raw| {
        unsigned_value(raw.get())
            .filter(|value| *value > 0)
            .map(Unsigned)
            .ok_or_else(|| serde::de::Error::custom("expected a positive integer or null"))
    })
    .transpose()
}

struct Unsigned(u64);

impl<'de> Deserialize<'de> for Unsigned {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        unsigned_value(raw.get())
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("expected an unsigned integer"))
    }
}

fn unsigned_value(raw: &str) -> Option<u64> {
    json_unsigned_integer(raw).or_else(|| {
        raw.strip_prefix('-')
            .and_then(json_unsigned_integer)
            .filter(|value| *value == 0)
    })
}

// Preserve the CLI's accepted JSON Schema integer lexemes exactly. Never round
// decimal or exponent forms through floating point.
fn json_unsigned_integer(raw: &str) -> Option<u64> {
    if raw.starts_with('-') {
        return None;
    }
    let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (raw, 0_i64),
    };
    let (integer, fraction) = mantissa
        .split_once('.')
        .map_or((mantissa, ""), |(integer, fraction)| (integer, fraction));
    let mut digits = String::with_capacity(integer.len() + fraction.len());
    digits.push_str(integer);
    digits.push_str(fraction);
    if digits.bytes().all(|byte| byte == b'0') {
        return Some(0);
    }
    let shift = exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?;
    if shift >= 0 {
        let shift = u32::try_from(shift).ok()?;
        let value = digits.parse::<u64>().ok()?;
        value.checked_mul(10_u64.checked_pow(shift)?)
    } else {
        let discarded = usize::try_from(shift.unsigned_abs()).ok()?;
        if discarded > digits.len() {
            return None;
        }
        let retained = digits.len() - discarded;
        if !digits.as_bytes()[retained..]
            .iter()
            .all(|byte| *byte == b'0')
        {
            return None;
        }
        let significant = &digits[..retained];
        if significant.is_empty() {
            Some(0)
        } else {
            significant.parse::<u64>().ok()
        }
    }
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn source_bytes(sources: &[Source]) -> Option<u64> {
    sources
        .iter()
        .try_fold(0_u64, |sum, source| sum.checked_add(source.bytes.0))
}

fn valid_relative_path(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.contains('\\')
        && value
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn check_unique_json(bytes: &[u8]) -> Result<(), StubManifestError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    UniqueSeed { depth: 0 }
        .deserialize(&mut deserializer)
        .map_err(|_| StubManifestError::Invalid)?;
    deserializer.end().map_err(|_| StubManifestError::Invalid)
}

struct UniqueSeed {
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for UniqueSeed {
    type Value = ();

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if self.depth > MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("JSON nesting limit exceeded"));
        }
        deserializer.deserialize_any(UniqueVisitor { depth: self.depth })
    }
}

struct UniqueVisitor {
    depth: usize,
}

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded JSON with unique object keys")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_string<E>(self, _: String) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<(), A::Error>
    where
        A: SeqAccess<'de>,
    {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("JSON nesting limit exceeded"));
        }
        while sequence
            .next_element_seed(UniqueSeed {
                depth: self.depth + 1,
            })?
            .is_some()
        {}
        Ok(())
    }

    fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
    where
        A: MapAccess<'de>,
    {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(serde::de::Error::custom("JSON nesting limit exceeded"));
        }
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("duplicate object key"));
            }
            map.next_value_seed(UniqueSeed {
                depth: self.depth + 1,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FunctionKindIr, ModuleIr};

    fn empty_schema() -> SchemaIr {
        SchemaIr {
            modules: vec![ModuleIr {
                name: "pkg".into(),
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
            }],
        }
    }

    fn document(schema: &SchemaIr, overloads: serde_json::Value) -> Vec<u8> {
        let encoded = serde_json::to_vec(schema).unwrap();
        serde_json::to_vec(&serde_json::json!({
            "producer_version": "0.6.0",
            "target": { "python_major": 3, "python_minor": 14, "platform": "linux" },
            "schema_identity": {
                "algorithm": ALGORITHM,
                "sha256": format!("{:x}", Sha256::digest(&encoded)),
                "bytes": encoded.len(),
            },
            "sources": [],
            "complete": true,
            "diagnostics": [],
            "overloads": overloads,
        }))
        .unwrap()
    }

    fn group(path: &str, with_kind: bool) -> serde_json::Value {
        let mut group = serde_json::json!({
            "path": path,
            "signatures": [
                { "parameters": [], "return_type": "int" },
                { "parameters": [], "return_type": "str" },
            ],
        });
        if with_kind {
            group["kind"] = serde_json::json!("Function");
        }
        group
    }

    #[test]
    fn reads_stub_manifest_and_retains_overload_groups() {
        let schema = empty_schema();
        let empty = document(&schema, serde_json::json!([]));
        let empty = read_stub_manifest(&empty, &schema).unwrap();
        assert_eq!(empty.overloads.groups(), []);

        let populated = document(&schema, serde_json::json!([group("pkg.call", true)]));
        let populated = read_stub_manifest(&populated, &schema).unwrap();
        assert_eq!(populated.overloads.groups().len(), 1);
        assert_eq!(
            populated.overloads.groups()[0].kind(),
            &FunctionKindIr::Function
        );
    }

    #[test]
    fn envelope_matches_its_frozen_schema_oracle() {
        let schema = empty_schema();
        let manifest = document(&schema, serde_json::json!([group("pkg.call", true)]));
        let envelope = serde_json::json!({
            "schema": &schema,
            "extensions": {
                "pyo3_bindgen.stub": serde_json::from_slice::<serde_json::Value>(&manifest).unwrap(),
            },
        });
        let registry = jsonschema::Registry::new()
            .add(
                "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/schema_ir.json",
                serde_json::from_str::<serde_json::Value>(include_str!(
                    "../../../schemas/schema_ir.json"
                ))
                .unwrap(),
            )
            .unwrap()
            .prepare()
            .unwrap();
        let oracle = jsonschema::options()
            .with_registry(&registry)
            .build(&serde_json::from_str(include_str!("../../../schemas/stub.json")).unwrap())
            .unwrap();
        assert!(oracle.is_valid(&envelope));
        assert!(read_stub_manifest(&manifest, &schema).is_ok());
    }

    #[test]
    fn rejects_duplicate_keys_bad_structure_and_schema_mismatch() {
        let schema = empty_schema();
        let mut bytes = document(&schema, serde_json::json!([]));
        let text = String::from_utf8(bytes).unwrap();
        let duplicate = text.replacen(
            "\"complete\":true",
            "\"complete\":true,\"complete\":true",
            1,
        );
        assert_eq!(
            read_stub_manifest(duplicate.as_bytes(), &schema),
            Err(StubManifestError::Invalid)
        );

        let bad = document(&schema, serde_json::json!([group("pkg.call", false)]));
        assert_eq!(
            read_stub_manifest(&bad, &schema),
            Err(StubManifestError::Invalid)
        );

        bytes = document(&schema, serde_json::json!([]));
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        value["schema_identity"]["sha256"] = serde_json::json!("0".repeat(64));
        bytes = serde_json::to_vec(&value).unwrap();
        assert_eq!(
            read_stub_manifest(&bytes, &schema),
            Err(StubManifestError::SchemaMismatch)
        );
    }

    #[test]
    fn validates_numeric_spellings_and_enforces_depth_and_source_caps() {
        let schema = empty_schema();
        let base = document(&schema, serde_json::json!([]));
        let text = String::from_utf8(base).unwrap();
        let bytes_len = serde_json::to_vec(&schema).unwrap().len();
        for spelling in [format!("{bytes_len}.0"), format!("{bytes_len}e0")] {
            let lexeme = text.replacen(
                &format!("\"bytes\":{bytes_len}"),
                &format!("\"bytes\":{spelling}"),
                1,
            );
            assert!(
                read_stub_manifest(lexeme.as_bytes(), &schema).is_ok(),
                "{spelling}"
            );
        }
        let fractional = text.replacen(&format!("\"bytes\":{bytes_len}"), "\"bytes\":1.5", 1);
        assert_eq!(
            read_stub_manifest(fractional.as_bytes(), &schema),
            Err(StubManifestError::Invalid)
        );
        let deep = format!(
            "{}0{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert_eq!(
            read_stub_manifest(deep.as_bytes(), &schema),
            Err(StubManifestError::Invalid)
        );

        let bytes = document(&schema, serde_json::json!([]));
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let mut sources = (0..=MAX_SOURCES)
            .map(|index| {
                serde_json::json!({
                    "path": format!("{index}.pyi"), "sha256": "0".repeat(64), "bytes": 0,
                })
            })
            .collect::<Vec<_>>();
        sources.sort_by(|left, right| left["path"].as_str().cmp(&right["path"].as_str()));
        value["sources"] = serde_json::json!(sources);
        let bytes = serde_json::to_vec(&value).unwrap();
        assert_eq!(
            read_stub_manifest(&bytes, &schema),
            Err(StubManifestError::Invalid)
        );
    }

    #[test]
    fn enforces_diagnostic_count_and_utf8_text_budgets() {
        let schema = empty_schema();
        let base = document(&schema, serde_json::json!([]));
        let base = String::from_utf8(base).unwrap();
        let record = r#"{"code":"unsupported","message":"","path":null,"line":null,"column":null}"#;
        let records = std::iter::repeat_n(record, MAX_DIAGNOSTICS + 1)
            .collect::<Vec<_>>()
            .join(",");
        let too_many = base
            .replace("\"complete\":true", "\"complete\":false")
            .replace(
                "\"diagnostics\":[]",
                &format!("\"diagnostics\":[{records}]"),
            );
        assert_eq!(
            read_stub_manifest(too_many.as_bytes(), &schema),
            Err(StubManifestError::Invalid)
        );

        let record_count = MAX_DIAGNOSTIC_TEXT_BYTES / MAX_TEXT_BYTES;
        let message = "a".repeat(MAX_TEXT_BYTES);
        let record = format!(
            "{{\"code\":\"x\",\"message\":\"{message}\",\"path\":null,\"line\":null,\"column\":null}}"
        );
        let records = std::iter::repeat_n(record.as_str(), record_count)
            .collect::<Vec<_>>()
            .join(",");
        let too_many_text_bytes = base
            .replace("\"complete\":true", "\"complete\":false")
            .replace(
                "\"diagnostics\":[]",
                &format!("\"diagnostics\":[{records}]"),
            );
        assert_eq!(
            read_stub_manifest(too_many_text_bytes.as_bytes(), &schema),
            Err(StubManifestError::Invalid)
        );
    }

    #[test]
    fn checks_schema_module_depth_before_hashing() {
        let mut schema = empty_schema();
        let mut module = schema.modules.remove(0);
        for depth in 1..MAX_MODULE_DEPTH {
            module = ModuleIr {
                name: format!("pkg.{}.m", depth),
                docstring: None,
                is_package: true,
                classes: Vec::new(),
                enums: Vec::new(),
                functions: Vec::new(),
                properties: Vec::new(),
                submodules: vec![module],
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            };
        }
        schema.modules.push(module);
        assert_eq!(check_module_depth(&schema), Ok(()));
        let bytes = document(&schema, serde_json::json!([]));
        assert!(read_stub_manifest(&bytes, &schema).is_ok());

        let mut too_deep = schema;
        let child = too_deep.modules.remove(0);
        too_deep.modules.push(ModuleIr {
            name: "pkg.too_deep".into(),
            docstring: None,
            is_package: true,
            classes: Vec::new(),
            enums: Vec::new(),
            functions: Vec::new(),
            properties: Vec::new(),
            submodules: vec![child],
            prelude: Vec::new(),
            imports: Vec::new(),
            type_vars: Vec::new(),
        });
        assert_eq!(
            check_module_depth(&too_deep),
            Err(StubManifestError::SchemaTooDeep)
        );
    }
}
