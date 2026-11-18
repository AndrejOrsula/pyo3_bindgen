//! Exercise function-local capture wire DTOs through their production serializer.
use crate::capture::model::{CaptureOptions, CaptureRuntime};
use crate::capture::{CaptureDiscovery, wire};
use crate::enum_metadata::EnumValueEntry;
use crate::resource::BudgetTracker;
use crate::schema_parity_support::config as config_fixture;
use crate::syntax::capture::Projection;
use crate::{GenerationBudget, ModuleIr, SchemaIr};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn projection() -> Projection {
    Projection {
        schema: SchemaIr { modules: vec![] },
        losses: vec![],
        discovery: CaptureDiscovery {
            complete: true,
            observations: vec![],
        },
        overloads: Some(vec![]),
        async_callables: Some(vec![]),
        nested_owners: Some(BTreeMap::new()),
    }
}

pub fn module() -> ModuleIr {
    ModuleIr {
        name: "parity".into(),
        docstring: Some("module".into()),
        is_package: true,
        classes: vec![],
        enums: vec![],
        functions: vec![],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    }
}

pub fn extension(
    projection: Projection,
    entries: BTreeMap<String, EnumValueEntry>,
    name: &str,
) -> Value {
    let output = wire::finish(
        projection,
        config_fixture::config(),
        CaptureOptions::default(),
        CaptureRuntime {
            implementation: "cpython",
            version: (3, 12, 0),
            suffix: Some("a1".into()),
            free_threaded_build: false,
        },
        vec![],
        &BudgetTracker::new(GenerationBudget::default()),
        &entries,
    )
    .unwrap();
    let mut document: Value = serde_json::from_str(output.artifact().contents()).unwrap();
    let value = document["extensions"]
        .as_object_mut()
        .unwrap()
        .remove(name)
        .expect("requested feature extension emitted");
    assert!(value.is_object(), "feature extension object");
    value
}
