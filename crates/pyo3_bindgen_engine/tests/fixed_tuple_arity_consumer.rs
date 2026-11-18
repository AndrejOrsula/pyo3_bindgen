//! Consumer regression for `PyO3`'s native tuple conversion arity limit.

use pyo3_bindgen_engine::{
    Codegen, Config, FunctionIr, FunctionKindIr, ModuleIr, ParameterIr, ParameterKindIr, SchemaIr,
};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "fixed_tuple_arity_runtime";
const LIVE_SOURCE: &str = r#"
from typing import List, Optional, Tuple

def echo12(value: Tuple[int, int, int, int, int, int, int, int, int, int, int, int]) -> Tuple[int, int, int, int, int, int, int, int, int, int, int, int]: return value
def echo13(value: Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]) -> Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]: return value
def count13(value: Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]) -> int: return len(value)
def nested(value: Optional[List[Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]]]) -> Optional[List[Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]]]: return value
def bad12_length() -> Tuple[int, int, int, int, int, int, int, int, int, int, int, int]: return (1,)
def bad12_item() -> Tuple[int, int, int, int, int, int, int, int, int, int, int, int]: return (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, "bad")
def short13() -> Tuple[int, int, int, int, int, int, int, int, int, int, int, int, int]: return ("opaque",)
"#;

fn empty_module(name: &str) -> ModuleIr {
    ModuleIr {
        name: name.to_owned(),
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

fn external_ir_artifact() -> String {
    let tuple12 = "Tuple[int, int, int, int, int, int, int, int, int, int, int, int]";
    let tuple13 = format!("{}, int]", &tuple12[..tuple12.len() - 1]);
    let typed = |name: &str, annotation: &str| FunctionIr {
        name: format!("{MODULE_NAME}.{name}"),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "value".into(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: annotation.into(),
            has_default: false,
        }],
        return_type: annotation.into(),
        docstring: None,
    };
    let returned = |name: &str, annotation: &str| FunctionIr {
        name: format!("{MODULE_NAME}.{name}"),
        kind: FunctionKindIr::Function,
        params: vec![],
        return_type: annotation.into(),
        docstring: None,
    };
    let nested_type = format!("Optional[List[{tuple13}]]");
    let nested = FunctionIr {
        name: format!("{MODULE_NAME}.nested"),
        kind: FunctionKindIr::Function,
        params: vec![ParameterIr {
            name: "value".into(),
            kind: ParameterKindIr::PositionalOrKeyword,
            annotation: nested_type.clone(),
            has_default: false,
        }],
        return_type: nested_type,
        docstring: None,
    };
    let module = ModuleIr {
        name: MODULE_NAME.to_owned(),
        docstring: None,
        is_package: false,
        classes: vec![],
        enums: vec![],
        functions: vec![
            typed("echo12", tuple12),
            typed("echo13", &tuple13),
            FunctionIr {
                name: format!("{MODULE_NAME}.count13"),
                kind: FunctionKindIr::Function,
                params: vec![ParameterIr {
                    name: "value".into(),
                    kind: ParameterKindIr::PositionalOrKeyword,
                    annotation: tuple13.clone(),
                    has_default: false,
                }],
                return_type: "int".into(),
                docstring: None,
            },
            nested,
            returned("bad12_length", tuple12),
            returned("bad12_item", tuple12),
            returned("short13", &tuple13),
        ],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    };
    let mut modules = vec![module];
    modules.extend(
        ["int", "bool", "str", "list", "tuple", "typing"]
            .into_iter()
            .map(empty_module),
    );
    Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .modules_from_ir(SchemaIr { modules })
    .expect("register external tuple IR")
    .generate_artifact_with_report()
    .expect("generate external tuple bindings")
    .artifact
    .contents()
    .to_owned()
}

#[test]
fn fixed_tuple_conversion_boundary_compiles_and_runs_in_both_editions() {
    let live = Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .module_from_str(LIVE_SOURCE, MODULE_NAME)
    .expect("register live tuple source")
    .generate_artifact_with_report()
    .expect("generate live tuple bindings")
    .artifact
    .contents()
    .to_owned();
    let external_ir = external_ir_artifact();
    for (mode, bindings) in [
        ("live", live.as_str()),
        ("external_ir", external_ir.as_str()),
    ] {
        for edition in ["2021", "2024"] {
            run_consumer(bindings, edition, mode);
        }
    }
}

fn run_consumer(bindings: &str, edition: &str, mode: &str) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("fixed_tuple_arity")
        .expect("allocate bounded fixed-tuple consumer");
    let root = consumer.path();
    fs::create_dir(root.join("src")).expect("create consumer src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname=\"fixed_tuple_arity_consumer\"\nversion=\"0.0.0\"\nedition=\"{edition}\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\"]}}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .expect("write consumer manifest");
    fs::write(root.join("src/bindings.rs"), bindings).expect("write generated bindings");
    fs::write(root.join("runtime.py"), LIVE_SOURCE).expect("write Python runtime fixture");
    fs::write(
        root.join("src/main.rs"),
        r#"
mod arbitrary_outer { include!("bindings.rs"); }

fn exercise(py: pyo3::Python<'_>) -> pyo3::PyResult<()> {
    use arbitrary_outer::fixed_tuple_arity_runtime as bindings;
    use pyo3::types::{PyAnyMethods as _, PyTuple};
    let twelve = (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12);
    assert_eq!(
        bindings::echo12(py, twelve)?,
        twelve,
        "fixed tuples of arity 12 must round-trip through native conversion"
    );
    assert!(
        bindings::bad12_length(py)
            .unwrap_err()
            .is_instance_of::<pyo3::exceptions::PyValueError>(py),
        "wrong tuple length must return PyValueError"
    );
    assert!(
        bindings::bad12_item(py)
            .unwrap_err()
            .is_instance_of::<pyo3::exceptions::PyTypeError>(py),
        "wrong tuple item type must return PyTypeError"
    );

    let thirteen = PyTuple::new(py, 0..13)?;
    assert_eq!(
        bindings::count13(py, &thirteen)?,
        13,
        "arity 13 tuple parameters must remain available as opaque handles"
    );
    let opaque = bindings::short13(py)?;
    assert_eq!(opaque.len()?, 1, "short arity 13 result must remain intact");
    assert_eq!(
        opaque.get_item(0)?.extract::<String>()?,
        "opaque",
        "opaque tuple result must preserve its Python value"
    );

    let nested = PyTuple::new(py, ["opaque"])?;
    let option = Some(vec![nested]);
    let roundtrip = bindings::nested(py, option)?.expect("optional list result");
    assert_eq!(roundtrip.len(), 1, "nested optional list must keep its item");
    assert_eq!(roundtrip[0].len()?, 1, "nested tuple must stay opaque");
    assert!(
        bindings::nested(py, None)?.is_none(),
        "None must survive nested optional tuple conversion"
    );

    println!("PASS: native tuple arity 12 checked; arity 13 opaque handle");
    Ok(())
}

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        use pyo3::types::PyAnyMethods as _;
        let code = std::ffi::CString::new(include_str!("../runtime.py"))
            .expect("runtime fixture CString");
        let runtime = pyo3::types::PyModule::from_code(
            py,
            code.as_c_str(),
            pyo3::ffi::c_str!("fixed_tuple_arity_runtime.py"),
            pyo3::ffi::c_str!("fixed_tuple_arity_runtime"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("fixed_tuple_arity_runtime", runtime)?;
        exercise(py)
    })
}
"#,
    )
    .expect("write consumer main");
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| {
            panic!("{mode} edition-{edition} consumer failed before exit: {error}")
        });
    assert!(
        output.status.success(),
        "{mode} edition-{edition} consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{bindings}",
        output.stdout,
        output.stderr
    );
    assert!(
        output
            .stdout
            .contains("PASS: native tuple arity 12 checked"),
        "{mode} edition-{edition} consumer lacked runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
}
