use pyo3_bindgen_engine::ModuleIr;

/// A `ModuleIr` with every collection empty; individual tests fill in what they need.
pub(super) fn empty_module(name: &str, is_package: bool) -> ModuleIr {
    ModuleIr {
        name: name.to_owned(),
        docstring: None,
        is_package,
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
