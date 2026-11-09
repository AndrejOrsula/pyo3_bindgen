//! Wire-field parity, not a complete oracle for annotation semantics or value constraints.
//! Exhaustive literals/matches force new Rust fields/variants to update this corpus.
//! Serialization applies serde names, tags, flattening and conditional omission; populated
//! options and true opt-in flags expose every current field. Keep future fixtures complete.
//! The shared support checks coverage, enum values, validity and drift; this file adds
//! exact per-object keys and serde-probed required fields.

#[path = "schema_support/callable.rs"]
mod callable;
mod schema_support;

use pyo3_bindgen_engine::{
    ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
    MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
};
use schema_support::{fragment, keys, token};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const OPTIONAL: &[(&str, &[&str])] = &[
    ("", &["extensions"]),
    (
        "/$defs/ModuleIr",
        &[
            "classes",
            "docstring",
            "enums",
            "functions",
            "imports",
            "prelude",
            "properties",
            "submodules",
            "type_vars",
        ],
    ),
    (
        "/$defs/ClassIr",
        &["base_classes", "docstring", "methods", "properties"],
    ),
    ("/$defs/FunctionIr", &["docstring", "params", "return_type"]),
    ("/$defs/ParameterIr", &["annotation", "has_default"]),
    (
        "/$defs/PropertyIr",
        &["docstring", "setter_docstring", "setter_type"],
    ),
    (
        "/$defs/EnumIr",
        &[
            "aliases",
            "docstring",
            "is_flag",
            "is_open",
            "plain_mirror",
            "string_backed",
            "variants",
        ],
    ),
    ("/$defs/EnumVariantIr", &["value_repr"]),
    ("/$defs/EnumAliasIr", &["value_repr"]),
];

fn function(kind: FunctionKindIr) -> FunctionIr {
    FunctionIr {
        name: callable::function_name(&kind).into(),
        kind,
        params: callable::parameter_kinds()
            .into_iter()
            .map(|kind| ParameterIr {
                name: callable::parameter_name(kind).into(),
                kind,
                annotation: "int".into(),
                has_default: false,
            })
            .collect(),
        return_type: "str".into(),
        docstring: Some("Callable documentation".into()),
    }
}

fn enumeration(kind: EnumKindIr) -> EnumIr {
    EnumIr {
        name: match kind {
            EnumKindIr::Enum => "parity.Enum",
            EnumKindIr::IntEnum => "parity.IntEnum",
            EnumKindIr::StrEnum => "parity.StrEnum",
        }
        .into(),
        kind,
        variants: vec![EnumVariantIr {
            py_name: "MEMBER".into(),
            value_repr: "1".into(),
        }],
        aliases: vec![EnumAliasIr {
            py_name: "ALIAS".into(),
            target_py_name: "MEMBER".into(),
            value_repr: "1".into(),
        }],
        docstring: Some("Enum documentation".into()),
        is_flag: true,
        is_open: true,
        string_backed: true,
        plain_mirror: true,
    }
}

fn complete_ir() -> SchemaIr {
    let property = PropertyIr {
        name: "value".into(),
        py_type: "int".into(),
        setter_type: Some("int".into()),
        readonly: false,
        docstring: Some("Getter documentation".into()),
        setter_docstring: Some("Setter documentation".into()),
    };
    let (mut methods, functions): (Vec<_>, Vec<_>) = callable::kinds()
        .into_iter()
        .map(function)
        .partition(|item| matches!(item.kind, FunctionKindIr::Method { .. }));
    methods.push(function(FunctionKindIr::Method {
        method_type: MethodKindIr::Unknown,
    }));
    let mut module = ModuleIr {
        name: "parity".into(),
        docstring: Some("Module documentation".into()),
        is_package: true,
        classes: vec![ClassIr {
            name: "parity.Class".into(),
            base_classes: vec!["parity.Base".into()],
            docstring: Some("Class documentation".into()),
            methods,
            properties: vec![property.clone()],
        }],
        enums: [EnumKindIr::Enum, EnumKindIr::IntEnum, EnumKindIr::StrEnum]
            .into_iter()
            .map(enumeration)
            .collect(),
        functions,
        properties: vec![property],
        submodules: vec![],
        prelude: vec!["Class".into()],
        imports: vec![ImportIr {
            origin: "other.Class".into(),
            target: "parity.Imported".into(),
        }],
        type_vars: vec!["T".into()],
    };
    // Exercise the recursive edge without an infinitely recursive fixture.
    module.submodules.push(module.clone());
    SchemaIr {
        modules: vec![module],
    }
}

// Probe serde itself, rather than duplicating its default/Option rules.
// Deserialize the entire document so inline enum payloads are covered too.
fn serde_required<'a>(document: &Value, value_path: &str, value: &'a Value) -> BTreeSet<&'a str> {
    keys(value)
        .into_iter()
        .filter(|key| {
            let mut missing = document.clone();
            missing
                .pointer_mut(value_path)
                .expect("fixture path exists")
                .as_object_mut()
                .expect("fixture object")
                .remove(*key);
            serde_json::from_value::<SchemaIr>(missing).is_err()
        })
        .collect()
}

fn check_object(document: &Value, value_path: &str, schema: &Value, schema_path: &str) {
    let definition = schema.pointer(schema_path).expect("schema path exists");
    let value = document.pointer(value_path).expect("fixture path exists");
    assert_eq!(
        keys(value),
        keys(&definition["properties"]),
        "{value_path}: serialized keys differ from {schema_path}/properties"
    );
    let schema_required = definition["required"]
        .as_array()
        .expect("object definition has required fields")
        .iter()
        .map(|key| key.as_str().expect("required field name"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        serde_required(document, value_path, value),
        schema_required,
        "{value_path}: required fields differ from {schema_path}/required"
    );
    for key in keys(value) {
        check_value(
            document,
            &format!("{value_path}/{}", token(key)),
            schema,
            &format!("{schema_path}/properties/{}", token(key)),
        );
    }
}

fn check_value(document: &Value, value_path: &str, schema: &Value, schema_path: &str) {
    let definition = schema.pointer(schema_path).expect("schema path exists");
    let value = document.pointer(value_path).expect("fixture path exists");
    if let Some(reference) = definition["$ref"].as_str() {
        let reference = reference.strip_prefix('#').expect("local schema reference");
        return check_value(document, value_path, schema, reference);
    }
    if let Some(branches) = definition["oneOf"].as_array() {
        let matches = (0..branches.len())
            .map(|index| format!("{schema_path}/oneOf/{index}"))
            .filter(|path| fragment(schema, path).is_valid(value))
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1, "{value_path}: unique oneOf branch");
        return check_value(document, value_path, schema, &matches[0]);
    }
    match value {
        Value::Object(_) => check_object(document, value_path, schema, schema_path),
        Value::Array(items) => {
            for index in 0..items.len() {
                check_value(
                    document,
                    &format!("{value_path}/{index}"),
                    schema,
                    &format!("{schema_path}/items"),
                );
            }
        }
        _ => {}
    }
}

#[test]
fn external_ir_wire_fields_match_checked_schema() {
    let schema_json = include_str!("../../../schemas/schema_ir.json");
    let schema: Value = serde_json::from_str(schema_json).expect("checked schema JSON");
    let ir = complete_ir();
    let document = serde_json::to_value(&ir).expect("IR must serialize");
    assert_eq!(
        serde_json::from_value::<SchemaIr>(document.clone()).expect("IR must round-trip"),
        ir
    );
    check_value(&document, "", &schema, "/$defs/SchemaIr");
    let envelope = json!({"schema": document, "extensions": {}});
    schema_support::check(schema_json, &[envelope], "/$defs/ModuleIr", OPTIONAL);
}
