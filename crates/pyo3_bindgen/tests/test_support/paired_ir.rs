use pyo3_bindgen::{ModuleIr, SchemaIr};

pub fn schema_ir() -> SchemaIr {
    SchemaIr {
        modules: vec![ModuleIr {
            name: "paired".into(),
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
        }],
    }
}
