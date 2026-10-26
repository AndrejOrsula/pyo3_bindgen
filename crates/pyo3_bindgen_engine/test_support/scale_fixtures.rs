#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{
    ClassIr, Codegen, FunctionIr, FunctionKindIr, ImportIr, ModuleIr, SchemaIr,
};
pub(super) fn empty_module(name: impl Into<String>) -> ModuleIr {
    ModuleIr {
        name: name.into(),
        docstring: None,
        is_package: false,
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

pub(super) fn wide_schema(width: usize) -> SchemaIr {
    let mut module = empty_module("scale_wide");
    module.functions = (0..width)
        .map(|index| FunctionIr {
            name: format!("scale_wide.function_{index}"),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "int".to_owned(),
            docstring: None,
        })
        .collect();
    SchemaIr {
        modules: vec![module],
    }
}

pub(super) fn deep_inheritance_schema(depth: usize) -> SchemaIr {
    let mut module = empty_module("scale_deep");
    module.classes = (0..depth)
        .map(|index| ClassIr {
            name: format!("scale_deep.Class{index}"),
            base_classes: (index > 0)
                .then(|| format!("scale_deep.Class{}", index - 1))
                .into_iter()
                .collect(),
            docstring: None,
            methods: vec![],
            properties: vec![],
        })
        .collect();
    SchemaIr {
        modules: vec![module],
    }
}

pub(super) fn dense_import_schema(width: usize) -> SchemaIr {
    let modules = (0..width)
        .map(|index| {
            let mut module = empty_module(format!("scale_imports.module_{index}"));
            module.imports = (0..width)
                .filter(|target| *target != index)
                .map(|target| ImportIr {
                    origin: format!("scale_imports.module_{target}"),
                    target: format!("scale_imports.module_{index}.alias_{target}"),
                })
                .collect();
            module
        })
        .collect();
    SchemaIr { modules }
}

pub(super) fn incremental_codegen(count: usize) -> Codegen {
    (0..count).fold(Codegen::default(), |codegen, index| {
        codegen
            .modules_from_ir(SchemaIr {
                modules: vec![empty_module(format!("scale_calls.module_{index}"))],
            })
            .unwrap_or_else(|error| {
                panic!("registering scale_calls.module_{index} fixture must succeed: {error}")
            })
    })
}

pub(super) fn adaptive_source(methods: usize) -> String {
    use std::fmt::Write as _;

    let mut source = String::from("class Base:\n");
    for index in 0..methods {
        if index > 0 {
            source.push('\n');
        }
        write!(
            source,
            "    def method_{index}(self, value: int, text: str) -> int:\n\
             \x20       \"\"\"Substantial inherited method for adaptive sizing.\"\"\"\n\
             \x20       return value\n"
        )
        .expect("writing into a String cannot fail");
    }
    source.push_str("\nclass Derived(Base):\n    pass\n");
    source
}
