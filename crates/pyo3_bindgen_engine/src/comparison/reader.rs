//! Independent closed wire reader; generation's private model is not a reader API.

use super::{ComparisonError, ComparisonOptions};
use crate::raw_json_number;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Formatter;
use std::{fmt, mem};

macro_rules! object {
    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        struct $name { $($field: $ty),* }
    };
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    generator_version: String,
    requested: Profile,
    selected_model: String,
    effective_features: Vec<String>,
    acquisition: Acquisition,
    producer: Producer,
    source: Source,
    operation_id: String,
    rust: RustIdentity,
    interfaces: Vec<Interface>,
    wrappers: Vec<Wrapper>,
    enums: Vec<Enum>,
    properties: Vec<Property>,
    callables: Vec<Callable>,
    builders: Vec<Builder>,
    exports: Vec<Export>,
    aliases: Vec<Alias>,
    selection: Selection,
    precision: Precision,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    roots: Vec<String>,
    referenced_types: String,
    config: Config,
    call_builders: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    type_families: Option<BTreeMap<String, u64>>,
}
object!(Config {
    traverse_submodules: bool, generate_preludes: bool, generate_imports: bool,
    generate_classes: bool, generate_enums: bool, enum_raw_fallback_paths: Vec<String>,
    enum_ir_class_fallback: bool, enum_ir_string_backed: bool, generate_type_vars: bool,
    generate_functions: bool, generate_properties: bool, generate_docs: bool,
    generate_provenance: bool, blocklist_names: Vec<String>, include_private: bool,
    deduplicate_inherited_members: bool, generate_inherent_forwarders: bool,
    lenient_external_ir: bool, generate_dependencies: bool, strict_completeness: bool,
    suppress_python_stdout: bool, suppress_python_stderr: bool
});
object!(Acquisition { complete: bool, source_kind: String, provenance: Vec<String> });
object!(Producer { status: String, source_complete: Option<bool>, representation_complete: Option<bool>, schema_sha256: Option<String> });
object!(Source { input_hashes: Vec<InputHash>, transport_sha256: Option<String>, transport_bytes: Option<u64> });
object!(InputHash {
    path: String,
    hash: String
});
object!(RustIdentity {
    sha256: String,
    bytes: u64
});
object!(Field { name: Option<String>, visibility: String, ty: String, docs: Vec<String> });
object!(Variant { name: String, discriminant: Option<String>, fields: Vec<Field>, tuple_shape: Option<String>, docs: Vec<String> });
object!(Interface {
    path: String, kind: String, visibility: String, signature: Option<String>,
    docs: Vec<String>, exposure: Vec<String>, fields: Vec<Field>, tuple_shape: Option<String>,
    value: Option<String>, variants: Vec<Variant>, derives: Vec<String>, repr: Option<String>,
    impl_self: Option<String>, impl_trait: Option<String>, supertraits: Vec<String>, target: Option<String>
});
object!(Wrapper { python_path: String, rust_path: Option<String>, direct_bases: Vec<String>, ancestors: Vec<String>, hierarchy_complete: Option<bool>, actual_supertraits: Vec<String> });
object!(EnumSource { name: String, kind: String, is_flag: bool, is_open: bool, string_backed: bool, plain_mirror: bool, variants: Vec<SourceVariant>, aliases: Vec<SourceAlias> });
object!(SourceVariant {
    py_name: String,
    value_repr: String
});
object!(SourceAlias {
    py_name: String,
    target_py_name: String,
    value_repr: String
});
object!(Enum { python_path: String, rust_path: Option<String>, kind: String, string_backed: Option<bool>, variants: Vec<EnumVariant>, aliases: Vec<EnumAlias>, value_semantics: String, repr: Option<String>, ordered: bool, source: Option<EnumSource> });
object!(EnumVariant { python_name: String, rust_name: String, value_repr: String, discriminant: Option<String> });
object!(EnumAlias {
    python_name: String,
    rust_name: String,
    target_python_name: String,
    target_rust_name: String,
    value_repr: String
});
object!(Property { python_path: String, getters: Vec<String>, setters: Vec<String>, mutable: bool, exposures: Vec<String> });
object!(Parameter { ordinal: u64, original_ordinal: Option<u64>, python_name: String, rust_name: Option<String>, kind: String, has_default: bool });
object!(Callable { python_path: String, kind: String, signature_readable: Option<bool>, parameters: Vec<Parameter>, rust_paths: Vec<String>, source_member: Option<String>, exposures: Vec<String> });
object!(Builder { rust_type: String, path: String, visibility: String, entry_functions: Vec<String>, setters: Vec<String>, call: Option<String>, exposures: Vec<String>, python_path: String, source_member: String, class: Option<String>, dispatcher: String, parameters: Vec<BuilderParameter> });
object!(BuilderParameter {
    python_name: String,
    kind: String,
    has_default: bool,
    required: bool
});
object!(Export { origin: String, target: String, kind: String, rust_path: Option<String> });
object!(Alias { python_path: Option<String>, path: String, visibility: String, target: String, docs: Vec<String> });
object!(Selection { retained: Vec<Retained>, causes: Vec<Cause>, fallbacks: Vec<Fallback> });
object!(Retained {
    symbol: String,
    extent: String
});
object!(Cause { symbol: String, extent: String, cause: String, from: Option<String>, from_extent: Option<String>, edge: Option<String> });
object!(Fallback {
    source: String,
    target: String,
    reason: String
});
object!(Precision { affected_positions: u64, omitted_targets: u64, fallbacks: Vec<PrecisionFallback> });
object!(PrecisionFallback {
    position: Position,
    target: String,
    reason: String
});
object!(Position {
    symbol: String,
    symbol_kind: String,
    kind: PositionKind
});
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PositionKind {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ordinal: Option<u64>,
}

fn invalid(message: impl Into<String>) -> ComparisonError {
    ComparisonError::new("comparison_invalid_manifest", message)
}

pub(super) fn read(bytes: &[u8], options: &ComparisonOptions) -> Result<Value, ComparisonError> {
    if bytes.len() > options.max_input_bytes {
        return Err(ComparisonError::new(
            "comparison_input_limit",
            "semantic input exceeds its inclusive byte limit",
        ));
    }
    let mut budget = NodeBudget {
        remaining: options.max_nodes,
        exceeded: false,
    };
    let normalized = raw_json_number::normalize_integral_numbers(bytes);
    let mut deserializer = serde_json::Deserializer::from_slice(&normalized);
    let value = Node(&mut budget)
        .deserialize(&mut deserializer)
        .and_then(|value| {
            deserializer.end()?;
            Ok(value)
        })
        .map_err(|error| {
            if budget.exceeded {
                ComparisonError::new(
                    "comparison_node_limit",
                    "semantic input exceeds its JSON node limit",
                )
            } else {
                invalid(format!(
                    "invalid semantic JSON at line {}, column {}",
                    error.line(),
                    error.column()
                ))
            }
        })?;
    let document: Document = Document::deserialize(&value)
        .map_err(|_| invalid("semantic input violates its closed typed shape"))?;
    // Nullable fields are still required. The independent reader's roundtrip catches
    // absent nulls, including nested fields, without giving Option implicit defaults.
    let roundtrip = serde_json::to_value(&document).map_err(|error| invalid(error.to_string()))?;
    if roundtrip != value {
        return Err(invalid(
            "semantic document omits required nullable fields or uses a noncanonical numeric representation",
        ));
    }
    validate(&document)?;
    let mut value = value;
    canonicalize_policy(&mut value);
    canonicalize_impls(&mut value)?;
    validate_keys(&value)?;
    Ok(value)
}

fn one_of(value: &str, allowed: &[&str]) -> Result<(), ComparisonError> {
    if allowed.contains(&value) {
        Ok(())
    } else {
        Err(invalid("unknown semantic vocabulary value"))
    }
}
fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn unique(values: &[String]) -> Result<(), ComparisonError> {
    let mut seen = rustc_hash::FxHashSet::default();
    for value in values {
        if !seen.insert(value.as_str()) {
            return Err(invalid("duplicate semantic set element"));
        }
    }
    Ok(())
}
const PARAMETER_KINDS: &[&str] = &[
    "PositionalOnly",
    "PositionalOrKeyword",
    "VarPositional",
    "KeywordOnly",
    "VarKeyword",
];
const EXTENTS: &[&str] = &["structure", "surface"];

fn validate(d: &Document) -> Result<(), ComparisonError> {
    if d.generator_version.is_empty()
        || d.requested.roots.is_empty()
        || d.requested.roots.iter().any(String::is_empty)
    {
        return Err(invalid(
            "generator version and requested roots must be nonempty",
        ));
    }
    unique(&d.requested.roots)?;
    unique(&d.requested.config.blocklist_names)?;
    unique(&d.requested.config.enum_raw_fallback_paths)?;
    unique(&d.effective_features)?;
    one_of(&d.requested.referenced_types, &["include", "dynamic"])?;
    one_of(&d.selected_model, &["single", "flat", "deduplicated"])?;
    one_of(&d.acquisition.source_kind, &["live", "external_ir"])?;
    for feature in &d.effective_features {
        one_of(
            feature,
            &[
                "numpy",
                "num-complex",
                "limited-api",
                "pypy",
                "graalpy",
                "free-threaded",
                "python>=3.8",
                "python>=3.9",
                "python>=3.10",
                "python>=3.11",
                "python>=3.12",
                "python>=3.13",
                "python>=3.14",
            ],
        )?;
    }
    if !hex(&d.rust.sha256, 64)
        || !d
            .operation_id
            .strip_prefix("op:fnv1a64:")
            .is_some_and(|s| hex(s, 16))
        || d.source
            .transport_sha256
            .as_ref()
            .is_some_and(|s| !s.strip_prefix("sha256:").is_some_and(|s| hex(s, 64)))
    {
        return Err(invalid(
            "invalid semantic artifact digest or operation identity",
        ));
    }
    if d.requested.type_families.as_ref().is_some_and(|families| {
        families.is_empty()
            || families
                .iter()
                .any(|(name, level)| name.is_empty() || *level == 0)
    }) {
        return Err(invalid(
            "type families require stable names and positive levels",
        ));
    }
    one_of(
        &d.producer.status,
        &[
            "not_supplied",
            "absent",
            "invalid",
            "schema_mismatch",
            "recognized",
        ],
    )?;
    if d.producer.status == "recognized" {
        if d.producer.source_complete.is_none()
            || d.producer.representation_complete.is_none()
            || !d
                .producer
                .schema_sha256
                .as_ref()
                .is_some_and(|s| hex(s, 64))
        {
            return Err(invalid(
                "recognized producer requires separate boolean assessments and schema SHA-256",
            ));
        }
    } else if d.producer.source_complete.is_some()
        || d.producer.representation_complete.is_some()
        || d.producer.schema_sha256.is_some()
    {
        return Err(invalid(
            "unknown producer assessment must contain null facts",
        ));
    }
    for item in &d.interfaces {
        one_of(
            &item.kind,
            &[
                "module",
                "trait",
                "trait_fn",
                "trait_type",
                "trait_const",
                "impl",
                "impl_fn",
                "impl_type",
                "impl_const",
                "fn",
                "struct",
                "enum",
                "const",
                "static",
                "type_alias",
                "use",
            ],
        )?;
    }
    for item in &d.enums {
        one_of(
            &item.kind,
            &["Enum", "IntEnum", "StrEnum", "Flag", "IntFlag", "unknown"],
        )?;
        one_of(
            &item.value_semantics,
            &["flag_value_newtype", "named_enum", "class_wrapper"],
        )?;
        if let Some(source) = &item.source {
            one_of(&source.kind, &["Enum", "IntEnum", "StrEnum"])?;
        }
    }
    for item in &d.callables {
        one_of(
            &item.kind,
            &[
                "function",
                "method",
                "closure",
                "instance_method",
                "class_method",
                "static_method",
                "constructor",
                "callable",
                "unknown",
            ],
        )?;
        let parameters_with_ordinals = item.parameters.iter().enumerate();
        for (ordinal, parameter) in parameters_with_ordinals {
            if parameter.ordinal != ordinal as u64 {
                return Err(invalid("callable parameter ordinals must be consecutive"));
            }
            if parameter.kind != "synthetic" {
                one_of(&parameter.kind, PARAMETER_KINDS)?;
            }
        }
    }
    for item in &d.builders {
        for parameter in &item.parameters {
            one_of(&parameter.kind, PARAMETER_KINDS)?;
        }
    }
    for item in &d.exports {
        one_of(&item.kind, &["import", "prelude"])?;
    }
    for item in &d.selection.retained {
        one_of(&item.extent, EXTENTS)?;
    }
    for item in &d.selection.causes {
        one_of(&item.extent, EXTENTS)?;
        match item.cause.as_str() {
            "root" if item.from.is_none() && item.from_extent.is_none() && item.edge.is_none() => {}
            "dependency"
                if item.from.is_some() && item.from_extent.is_some() && item.edge.is_some() =>
            {
                one_of(item.from_extent.as_deref().unwrap_or(""), EXTENTS)?;
                one_of(
                    item.edge.as_deref().unwrap_or(""),
                    &[
                        "alias",
                        "ancestor",
                        "export",
                        "inherited_member",
                        "owner",
                        "scope_member",
                        "shadow",
                        "type_reference",
                    ],
                )?;
            }
            _ => return Err(invalid("invalid selection predecessor shape")),
        }
    }
    for item in &d.selection.fallbacks {
        one_of(&item.reason, &["not_selected", "disabled"])?;
    }
    let mut positions = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut fallbacks = BTreeSet::new();
    for item in &d.precision.fallbacks {
        one_of(&item.reason, &["not_selected", "disabled"])?;
        one_of(
            &item.position.symbol_kind,
            &["function", "method", "closure", "property", "type_alias"],
        )?;
        let kind = &item.position.kind;
        if ["parameter", "synthetic_parameter"].contains(&kind.kind.as_str()) {
            if kind.ordinal.is_none() {
                return Err(invalid("parameter precision position requires an ordinal"));
            }
        } else {
            one_of(
                &kind.kind,
                &["return", "getter", "setter", "setter_result", "type_alias"],
            )?;
            if kind.ordinal.is_some() {
                return Err(invalid(
                    "non-parameter precision position cannot have an ordinal",
                ));
            }
        }
        let position = (
            &item.position.symbol,
            &item.position.symbol_kind,
            &kind.kind,
            kind.ordinal,
        );
        positions.insert(position);
        targets.insert(&item.target);
        if !fallbacks.insert((position, &item.target, &item.reason)) {
            return Err(invalid("duplicate precision fallback"));
        }
    }
    if d.precision.affected_positions != positions.len() as u64
        || d.precision.omitted_targets != targets.len() as u64
    {
        return Err(invalid(
            "precision counts do not match distinct positions and targets",
        ));
    }
    Ok(())
}

fn canonicalize_policy(value: &mut Value) {
    for pointer in [
        "/requested/roots",
        "/requested/config/blocklist_names",
        "/requested/config/enum_raw_fallback_paths",
        "/effective_features",
    ] {
        if let Some(Value::Array(values)) = value.pointer_mut(pointer) {
            values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }
}

pub(super) fn key(item: &Value, fields: &[&str]) -> Vec<String> {
    fields
        .iter()
        .map(|field| item[*field].to_string())
        .collect()
}

pub(super) fn interface_key(item: &Value) -> Vec<String> {
    let mut key = key(item, &["path", "kind", "impl_self", "impl_trait"]);
    if item["kind"] == "impl" {
        key.push(item["signature"].to_string());
    }
    key
}

fn canonicalize_impls(value: &mut Value) -> Result<(), ComparisonError> {
    let Some(items) = value["interfaces"].as_array_mut() else {
        return Err(invalid("missing interfaces"));
    };
    let mut groups: BTreeMap<Vec<String>, Value> = BTreeMap::new();
    let mut result = Vec::new();
    for mut item in mem::take(items) {
        if item["kind"] != "impl" {
            result.push(item);
            continue;
        }
        let docs = item
            .as_object_mut()
            .and_then(|object| object.remove("docs"))
            .unwrap_or(Value::Null);
        match groups.entry(interface_key(&item)) {
            Entry::Vacant(entry) => {
                item["docs"] = docs;
                entry.insert(item);
            }
            Entry::Occupied(mut entry) => {
                let previous = entry.get_mut();
                let old_docs = previous
                    .as_object_mut()
                    .and_then(|object| object.remove("docs"))
                    .unwrap_or(Value::Null);
                if *previous != item {
                    return Err(invalid("ambiguous repeated impl header"));
                }
                let docs: BTreeSet<_> = old_docs
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(docs.as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .collect();
                previous["docs"] = Value::Array(docs.into_iter().map(Into::into).collect());
            }
        }
    }
    result.extend(groups.into_values());
    *items = result;
    Ok(())
}

fn validate_keys(value: &Value) -> Result<(), ComparisonError> {
    for (collection, fields) in [
        (
            "interfaces",
            &["path", "kind", "impl_self", "impl_trait"][..],
        ),
        ("wrappers", &["python_path"][..]),
        ("enums", &["python_path"][..]),
        ("properties", &["python_path"][..]),
        ("callables", &["python_path", "kind"][..]),
        ("builders", &["path"][..]),
        ("exports", &["origin", "kind", "target"][..]),
        ("aliases", &["path"][..]),
    ] {
        let mut seen = BTreeSet::new();
        let items = value[collection].as_array().into_iter().flatten();
        for item in items {
            let identity = if collection == "interfaces" {
                interface_key(item)
            } else {
                key(item, fields)
            };
            if !seen.insert(identity) {
                return Err(invalid(format!(
                    "duplicate comparison identity in {collection}"
                )));
            }
        }
    }
    for collection in ["callables", "builders"] {
        let items = value[collection].as_array().into_iter().flatten();
        for item in items {
            let mut seen = BTreeSet::new();
            let parameters = item["parameters"].as_array().into_iter().flatten();
            for parameter in parameters {
                if !seen.insert(parameter["python_name"].as_str()) {
                    return Err(invalid("duplicate callable/builder parameter name"));
                }
            }
        }
    }
    Ok(())
}

struct NodeBudget {
    remaining: usize,
    exceeded: bool,
}
impl NodeBudget {
    fn charge<E: de::Error>(&mut self) -> Result<(), E> {
        if self.remaining == 0 {
            self.exceeded = true;
            Err(E::custom("JSON node limit"))
        } else {
            self.remaining -= 1;
            Ok(())
        }
    }
}
struct Node<'a>(&'a mut NodeBudget);
impl<'de> DeserializeSeed<'de> for Node<'_> {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        self.0.charge()?;
        deserializer.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Node<'_> {
    type Value = Value;
    fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("bounded JSON")
    }
    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_string<E: de::Error>(self, value: String) -> Result<Value, E> {
        Ok(value.into())
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = sequence.next_element_seed(Node(self.0))? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut values = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            self.0.charge()?;
            if values.contains_key(&key) {
                return Err(de::Error::custom("duplicate JSON object key"));
            }
            let value = map.next_value_seed(Node(self.0))?;
            values.insert(key, value);
        }
        Ok(Value::Object(values))
    }
}
