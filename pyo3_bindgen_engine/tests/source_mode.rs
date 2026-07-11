use pyo3_bindgen_engine::{Codegen, ModuleIr};

fn empty_module(name: &str) -> ModuleIr {
    ModuleIr {
        name: name.to_owned(),
        docstring: None,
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

#[test]
fn codegen_rejects_external_ir_after_live_introspection() {
    let codegen = Codegen::default()
        .module_from_str("value = 1", "live_module")
        .expect("live module should parse");

    let error = codegen
        .module_from_ir(empty_module("ir_module"))
        .expect_err("mixing live modules and external IR must be rejected");

    assert!(
        error.to_string().contains("cannot mix"),
        "unexpected error: {error}",
    );
}

#[test]
fn codegen_rejects_live_introspection_after_external_ir() {
    let codegen = Codegen::default()
        .module_from_ir(empty_module("ir_module"))
        .expect("external IR should parse");

    let error = codegen
        .module_from_str("raise RuntimeError('must not execute')", "live_module")
        .expect_err("mixing external IR and live modules must be rejected");

    assert!(
        error.to_string().contains("cannot mix"),
        "unexpected error: {error}",
    );
}

#[test]
fn repeated_external_ir_calls_share_one_validation_scope() {
    let codegen = Codegen::default()
        .module_from_ir(empty_module("pkg"))
        .expect("first external IR module should parse");

    let error = codegen
        .module_from_ir(empty_module("pkg"))
        .expect_err("duplicate modules across builder calls must be rejected");

    assert!(
        error.to_string().contains("duplicate module path 'pkg'"),
        "unexpected error: {error}",
    );
}
