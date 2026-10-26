//! Strict JSON decoding and schema-shape validation for external IR.

use super::types::BARE_WARNING_PATH_LIMIT;
use super::{BareWarningSummary, CaptureMetadata, ExternalIrInputError, StubMetadata};
use pyo3_bindgen::SchemaIr;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct WireDocumentDecode {
    pub(super) schema: SchemaIr,
    pub(super) warning_summary: BareWarningSummary,
    pub(super) capture_metadata: CaptureMetadata,
    pub(super) stub_metadata: StubMetadata,
    pub(super) accepted_envelope: bool,
}

pub(super) fn decode_wire_document(
    raw_bytes: &[u8],
    deny_warnings: bool,
) -> Result<WireDocumentDecode, ExternalIrInputError> {
    let mut document =
        serde_json::from_slice::<Value>(raw_bytes).map_err(ExternalIrInputError::Parse)?;
    let Some(object) = document.as_object() else {
        return decode_bare_schema(raw_bytes, deny_warnings);
    };

    // Preserve raw root-value fields and duplicate keys so envelope extension payloads
    // keep their exact source spelling while `Value` handles strict schema validation.
    let raw_object: UniqueRawMap =
        serde_json::from_slice(raw_bytes).map_err(ExternalIrInputError::Parse)?;

    // A bare `SchemaIr` accepts and warns on arbitrary root fields (including
    // non-envelope keys like `extensions`) when no root `"schema"` wrapper is present.
    let (Some(schema), Some(schema_raw)) = (object.get("schema"), raw_object.fields.get("schema"))
    else {
        return decode_bare_schema(raw_bytes, deny_warnings);
    };
    if raw_object.duplicates.contains("schema") {
        return Err(ExternalIrInputError::InvalidEnvelope {
            reason: "envelope schema field is duplicated".to_owned(),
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
    validate_envelope_schema(schema, "schema")?;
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
    Ok(WireDocumentDecode {
        schema,
        warning_summary: BareWarningSummary::default(),
        capture_metadata,
        stub_metadata,
        accepted_envelope: true,
    })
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
    pub(super) fields: BTreeMap<String, Box<RawValue>>,
    pub(super) duplicates: BTreeSet<String>,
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
pub(super) fn json_unsigned_integer(raw: &str) -> Option<u64> {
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

pub(super) fn decode_bare_schema(
    raw_bytes: &[u8],
    deny_warnings: bool,
) -> Result<WireDocumentDecode, ExternalIrInputError> {
    reject_duplicate_keys(raw_bytes, "")?;
    let shape: Value = serde_json::from_slice(raw_bytes).map_err(ExternalIrInputError::Parse)?;
    validate_schema_shape(&shape, "schema")?;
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
    Ok(WireDocumentDecode {
        schema,
        warning_summary: warnings,
        capture_metadata: CaptureMetadata::Absent,
        stub_metadata: StubMetadata::Absent,
        accepted_envelope: false,
    })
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

fn validate_envelope_schema(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    validate_schema_shape(value, path)?;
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

fn validate_schema_shape(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
    fn object<'a>(
        value: &'a Value,
        path: &str,
    ) -> Result<&'a serde_json::Map<String, Value>, ExternalIrInputError> {
        value
            .as_object()
            .ok_or_else(|| ExternalIrInputError::InvalidEnvelope {
                reason: format!("{path} must be an object"),
            })
    }
    fn array<'a>(value: &'a Value, path: &str) -> Result<&'a [Value], ExternalIrInputError> {
        value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| ExternalIrInputError::InvalidEnvelope {
                reason: format!("{path} must be an array"),
            })
    }
    fn optional_array<'a>(
        object: &'a serde_json::Map<String, Value>,
        key: &str,
        path: &str,
    ) -> Result<Option<&'a [Value]>, ExternalIrInputError> {
        object
            .get(key)
            .map(|value| array(value, &qualified_path(path, key)))
            .transpose()
    }
    fn validate_module(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
        let module = object(value, path)?;
        for key in [
            "classes",
            "enums",
            "functions",
            "properties",
            "submodules",
            "imports",
        ] {
            if let Some(items) = optional_array(module, key, path)? {
                for (index, item) in items.iter().enumerate() {
                    let item_path = qualified_path(path, format!("{key}.{index}"));
                    match key {
                        "classes" => validate_class(item, &item_path)?,
                        "enums" => {
                            let enum_object = object(item, &item_path)?;
                            if let Some(kind) = enum_object.get("kind") {
                                require_string(kind, &qualified_path(&item_path, "kind"))?;
                            }
                        }
                        "functions" => validate_function(item, &item_path)?,
                        "properties" | "imports" => {
                            object(item, &item_path)?;
                        }
                        "submodules" => validate_module(item, &item_path)?,
                        _ => (),
                    }
                }
            }
        }
        Ok(())
    }
    fn validate_class(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
        let class = object(value, path)?;
        if let Some(methods) = optional_array(class, "methods", path)? {
            for (index, method) in methods.iter().enumerate() {
                validate_function(method, &qualified_path(path, format!("methods.{index}")))?;
            }
        }
        if let Some(properties) = optional_array(class, "properties", path)? {
            for (index, property) in properties.iter().enumerate() {
                object(
                    property,
                    &qualified_path(path, format!("properties.{index}")),
                )?;
            }
        }
        Ok(())
    }
    fn validate_function(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
        let function = object(value, path)?;
        if let Some(kind) = function.get("kind") {
            let kind_path = qualified_path(path, "kind");
            if let Some(name) = kind.as_str() {
                if !matches!(name, "Function" | "Closure") {
                    return Err(ExternalIrInputError::InvalidEnvelope {
                        reason: format!("{kind_path} has an invalid enum shape"),
                    });
                }
            } else {
                let tagged = object(kind, &kind_path)?;
                if tagged.len() != 1 || !tagged.contains_key("Method") {
                    return Err(ExternalIrInputError::InvalidEnvelope {
                        reason: format!("{kind_path} has an invalid enum shape"),
                    });
                }
                let method = object(&tagged["Method"], &qualified_path(&kind_path, "Method"))?;
                if let Some(method_type) = method.get("method_type") {
                    require_string(
                        method_type,
                        &qualified_path(&kind_path, "Method.method_type"),
                    )?;
                }
            }
        }
        if let Some(params) = optional_array(function, "params", path)? {
            for (index, parameter) in params.iter().enumerate() {
                let parameter_path = qualified_path(path, format!("params.{index}"));
                let parameter = object(parameter, &parameter_path)?;
                if let Some(kind) = parameter.get("kind") {
                    require_string(kind, &qualified_path(&parameter_path, "kind"))?;
                }
            }
        }
        Ok(())
    }
    fn require_string(value: &Value, path: &str) -> Result<(), ExternalIrInputError> {
        if value.is_string() {
            Ok(())
        } else {
            Err(ExternalIrInputError::InvalidEnvelope {
                reason: format!("{path} must be a string enum value"),
            })
        }
    }

    let schema = object(value, path)?;
    if let Some(modules) = optional_array(schema, "modules", path)? {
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
