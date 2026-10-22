//! External wire-input acquisition.
//!
//! Publication owns path identity and revalidation; this module owns the JSON transport
//! edge and returns the engine's transport-neutral `SchemaIr` value.

mod capture_metadata;
pub(crate) use capture_metadata::CaptureMetadata;
mod stub_metadata;
pub(crate) use stub_metadata::StubMetadata;

use crate::outcome::{OperationCode, OperationFailure};
use pyo3_bindgen::{GenerationReport, IrArtifactOpenError, publication};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, value::RawValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::{self, Read},
};

pub(crate) const BARE_WARNING_PATH_LIMIT: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct BareWarningSummary {
    pub(crate) paths: Vec<String>,
    pub(crate) count: usize,
    pub(crate) truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExternalIrSnapshot {
    pub(crate) schema: pyo3_bindgen::SchemaIr,
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) sha256: String,
    pub(crate) byte_limit: usize,
    pub(crate) compatibility_warnings: Vec<String>,
    pub(crate) warning_summary: BareWarningSummary,
    pub(crate) capture_metadata: CaptureMetadata,
    pub(crate) stub_metadata: StubMetadata,
    pub(crate) accepted_envelope: bool,
}

/// Parse generation metadata from the accepted envelope while its original bytes remain intact.
pub(crate) fn external_ir_metadata(
    schema: &pyo3_bindgen::SchemaIr,
    raw_bytes: &[u8],
    accepted_envelope: bool,
) -> pyo3_bindgen::PyBindgenResult<Option<pyo3_bindgen::ExternalIrMetadata>> {
    accepted_envelope
        .then(|| pyo3_bindgen::ExternalIrMetadata::from_envelope_json(schema, raw_bytes))
        .transpose()
}

impl ExternalIrSnapshot {
    pub(crate) fn warnings(&self) -> &[String] {
        &self.compatibility_warnings
    }
}

#[derive(Debug)]
pub(crate) enum ExternalIrInputError {
    Read(io::Error),
    TooLarge { limit: usize },
    Parse(serde_json::Error),
    UnknownField { path: String },
    InvalidEnvelope { reason: String },
    BareWarningPolicy { path: String },
}

impl ExternalIrInputError {
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::Read(_) => "ir_read_failed",
            Self::TooLarge { .. } => "ir_input_too_large",
            Self::Parse(_) => "ir_parse_failed",
            Self::UnknownField { .. } => "ir_unknown_field",
            Self::InvalidEnvelope { .. } => "ir_invalid_envelope",
            Self::BareWarningPolicy { .. } => "warning_policy",
        }
    }

    fn report_path(&self) -> Option<String> {
        match self {
            Self::UnknownField { path } | Self::BareWarningPolicy { path } => Some(path.clone()),
            Self::Read(_)
            | Self::TooLarge { .. }
            | Self::Parse(_)
            | Self::InvalidEnvelope { .. } => None,
        }
    }
}

impl fmt::Display for ExternalIrInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(formatter, "failed to read external IR: {error}"),
            Self::TooLarge { limit } => {
                write!(
                    formatter,
                    "external IR exceeds the configured limit of {limit} bytes"
                )
            }
            Self::Parse(error) => write!(formatter, "failed to parse external IR: {error}"),
            Self::UnknownField { path } => {
                write!(formatter, "unknown field in current external IR at {path}")
            }
            Self::InvalidEnvelope { reason } => {
                write!(formatter, "invalid external IR envelope: {reason}")
            }
            Self::BareWarningPolicy { path } => write!(
                formatter,
                "bare external IR contains an unknown field at {path}, but --deny-warnings is set"
            ),
        }
    }
}

impl std::error::Error for ExternalIrInputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Read(error) = self {
            return Some(error);
        }
        if let Self::Parse(error) = self {
            return Some(error);
        }
        None
    }
}

#[cfg(test)]
pub(crate) fn read_external_ir_snapshot<R: Read>(
    reader: R,
    limit: usize,
) -> Result<ExternalIrSnapshot, ExternalIrInputError> {
    read_external_ir_snapshot_with_policy(reader, limit, false)
}

fn read_external_ir_snapshot_with_policy<R: Read>(
    reader: R,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrInputError> {
    let mut raw_bytes = Vec::new();
    reader
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut raw_bytes)
        .map_err(ExternalIrInputError::Read)?;
    if raw_bytes.len() > limit {
        return Err(ExternalIrInputError::TooLarge { limit });
    }

    let (schema, warning_summary, capture_metadata, stub_metadata, accepted_envelope) =
        decode_wire_document(&raw_bytes, deny_warnings)?;
    let digest = Sha256::digest(&raw_bytes);
    let sha256 = format!("sha256:{digest:x}");

    Ok(ExternalIrSnapshot {
        schema,
        raw_bytes,
        sha256,
        byte_limit: limit,
        compatibility_warnings: warning_summary.paths.clone(),
        warning_summary,
        capture_metadata,
        stub_metadata,
        accepted_envelope,
    })
}

fn decode_wire_document(
    raw_bytes: &[u8],
    deny_warnings: bool,
) -> Result<
    (
        pyo3_bindgen::SchemaIr,
        BareWarningSummary,
        CaptureMetadata,
        StubMetadata,
        bool,
    ),
    ExternalIrInputError,
> {
    let mut document =
        serde_json::from_slice::<Value>(raw_bytes).map_err(ExternalIrInputError::Parse)?;
    let Some(object) = document.as_object() else {
        return decode_bare_schema(raw_bytes, deny_warnings);
    };

    // Preserve raw root-value fields and duplicate keys so envelope extension payloads
    // keep their exact source spelling while `Value` handles strict schema validation.
    let raw_object: UniqueRawMap =
        serde_json::from_slice(raw_bytes).map_err(ExternalIrInputError::Parse)?;

    // A bare `SchemaIr` accepts and warns on arbitrary root fields when no root
    // `"schema"` wrapper is present.
    let (Some(schema), Some(schema_raw)) = (object.get("schema"), raw_object.fields.get("schema"))
    else {
        return decode_bare_schema(raw_bytes, deny_warnings);
    };
    if raw_object.duplicates.contains("schema") {
        return Err(ExternalIrInputError::InvalidEnvelope {
            reason: "envelope discriminator or schema field is duplicated".to_owned(),
        });
    }

    reject_unknown_fields(object, "", &["schema", "extensions"])?;

    if object
        .get("extensions")
        .is_some_and(|extensions| !extensions.is_object())
    {
        return Err(ExternalIrInputError::InvalidEnvelope {
            reason: "`extensions` must be an object".to_owned(),
        });
    }

    // `Value` keeps the last of repeated keys, so reject them before the schema is read.
    reject_duplicate_keys(schema_raw.get().as_bytes(), "/schema")?;
    validate_current_schema(schema, "schema")?;
    let schema = document
        .get_mut("schema")
        .map(Value::take)
        .expect("the envelope schema field was matched above");
    let schema = serde_json::from_value(schema).map_err(ExternalIrInputError::Parse)?;
    let raw_extensions = raw_object.fields.get("extensions").map(Box::as_ref);
    let duplicate_extensions = raw_object.duplicates.contains("extensions");
    let duplicate_capture = raw_extensions.is_some_and(|extensions| {
        let Ok(extensions) = serde_json::from_str::<UniqueRawMap>(extensions.get()) else {
            return false;
        };
        extensions.duplicates.contains("pyo3_bindgen.capture")
            || extensions
                .fields
                .get("pyo3_bindgen.capture")
                .is_some_and(|raw| has_duplicate_keys(raw).unwrap_or(true))
    });
    let capture_metadata = if duplicate_extensions || duplicate_capture {
        CaptureMetadata::Invalid
    } else {
        CaptureMetadata::read(raw_extensions, &schema)
    };
    let stub_metadata = if duplicate_extensions {
        StubMetadata::Invalid
    } else {
        StubMetadata::read(raw_extensions, &schema)
    };
    Ok((
        schema,
        BareWarningSummary::default(),
        capture_metadata,
        stub_metadata,
        true,
    ))
}

pub(super) fn has_duplicate_keys(raw: &RawValue) -> Result<bool, serde_json::Error> {
    first_duplicate_key(raw.get().as_bytes(), "").map(|pointer| pointer.is_some())
}

/// Fail as a parse error when any object in `raw_bytes` repeats a key.
fn reject_duplicate_keys(raw_bytes: &[u8], base: &str) -> Result<(), ExternalIrInputError> {
    match first_duplicate_key(raw_bytes, base).map_err(ExternalIrInputError::Parse)? {
        Some(pointer) => Err(ExternalIrInputError::Parse(serde::de::Error::custom(
            format_args!("duplicate object key at JSON pointer {pointer}"),
        ))),
        None => Ok(()),
    }
}

/// Return the RFC 6901 pointer, prefixed by `base`, of the first repeated object key.
///
/// The scan checks syntax without building values, so it is independent of how
/// `serde_json` represents numbers in the active feature set.
fn first_duplicate_key(raw_bytes: &[u8], base: &str) -> Result<Option<String>, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_slice(raw_bytes);
    let mut scan = DuplicateKeyScan {
        pointer: base.to_owned(),
        first: None,
    };
    DuplicateKeySeed(&mut scan).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(scan.first)
}

struct DuplicateKeyScan {
    pointer: String,
    first: Option<String>,
}

struct DuplicateKeySeed<'scan>(&'scan mut DuplicateKeyScan);

impl<'de> DeserializeSeed<'de> for DuplicateKeySeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for DuplicateKeySeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            let parent = self.0.pointer.len();
            self.0.pointer.push('/');
            self.0
                .pointer
                .push_str(&key.replace('~', "~0").replace('/', "~1"));
            if !keys.insert(key) && self.0.first.is_none() {
                self.0.first = Some(self.0.pointer.clone());
            }
            map.next_value_seed(DuplicateKeySeed(&mut *self.0))?;
            self.0.pointer.truncate(parent);
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        let mut index = 0_usize;
        loop {
            let parent = self.0.pointer.len();
            self.0.pointer.push('/');
            self.0.pointer.push_str(&index.to_string());
            let element = sequence.next_element_seed(DuplicateKeySeed(&mut *self.0))?;
            self.0.pointer.truncate(parent);
            if element.is_none() {
                return Ok(());
            }
            index += 1;
        }
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
        Ok(())
    }
}

pub(super) struct UniqueRawMap {
    fields: BTreeMap<String, Box<RawValue>>,
    duplicates: BTreeSet<String>,
}

impl<'de> Deserialize<'de> for UniqueRawMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueRawMapVisitor;

        impl<'de> Visitor<'de> for UniqueRawMapVisitor {
            type Value = UniqueRawMap;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with unique property names")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                let mut duplicates = BTreeSet::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    match fields.entry(key) {
                        std::collections::btree_map::Entry::Occupied(mut entry) => {
                            duplicates.insert(entry.key().clone());
                            entry.insert(value);
                        }
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(value);
                        }
                    }
                }
                Ok(UniqueRawMap { fields, duplicates })
            }
        }

        deserializer.deserialize_map(UniqueRawMapVisitor)
    }
}

/// Interpret a JSON number using JSON Schema's mathematical `integer` semantics.
///
/// `1`, `1.0`, and `1e0` are the same integer in JSON Schema. `serde_json::Number::as_u64`
/// deliberately preserves lexical representation and therefore rejects the latter two;
/// normalize the decimal/exponent form exactly instead of rounding through `f64`.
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

fn decode_bare_schema(
    raw_bytes: &[u8],
    deny_warnings: bool,
) -> Result<
    (
        pyo3_bindgen::SchemaIr,
        BareWarningSummary,
        CaptureMetadata,
        StubMetadata,
        bool,
    ),
    ExternalIrInputError,
> {
    reject_duplicate_keys(raw_bytes, "")?;
    let mut deserializer = serde_json::Deserializer::from_slice(raw_bytes);
    let mut warnings = BareWarningSummary::default();
    let mut first_warning = None;
    let schema = serde_ignored::deserialize(&mut deserializer, |path| {
        warnings.count = warnings.count.saturating_add(1);
        if deny_warnings {
            if first_warning.is_none() {
                first_warning = Some(path.to_string());
            }
        } else if warnings.paths.len() < BARE_WARNING_PATH_LIMIT {
            warnings.paths.push(path.to_string());
        }
    })
    .map_err(ExternalIrInputError::Parse)?;
    deserializer.end().map_err(ExternalIrInputError::Parse)?;
    if let Some(path) = first_warning {
        return Err(ExternalIrInputError::BareWarningPolicy { path });
    }
    warnings.truncated = warnings.count > warnings.paths.len();
    Ok((
        schema,
        warnings,
        CaptureMetadata::Absent,
        StubMetadata::Absent,
        false,
    ))
}

fn reject_unknown_fields(
    object: &serde_json::Map<String, Value>,
    parent_path: &str,
    allowed: &[&str],
) -> Result<(), ExternalIrInputError> {
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if let Some(key) = keys.into_iter().find(|key| !allowed.contains(key)) {
        return Err(ExternalIrInputError::UnknownField {
            path: qualified_path(parent_path, key),
        });
    }
    Ok(())
}

fn qualified_path(parent_path: &str, child: impl fmt::Display) -> String {
    if parent_path.is_empty() {
        child.to_string()
    } else {
        format!("{parent_path}.{child}")
    }
}

fn validate_current_schema(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["modules"])?;
    if let Some(modules) = object.get("modules").and_then(Value::as_array) {
        for (index, module) in modules.iter().enumerate() {
            validate_module(module, &qualified_path(path, format!("modules.{index}")))?;
        }
    }
    Ok(())
}

fn validate_module(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(
        object,
        path,
        &[
            "name",
            "docstring",
            "is_package",
            "classes",
            "enums",
            "functions",
            "properties",
            "submodules",
            "prelude",
            "imports",
            "type_vars",
        ],
    )?;
    if let Some(classes) = object.get("classes").and_then(Value::as_array) {
        for (index, class) in classes.iter().enumerate() {
            validate_class(class, &qualified_path(path, format!("classes.{index}")))?;
        }
    }
    if let Some(enums) = object.get("enums").and_then(Value::as_array) {
        for (index, enum_value) in enums.iter().enumerate() {
            validate_enum(enum_value, &qualified_path(path, format!("enums.{index}")))?;
        }
    }
    if let Some(functions) = object.get("functions").and_then(Value::as_array) {
        for (index, function) in functions.iter().enumerate() {
            validate_function(
                function,
                &qualified_path(path, format!("functions.{index}")),
            )?;
        }
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_array) {
        for (index, property) in properties.iter().enumerate() {
            validate_property(
                property,
                &qualified_path(path, format!("properties.{index}")),
            )?;
        }
    }
    if let Some(submodules) = object.get("submodules").and_then(Value::as_array) {
        for (index, submodule) in submodules.iter().enumerate() {
            validate_module(
                submodule,
                &qualified_path(path, format!("submodules.{index}")),
            )?;
        }
    }
    if let Some(imports) = object.get("imports").and_then(Value::as_array) {
        for (index, import) in imports.iter().enumerate() {
            validate_import(import, &qualified_path(path, format!("imports.{index}")))?;
        }
    }
    Ok(())
}

fn validate_class(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(
        object,
        path,
        &["name", "base_classes", "docstring", "methods", "properties"],
    )?;
    if let Some(methods) = object.get("methods").and_then(Value::as_array) {
        for (index, method) in methods.iter().enumerate() {
            validate_function(method, &qualified_path(path, format!("methods.{index}")))?;
        }
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_array) {
        for (index, property) in properties.iter().enumerate() {
            validate_property(
                property,
                &qualified_path(path, format!("properties.{index}")),
            )?;
        }
    }
    Ok(())
}

fn validate_function(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(
        object,
        path,
        &["name", "kind", "params", "return_type", "docstring"],
    )?;
    if let Some(kind) = object.get("kind") {
        validate_function_kind(kind, &qualified_path(path, "kind"))?;
    }
    if let Some(params) = object.get("params").and_then(Value::as_array) {
        for (index, parameter) in params.iter().enumerate() {
            validate_parameter(parameter, &qualified_path(path, format!("params.{index}")))?;
        }
    }
    Ok(())
}

fn validate_function_kind(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["Method"])?;
    if let Some(method) = object.get("Method") {
        if let Some(method_object) = method.as_object() {
            reject_unknown_fields(
                method_object,
                &qualified_path(path, "Method"),
                &["method_type"],
            )?;
        }
    }
    Ok(())
}

fn validate_parameter(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["name", "kind", "annotation", "has_default"])
}

fn validate_property(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(
        object,
        path,
        &[
            "name",
            "py_type",
            "setter_type",
            "readonly",
            "docstring",
            "setter_docstring",
        ],
    )
}

fn validate_enum(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(
        object,
        path,
        &[
            "name",
            "kind",
            "variants",
            "aliases",
            "docstring",
            "is_flag",
            "is_open",
            "string_backed",
            "plain_mirror",
        ],
    )?;
    if let Some(variants) = object.get("variants").and_then(Value::as_array) {
        for (index, variant) in variants.iter().enumerate() {
            validate_enum_variant(variant, &qualified_path(path, format!("variants.{index}")))?;
        }
    }
    if let Some(aliases) = object.get("aliases").and_then(Value::as_array) {
        for (index, alias) in aliases.iter().enumerate() {
            validate_enum_alias(alias, &qualified_path(path, format!("aliases.{index}")))?;
        }
    }
    Ok(())
}

fn validate_enum_variant(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["py_name", "value_repr"])
}

fn validate_enum_alias(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["py_name", "target_py_name", "value_repr"])
}

fn validate_import(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    reject_unknown_fields(object, path, &["origin", "target"])
}

pub(crate) struct ExternalIrLoadFailure {
    pub(crate) operation: OperationFailure,
    pub(crate) report: Box<GenerationReport>,
}

fn external_ir_failure(
    operation_code: OperationCode,
    diagnostic_code: &'static str,
    path: Option<String>,
    message: String,
) -> ExternalIrLoadFailure {
    let mut report = GenerationReport::empty();
    report.push_error(diagnostic_code, path, message.clone());
    ExternalIrLoadFailure {
        operation: OperationFailure::new(operation_code, message),
        report: Box::new(report),
    }
}

/// The shared transport needs only the facade's captured target and guarded open.
pub(crate) trait IrInputSession {
    fn ir_target(&self) -> Option<publication::IrTarget>;
    fn revalidate(&self) -> Result<(), String>;
    fn open_ir(&self) -> Result<std::fs::File, IrArtifactOpenError>;
}

impl IrInputSession for publication::Session {
    fn ir_target(&self) -> Option<publication::IrTarget> {
        self.ir_target()
    }
    fn revalidate(&self) -> Result<(), String> {
        self.revalidate()
    }
    fn open_ir(&self) -> Result<std::fs::File, IrArtifactOpenError> {
        self.open_ir()
    }
}

#[cfg(test)]
pub(crate) fn external_ir_open_failure(
    publication: &mut publication::Session,
    error: IrArtifactOpenError,
) -> ExternalIrLoadFailure {
    let failure = ir_open_failure(publication, error);
    publication.publish_report_recovery(&failure.report);
    failure
}

fn ir_open_failure(
    publication: &impl IrInputSession,
    error: IrArtifactOpenError,
) -> ExternalIrLoadFailure {
    let (operation_code, diagnostic_code) = match &error {
        IrArtifactOpenError::NoPath | IrArtifactOpenError::Read(_) => {
            (OperationCode::InputReadFailed, "ir_read_failed")
        }
        IrArtifactOpenError::Revalidation(_) => (
            OperationCode::ArtifactRevalidationFailed,
            "artifact_revalidation_failed",
        ),
    };
    external_ir_failure(
        operation_code,
        diagnostic_code,
        None,
        format!(
            "Failed to read IR file {}: {error}",
            publication.ir_target().map_or_else(
                || "<unspecified>".to_owned(),
                |target| target.requested_path().display().to_string()
            )
        ),
    )
}

pub(crate) fn load_external_schema_snapshot(
    publication: &mut publication::Session,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrLoadFailure> {
    let result = read_external_schema_snapshot_with_policy(publication, limit, deny_warnings);
    if let Err(failure) = &result {
        publication.publish_report_recovery(&failure.report);
    }
    result
}

pub(crate) fn read_external_schema_snapshot_with_policy(
    publication: &impl IrInputSession,
    limit: usize,
    deny_warnings: bool,
) -> Result<ExternalIrSnapshot, ExternalIrLoadFailure> {
    let Some(ir_target) = publication.ir_target() else {
        let message = "publication request has no IR path".to_owned();
        return Err(external_ir_failure(
            OperationCode::InputReadFailed,
            "ir_read_failed",
            None,
            message,
        ));
    };
    let ir_path = ir_target.requested_path().to_owned();
    let was_present_at_snapshot = ir_target.was_present_at_snapshot();
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.ir.read",
        path = %ir_path.display(),
    );
    let _entered = span.enter();

    if let Err(error) = publication.revalidate() {
        let operation_code = match std::fs::metadata(&ir_path) {
            Err(error)
                if !was_present_at_snapshot
                    && matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
            {
                OperationCode::InputReadFailed
            }
            _ => OperationCode::ArtifactRevalidationFailed,
        };
        let diagnostic_code = if operation_code == OperationCode::InputReadFailed {
            "ir_read_failed"
        } else {
            "artifact_revalidation_failed"
        };
        let message = format!("Failed to read IR file {}: {error}", ir_path.display());
        return Err(external_ir_failure(
            operation_code,
            diagnostic_code,
            None,
            message,
        ));
    }
    let ir_file = publication
        .open_ir()
        .map_err(|error| ir_open_failure(publication, error))?;
    if let Err(error) = publication.revalidate() {
        let message = format!("Failed to read IR file {}: {error}", ir_path.display());
        return Err(external_ir_failure(
            OperationCode::ArtifactRevalidationFailed,
            "artifact_revalidation_failed",
            None,
            message,
        ));
    }

    let absolute_path = ir_path;
    let snapshot =
        read_external_ir_snapshot_with_policy(ir_file, limit, deny_warnings).map_err(|error| {
            let (operation_code, diagnostic_code, path, message) = match error {
                ExternalIrInputError::Read(error) => (
                    OperationCode::InputReadFailed,
                    "ir_read_failed",
                    None,
                    format!(
                        "Failed to read IR file {}: {error}",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::TooLarge { limit } => (
                    OperationCode::InputLimitExceeded,
                    "ir_input_too_large",
                    None,
                    format!(
                        "IR file {} exceeds the configured limit of {limit} bytes",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::Parse(error) => (
                    OperationCode::InputParseFailed,
                    "ir_parse_failed",
                    None,
                    format!(
                        "Failed to parse IR file {}: {error}",
                        absolute_path.display()
                    ),
                ),
                ExternalIrInputError::BareWarningPolicy { path } => (
                    OperationCode::WarningPolicyFailed,
                    "warning_policy",
                    Some(path),
                    "bare external IR contains unknown fields, but --deny-warnings is set"
                        .to_owned(),
                ),
                error => {
                    let code = error.code();
                    let path = error.report_path();
                    (
                        OperationCode::InputContractFailed,
                        code,
                        path,
                        format!(
                            "Failed to decode IR file {}: {error}",
                            absolute_path.display()
                        ),
                    )
                }
            };
            external_ir_failure(operation_code, diagnostic_code, path, message)
        })?;
    for path in snapshot.warnings() {
        tracing::warn!(
            code = "ir_bare_unknown_field",
            path = %path,
            "bare external IR contains an unknown field"
        );
    }
    snapshot.capture_metadata.emit_events();
    snapshot.stub_metadata.emit_events();
    tracing::debug!(
        bytes = snapshot.raw_bytes.len(),
        sha256 = %snapshot.sha256,
        "external IR read"
    );

    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const VALID_IR: &[u8] = b"{\"modules\":[]}\n";

    fn envelope(schema: Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": schema,
            "extensions": {},
        }))
        .unwrap()
    }

    #[test]
    fn bare_decode_is_byte_equivalent_and_authoritative() {
        let raw_bytes = br#"{"modules":[]}
"#
        .to_vec();

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes.clone()), raw_bytes.len())
            .expect("bare IR input should decode");

        assert_eq!(snapshot.raw_bytes, raw_bytes);
        assert_eq!(snapshot.schema, serde_json::from_slice(&raw_bytes).unwrap());
        assert_eq!((snapshot.warnings()).len(), 0);
    }

    #[test]
    fn bare_unknown_nested_field_returns_path_qualified_warning() {
        let raw_bytes = br#"{
            "modules": [{
                "name": "mymod",
                "is_package": false,
                "classes": [{
                    "name": "mymod.MyClass",
                    "bare_typo": true
                }]
            }]
        }"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("bare unknown fields remain compatible");

        assert_eq!(
            snapshot.warnings(),
            ["modules.0.classes.0.bare_typo".to_owned()]
        );
    }

    #[test]
    fn bare_unknown_field_warnings_retain_a_bounded_prefix_and_an_exact_count() {
        let unknown_fields = (0..(BARE_WARNING_PATH_LIMIT + 17))
            .map(|index| format!(r#""bare_{index}":true"#))
            .collect::<Vec<_>>()
            .join(",");
        let raw_bytes = format!(r#"{{"modules":[],{unknown_fields}}}"#);

        let snapshot =
            read_external_ir_snapshot(Cursor::new(raw_bytes.as_bytes()), raw_bytes.len())
                .expect("bare unknown fields beyond the retention cap remain compatible");

        let summary = &snapshot.warning_summary;
        assert_eq!(summary.count, BARE_WARNING_PATH_LIMIT + 17);
        assert_eq!(summary.paths.len(), BARE_WARNING_PATH_LIMIT);
        assert!(summary.truncated);
        assert_eq!(summary.paths[0], "bare_0");
        assert_eq!(snapshot.warnings().len(), BARE_WARNING_PATH_LIMIT);
    }

    #[test]
    fn deny_warnings_stops_bare_input_before_generation() {
        let raw_bytes = br#"{"modules":[],"bare_typo":true}"#;

        let error =
            read_external_ir_snapshot_with_policy(Cursor::new(raw_bytes), raw_bytes.len(), true)
                .expect_err("deny-warnings must reject bare input during decoding");

        assert!(matches!(
            error,
            ExternalIrInputError::BareWarningPolicy { ref path }
                if path == "bare_typo"
        ));
    }

    #[test]
    fn bare_extensions_metadata_does_not_claim_the_envelope() {
        let raw_bytes = br#"{
            "modules": [],
            "extensions": "producer-metadata"
        }"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("a bare unknown field named extensions remains compatible");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert_eq!(snapshot.warnings(), ["extensions".to_owned()]);
    }

    fn duplicate_key_error(raw_bytes: &[u8]) -> String {
        let error = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect_err("repeated object keys must be rejected");
        assert_eq!(error.code(), "ir_parse_failed");
        assert!(matches!(error, ExternalIrInputError::Parse(_)));
        error.to_string()
    }

    #[test]
    fn envelope_rejects_duplicate_keys_at_every_schema_depth() {
        let class = br#"{"schema":{"modules":[{"name":"m","is_package":false,
            "classes":[{"name":"m.A","name":"m.B"}]}]},"extensions":{}}"#;
        assert!(
            duplicate_key_error(class)
                .contains("duplicate object key at JSON pointer /schema/modules/0/classes/0/name")
        );

        let parameter = br#"{"schema":{"modules":[{"name":"m","is_package":false,
            "functions":[{"name":"m.f","kind":"function","params":[{"name":"a","kind":"positional_or_keyword","name":"b"}]}]}]}}"#;
        assert!(duplicate_key_error(parameter).contains(
            "duplicate object key at JSON pointer /schema/modules/0/functions/0/params/0/name"
        ));

        let schema_root = br#"{"schema":{"modules":[],"modules":[]}}"#;
        assert!(
            duplicate_key_error(schema_root)
                .contains("duplicate object key at JSON pointer /schema/modules")
        );

        let escaped = br#"{"schema":{"modules":[{"a/b~c":1,"a/b~c":2}]}}"#;
        assert!(
            duplicate_key_error(escaped)
                .contains("duplicate object key at JSON pointer /schema/modules/0/a~1b~0c")
        );

        // The parser's nesting limit applies before any key check, in both input forms.
        let deep = format!("{}{{\"k\":1,\"k\":2}}{}", "[".repeat(200), "]".repeat(200));
        for document in [
            format!(r#"{{"schema":{{"modules":{deep}}}}}"#),
            format!(r#"{{"modules":{deep}}}"#),
        ] {
            let error = read_external_ir_snapshot(Cursor::new(document.as_bytes()), document.len())
                .expect_err("over-deep input must be rejected");
            assert_eq!(error.code(), "ir_parse_failed");
            assert!(error.to_string().contains("recursion limit"), "{error}");
        }
    }

    #[test]
    fn bare_form_rejects_duplicate_keys_at_every_depth() {
        let nested = br#"{"modules":[{"name":"m","is_package":false,"is_package":true}]}"#;
        assert!(
            duplicate_key_error(nested)
                .contains("duplicate object key at JSON pointer /modules/0/is_package")
        );

        let ignored = br#"{"modules":[],"producer":{"tag":1,"tag":2}}"#;
        assert!(
            duplicate_key_error(ignored)
                .contains("duplicate object key at JSON pointer /producer/tag")
        );
    }

    #[test]
    fn envelope_extensions_keep_their_namespace_owned_duplicate_handling() {
        let raw_bytes = br#"{"schema":{"modules":[]},
            "extensions":{"vendor.example":{"tag":1,"tag":2}}}"#;

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), raw_bytes.len())
            .expect("foreign extension payloads are opaque to schema decoding");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert!(snapshot.accepted_envelope);
    }

    #[test]
    fn envelope_rejects_unknown_fields_inside_schema() {
        let schema = serde_json::json!({
            "modules": [{
                "name": "mymod",
                "is_package": false,
                "envelope_typo": true
            }]
        });
        let raw_bytes = envelope(schema);

        let error = read_external_ir_snapshot(Cursor::new(raw_bytes), usize::MAX)
            .expect_err("envelope must reject unknown schema fields");

        assert_eq!(error.code(), "ir_unknown_field");
        assert!(matches!(
            error,
            ExternalIrInputError::UnknownField { path }
                if path == "schema.modules.0.envelope_typo"
        ));
    }

    #[test]
    fn envelope_accepts_arbitrary_extension_values() {
        let raw_bytes = serde_json::to_vec(&serde_json::json!({
            "schema": {"modules": []},
            "extensions": {
                "producer": {
                    "nested": [null, true, {"unknown": "is allowed here"}]
                }
            }
        }))
        .unwrap();

        let snapshot = read_external_ir_snapshot(Cursor::new(raw_bytes), usize::MAX)
            .expect("extension values are intentionally unconstrained");

        assert_eq!(snapshot.schema.modules.len(), 0);
        assert_eq!((snapshot.warnings()).len(), 0);
    }

    #[test]
    fn envelope_and_bare_decode_to_equal_schemas() {
        let bare = serde_json::json!({
            "modules": [{"name": "mymod", "is_package": false}]
        });
        let bare_bytes = serde_json::to_vec(&bare).unwrap();
        let envelope_bytes = envelope(bare);

        let bare_snapshot = read_external_ir_snapshot(Cursor::new(bare_bytes), usize::MAX).unwrap();
        let envelope_snapshot =
            read_external_ir_snapshot(Cursor::new(envelope_bytes), usize::MAX).unwrap();

        assert_eq!(bare_snapshot.schema, envelope_snapshot.schema);
    }

    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum GenerationExpectation {
        Accepted,
        TypedCodegenError,
        NotReached,
    }

    #[derive(Debug, serde::Deserialize)]
    struct ExternalIrConformanceCase {
        name: String,
        raw: String,
        schema_valid: bool,
        cli_accepts: bool,
        cli_error_code: Option<String>,
        dto_accepts: bool,
        schema_dto_accepts: bool,
        generation_expectation: GenerationExpectation,
        warning_paths: Vec<String>,
    }

    #[test]
    fn external_ir_hand_authored_corpus_cross_checks_schema_cli_and_dto() {
        let checked_schema: Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schemas/schema_ir.json"
        )))
        .expect("checked external IR schema is JSON");
        let validator = jsonschema::draft202012::new(&checked_schema)
            .expect("checked external IR schema should compile independently");
        let cases: Vec<ExternalIrConformanceCase> = serde_json::from_str(include_str!(
            "../tests/fixtures/external_ir_conformance.json"
        ))
        .expect("external IR conformance fixture is JSON");
        assert!(
            cases.len() >= 8,
            "the conformance corpus should cover envelope, bare, and DTO boundaries"
        );
        assert!(
            cases.iter().any(|case| {
                case.cli_accepts
                    && matches!(
                        &case.generation_expectation,
                        GenerationExpectation::TypedCodegenError
                    )
            }),
            "the conformance corpus must exercise a CLI-accepted semantic generation rejection"
        );

        for case in cases {
            let raw_value: Value = serde_json::from_str(&case.raw)
                .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", case.name));
            assert_eq!(
                validator.is_valid(&raw_value),
                case.schema_valid,
                "checked schema result differs for {}",
                case.name
            );

            let cli_result =
                read_external_ir_snapshot(Cursor::new(case.raw.as_bytes()), case.raw.len());
            let decoded_schema = match (case.cli_accepts, case.cli_error_code.as_deref()) {
                (true, None) => {
                    let snapshot = cli_result
                        .unwrap_or_else(|error| panic!("{} should decode: {error}", case.name));
                    assert_eq!(snapshot.raw_bytes, case.raw.as_bytes(), "{}", case.name);
                    assert_eq!(snapshot.warnings(), case.warning_paths, "{}", case.name);
                    Some(snapshot.schema)
                }
                (false, Some(expected_code)) => {
                    let error = cli_result
                        .expect_err("a rejected corpus case must fail in the CLI decoder");
                    assert_eq!(error.code(), expected_code, "{}", case.name);
                    assert!(case.warning_paths.is_empty(), "{}", case.name);
                    None
                }
                (true, Some(_)) | (false, None) => {
                    panic!("{} has an inconsistent CLI expectation", case.name)
                }
            };

            // Envelope documents wrap `schema`; bare documents are bare SchemaIr values.
            // Keep this full-document DTO result distinct from the inner schema payload below.
            let dto_result = serde_json::from_str::<pyo3_bindgen::SchemaIr>(&case.raw);
            assert_eq!(
                dto_result.is_ok(),
                case.dto_accepts,
                "public SchemaIr DTO result differs for {}",
                case.name
            );

            let schema_dto_result = raw_value.get("schema").map_or_else(
                || serde_json::from_str::<pyo3_bindgen::SchemaIr>(&case.raw),
                |schema| serde_json::from_value::<pyo3_bindgen::SchemaIr>(schema.clone()),
            );
            assert_eq!(
                schema_dto_result.is_ok(),
                case.schema_dto_accepts,
                "inner SchemaIr DTO result differs for {}",
                case.name
            );

            match (decoded_schema, case.generation_expectation) {
                (Some(schema), GenerationExpectation::Accepted) => {
                    let generation_result = pyo3_bindgen::Codegen::default()
                        .modules_from_ir(schema)
                        .expect("CLI-accepted SchemaIr must register with Codegen")
                        .generate();
                    assert!(
                        generation_result.is_ok(),
                        "CLI-accepted semantically valid SchemaIr must generate for {}: {:?}",
                        case.name,
                        generation_result
                    );
                }
                (Some(schema), GenerationExpectation::TypedCodegenError) => {
                    let error = pyo3_bindgen::Codegen::default()
                        .modules_from_ir(schema)
                        .expect("CLI-accepted SchemaIr must register with Codegen")
                        .generate()
                        .expect_err("the semantic-invalid case must fail at terminal generation");
                    assert!(
                        matches!(
                            &error,
                            pyo3_bindgen::PyBindgenError::CodegenError(message)
                                if message.contains("does not resolve to a class in external IR")
                        ),
                        "semantic-invalid case must preserve the typed CodegenError: {error:?}"
                    );
                }
                (None, GenerationExpectation::NotReached) => {}
                (Some(_), GenerationExpectation::NotReached)
                | (
                    None,
                    GenerationExpectation::Accepted | GenerationExpectation::TypedCodegenError,
                ) => {
                    panic!("{} has an inconsistent generation expectation", case.name)
                }
            }
        }
    }

    #[test]
    fn external_ir_snapshot_accepts_input_at_exact_limit() {
        let snapshot = read_external_ir_snapshot(Cursor::new(VALID_IR), VALID_IR.len())
            .expect("input at the configured limit should succeed");

        assert_eq!(snapshot.raw_bytes, VALID_IR);
        assert_eq!(snapshot.byte_limit, VALID_IR.len());
    }

    #[test]
    fn external_ir_snapshot_rejects_input_over_limit_with_typed_error() {
        let limit = VALID_IR.len();
        let oversized = [VALID_IR, b" "].concat();

        let error = read_external_ir_snapshot(Cursor::new(oversized), limit)
            .expect_err("input over the configured limit should fail");

        assert!(matches!(
            error,
            ExternalIrInputError::TooLarge { limit: error_limit } if error_limit == limit
        ));
    }

    #[test]
    fn external_ir_snapshot_hash_is_exact_lowercase_sha256() {
        let snapshot = read_external_ir_snapshot(Cursor::new(VALID_IR), VALID_IR.len()).unwrap();

        assert_eq!(
            snapshot.sha256,
            "sha256:4489b472b977b07cbc2d63195abc8d4842e592bdeeac2aadb2ddf59805a19ce0"
        );
    }

    #[test]
    fn external_ir_snapshot_parses_and_hashes_the_retained_owned_bytes() {
        let raw_bytes = VALID_IR.to_vec();
        let snapshot =
            read_external_ir_snapshot(Cursor::new(raw_bytes.clone()), raw_bytes.len()).unwrap();

        assert_eq!(snapshot.raw_bytes, raw_bytes);
        assert_eq!(
            snapshot.schema,
            serde_json::from_slice(&snapshot.raw_bytes).unwrap()
        );
        assert_eq!(snapshot.sha256.len(), "sha256:".len() + 64);
        assert!(
            snapshot.sha256[7..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        );
        assert_eq!(
            snapshot.sha256,
            "sha256:4489b472b977b07cbc2d63195abc8d4842e592bdeeac2aadb2ddf59805a19ce0"
        );
    }

    #[cfg(unix)]
    #[test]
    fn same_inode_rewrites_during_and_after_read_cannot_change_captured_bytes() {
        use std::{
            fs::{self, File, OpenOptions},
            io::Write,
            os::unix::fs::MetadataExt,
            path::PathBuf,
        };

        struct RewriteDuringRead {
            file: File,
            path: PathBuf,
            replacement: &'static [u8],
            first_chunk: usize,
            rewritten: bool,
        }

        impl Read for RewriteDuringRead {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.rewritten {
                    let count = self.first_chunk.min(buffer.len());
                    let read = self.file.read(&mut buffer[..count])?;
                    let mut replacement = OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&self.path)?;
                    replacement.write_all(self.replacement)?;
                    replacement.sync_all()?;
                    self.rewritten = true;
                    return Ok(read);
                }
                self.file.read(buffer)
            }
        }

        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_same_inode_snapshot_{}_{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("unnamed")
        ));
        let original = b"{\"modules\":[],\"padding\":\"old\"}\n";
        let during_rewrite = b"{\"modules\":[],\"padding\":\"new\"}\n";
        let after_rewrite = b"{\"modules\":[],\"padding\":\"end\"}\n";
        fs::write(&path, original).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        let first_chunk = original
            .iter()
            .position(|byte| *byte == b'o')
            .expect("fixture contains the old value");

        let snapshot = read_external_ir_snapshot(
            RewriteDuringRead {
                file: File::open(&path).unwrap(),
                path: path.clone(),
                replacement: during_rewrite,
                first_chunk,
                rewritten: false,
            },
            original.len(),
        )
        .unwrap();

        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(snapshot.raw_bytes, during_rewrite);
        assert_eq!(
            snapshot.sha256,
            "sha256:795a690c6b0321f6c0bb75e4b23326eb248eab51110b128477792e4bed6bb971"
        );

        fs::write(&path, after_rewrite).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(snapshot.raw_bytes, during_rewrite);
        assert_eq!(snapshot.schema.modules.len(), 0);
        let _ = fs::remove_file(path);
    }
}
