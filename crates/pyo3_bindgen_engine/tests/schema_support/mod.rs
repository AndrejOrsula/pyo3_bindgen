//! Exhaustive wire fixtures and schema traversal, shared by wire parity tests.
//! External references are resolved from checked-in resources, never the network.
use jsonschema::draft202012;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::thread;

struct Coverage {
    nodes: BTreeSet<String>,
    enums: BTreeMap<String, BTreeSet<String>>,
    validators: BTreeMap<String, jsonschema::Validator>,
    optional: BTreeMap<String, BTreeSet<String>>,
}

pub fn token(value: &str) -> String {
    value.replace('~', "~0").replace('/', "~1")
}

pub fn keys(value: &Value) -> BTreeSet<&str> {
    value
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect()
}

fn local_schema(schema: &Value) -> Value {
    let mut result = schema.clone();
    result.as_object_mut().expect("schema object").remove("$id");
    result
}

fn validator(schema: &Value) -> jsonschema::Validator {
    let ir: Value = serde_json::from_str(include_str!("../../../../schemas/schema_ir.json"))
        .expect("checked schema and complete fixture");
    let analysis: Value = serde_json::from_str(include_str!("../../../../schemas/analysis.json"))
        .expect("checked schema and complete fixture");
    let registry = jsonschema::Registry::new()
        .add(
            "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/schema_ir.json",
            ir,
        )
        .expect("checked schema and complete fixture")
        .add(
            "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/analysis.json",
            analysis,
        )
        .expect("checked schema and complete fixture")
        .prepare()
        .expect("checked schema and complete fixture");
    draft202012::options()
        .with_registry(&registry)
        .build(schema)
        .expect("schema compiles offline")
}

pub fn fragment(schema: &Value, path: &str) -> jsonschema::Validator {
    if path.is_empty() {
        return validator(schema);
    }
    let root = json!({"$defs": schema["$defs"], "parity_root": schema, "$ref": format!("#/parity_root{path}")});
    validator(&root)
}

fn valid_at(schema: &Value, path: &str, value: &Value, coverage: &mut Coverage) -> bool {
    coverage
        .validators
        .entry(path.into())
        .or_insert_with(|| fragment(schema, path))
        .is_valid(value)
}

fn branches(value: &Value, schema: &Value, path: &str, keyword: &str, coverage: &mut Coverage) {
    let choices = schema
        .pointer(path)
        .expect("checked schema and complete fixture")[keyword]
        .as_array()
        .expect("checked schema and complete fixture");
    let matches: Vec<_> = (0..choices.len())
        .map(|index| format!("{path}/{keyword}/{index}"))
        .filter(|branch| valid_at(schema, branch, value, coverage))
        .collect();
    assert!(!matches.is_empty(), "{path}: no {keyword} branch");
    if keyword == "oneOf" {
        assert_eq!(matches.len(), 1, "{path}: unique oneOf branch");
    }
    for branch in matches {
        walk(value, schema, &branch, coverage);
    }
}

fn object(value: &Value, schema: &Value, path: &str, coverage: &mut Coverage) {
    let definition = schema
        .pointer(path)
        .expect("checked schema and complete fixture");
    let properties = definition
        .get("properties")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if definition.get("properties").is_some() {
        assert!(
            keys(value).is_subset(&keys(&properties)),
            "{path}: serialized keys differ"
        );
    }
    required_fields(definition, path, coverage);
    let required = definition["required"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for key in required {
        let key = key.as_str().expect("checked schema and complete fixture");
        assert!(value.get(key).is_some(), "{path}: required {key} absent");
        let mut missing = value.clone();
        missing
            .as_object_mut()
            .expect("checked schema and complete fixture")
            .remove(key);
        assert!(
            !valid_at(schema, path, &missing, coverage),
            "{path}: required {key} must be enforced"
        );
    }
    let property_keys = properties
        .as_object()
        .expect("checked schema and complete fixture")
        .keys();
    for key in property_keys {
        let child_path = format!("{path}/properties/{}", token(key));
        if let Some(child) = value.get(key) {
            walk(child, schema, &child_path, coverage);
        }
    }
    map_values(value, schema, path, coverage);
    map_names(value, schema, path, coverage);
}

fn required_fields(definition: &Value, path: &str, coverage: &Coverage) {
    let Some(properties) = definition.get("properties") else {
        return;
    };
    let optional = coverage.optional.get(path).cloned().unwrap_or_default();
    let expected: BTreeSet<_> = keys(properties)
        .into_iter()
        .filter(|key| !optional.contains(*key))
        .collect();
    let required: BTreeSet<_> = definition["required"]
        .as_array()
        .expect("required field list")
        .iter()
        .map(|key| key.as_str().expect("checked schema and complete fixture"))
        .collect();
    assert_eq!(
        required, expected,
        "{path}: required fields differ from the reviewed Rust wire contract"
    );
}

fn map_values(value: &Value, schema: &Value, path: &str, coverage: &mut Coverage) {
    if schema
        .pointer(path)
        .expect("checked schema and complete fixture")["additionalProperties"]
        .is_object()
    {
        let child_values = value
            .as_object()
            .expect("checked schema and complete fixture")
            .values();
        for child in child_values {
            walk(
                child,
                schema,
                &format!("{path}/additionalProperties"),
                coverage,
            );
        }
    }
}

fn map_names(value: &Value, schema: &Value, path: &str, coverage: &mut Coverage) {
    if schema.pointer(path).expect("schema path exists")["propertyNames"].is_object() {
        for name in value.as_object().expect("object").keys() {
            walk(
                &Value::String(name.clone()),
                schema,
                &format!("{path}/propertyNames"),
                coverage,
            );
        }
    }
}

fn walk(value: &Value, schema: &Value, path: &str, coverage: &mut Coverage) {
    coverage.nodes.insert(path.into());
    let definition = schema.pointer(path).expect("schema path exists");
    if let Some(reference) = definition["$ref"].as_str() {
        if let Some(local) = reference.strip_prefix('#') {
            walk(value, schema, local, coverage);
        }
        return;
    }
    for keyword in ["oneOf", "anyOf"] {
        if definition[keyword].is_array() {
            branches(value, schema, path, keyword, coverage);
            return;
        }
    }
    leaf(value, schema, path, coverage);
}

fn leaf(value: &Value, schema: &Value, path: &str, coverage: &mut Coverage) {
    if schema
        .pointer(path)
        .expect("checked schema and complete fixture")["enum"]
        .is_array()
    {
        coverage
            .enums
            .entry(path.into())
            .or_default()
            .insert(value.to_string());
    }
    match value {
        Value::Object(_) => object(value, schema, path, coverage),
        Value::Array(items) => {
            for item in items {
                walk(item, schema, &format!("{path}/items"), coverage);
            }
        }
        _ => {}
    }
}

fn nodes(schema: &Value, path: &str, expected: &mut BTreeSet<String>) {
    expected.insert(path.into());
    for keyword in ["properties", "$defs"] {
        if let Some(children) = schema[keyword].as_object() {
            for (key, child) in children {
                nodes(child, &format!("{path}/{keyword}/{}", token(key)), expected);
            }
        }
    }
    node_children(schema, path, expected);
}

fn node_children(schema: &Value, path: &str, expected: &mut BTreeSet<String>) {
    for keyword in ["items", "additionalProperties", "propertyNames"] {
        if schema[keyword].is_object() {
            nodes(&schema[keyword], &format!("{path}/{keyword}"), expected);
        }
    }
    for keyword in ["oneOf", "anyOf"] {
        if let Some(children) = schema[keyword].as_array() {
            for (index, child) in children.iter().enumerate() {
                nodes(child, &format!("{path}/{keyword}/{index}"), expected);
            }
        }
    }
}

/// Compare every declared object field and cover all definitions and union/enum alternatives.
/// `anyOf` nullable branches also need a typed None fixture, alongside the full Some fixture.
pub fn assert_parity(schema: &Value, documents: &[Value], optional: &[(&str, &[&str])]) {
    let schema = local_schema(schema);
    let mut coverage = Coverage {
        nodes: BTreeSet::new(),
        enums: BTreeMap::new(),
        validators: BTreeMap::new(),
        optional: optional
            .iter()
            .map(|(path, names)| {
                (
                    (*path).into(),
                    names.iter().map(|name| (*name).into()).collect(),
                )
            })
            .collect(),
    };
    for document in documents {
        assert_valid(&schema, document);
        walk(document, &schema, "", &mut coverage);
    }
    let mut expected = BTreeSet::new();
    nodes(&schema, "", &mut expected);
    let missing: Vec<_> = expected.difference(&coverage.nodes).collect();
    let extra: Vec<_> = coverage.nodes.difference(&expected).collect();
    assert_eq!(
        missing,
        Vec::<&String>::new(),
        "unexercised schema definitions/properties/branches"
    );
    assert_eq!(extra, Vec::<&String>::new(), "unexpected schema coverage");
    for (path, values) in coverage.enums {
        let expected: BTreeSet<_> = schema
            .pointer(&path)
            .expect("checked schema and complete fixture")["enum"]
            .as_array()
            .expect("checked schema and complete fixture")
            .iter()
            .map(Value::to_string)
            .collect();
        assert_eq!(values, expected, "{path}: enum values differ");
    }
}

/// Run a property-addition drift probe without modifying checked-in schema bytes.
pub fn assert_property_drift(
    schema: &Value,
    documents: &[Value],
    object_path: &str,
    optional: &[(&str, &[&str])],
) {
    let mut changed = schema.clone();
    changed.pointer_mut(object_path).expect("schema object")["properties"]["parity_probe"] =
        json!({"type": "boolean"});
    let result = thread::scope(|scope| {
        scope
            .spawn(|| assert_parity(&changed, documents, optional))
            .join()
    });
    assert!(result.is_err(), "added schema property must fail parity");
}

/// Validate forward-compatible documents separately from exact typed-field parity.
pub fn assert_valid(schema: &Value, document: &Value) {
    let errors: Vec<_> = validator(schema)
        .iter_errors(document)
        .map(|error| error.to_string())
        .collect();
    assert_eq!(errors, Vec::<String>::new(), "document must validate");
}

/// Parse, check the complete wire corpus, and demonstrate property-addition detection.
pub fn check(schema_json: &str, documents: &[Value], probe: &str, optional: &[(&str, &[&str])]) {
    let schema: Value = serde_json::from_str(schema_json).expect("checked schema JSON");
    assert_parity(&schema, documents, optional);
    assert_property_drift(&schema, documents, probe, optional);
}
