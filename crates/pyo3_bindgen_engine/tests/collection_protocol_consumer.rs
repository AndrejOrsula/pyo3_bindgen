//! Runtime consumer regression for typed `PyCollection` protocol helpers.

use pyo3_bindgen_engine::{Codegen, Config, FunctionIr, FunctionKindIr, ModuleIr, SchemaIr};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "collection_protocol_runtime";
const RUNTIME_SOURCE: &str = r#"
class Counter:
    def __init__(self):
        self.calls = 0

    def __iter__(self):
        return self

    def __next__(self):
        self.calls += 1
        return self.calls

class Broken:
    def __iter__(self):
        return self

    def __next__(self):
        raise RuntimeError("iteration failed")

def unbounded():
    return Counter()

def values():
    return [10, 20, 30]

def mixed():
    return [1, "bad", 3]

def broken():
    return Broken()

def keyed():
    return {0: 7, "answer": 42}

def bad_value():
    return {"bad": "oops"}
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

#[test]
fn typed_collection_protocol_helpers_run_in_both_supported_editions() {
    let mut modules = vec![ModuleIr {
        name: MODULE_NAME.to_owned(),
        docstring: None,
        is_package: false,
        classes: vec![],
        enums: vec![],
        functions: [
            "unbounded",
            "values",
            "mixed",
            "broken",
            "keyed",
            "bad_value",
        ]
        .into_iter()
        .map(|name| FunctionIr {
            name: format!("{MODULE_NAME}.{name}"),
            kind: FunctionKindIr::Function,
            params: vec![],
            return_type: "Collection[int]".to_owned(),
            docstring: None,
        })
        .collect(),
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    }];
    modules.extend(["usize", "bool", "str"].into_iter().map(empty_module));

    let artifact = Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .modules_from_ir(SchemaIr { modules })
    .expect("register authored external IR")
    .generate_artifact_with_report()
    .expect("generate collection bindings")
    .artifact;
    let source = artifact.contents();
    assert!(
        source.contains("PyCollection"),
        "collection support missing:\n{source}"
    );
    run_consumer(source, "2021");
    run_consumer(source, "2024");
}

fn run_consumer(bindings: &str, edition: &str) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("collection_protocol")
        .expect("allocate bounded collection consumer");
    let root = consumer.path();
    fs::create_dir(root.join("src")).expect("create consumer src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname=\"collection_protocol_consumer\"\nversion=\"0.0.0\"\nedition=\"{edition}\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\"]}}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .expect("write consumer manifest");
    fs::write(root.join("src/bindings.rs"), bindings).expect("write generated bindings");
    fs::write(root.join("runtime.py"), RUNTIME_SOURCE).expect("write Python runtime fixture");
    fs::write(
        root.join("src/main.rs"),
        r#"
mod arbitrary_outer { include!("bindings.rs"); }

fn exercise(py: pyo3::Python<'_>) -> pyo3::PyResult<()> {
    use arbitrary_outer::collection_protocol_runtime as bindings;
    use pyo3::exceptions::{PyRuntimeError, PyTypeError};
    use pyo3::types::PyAnyMethods as _;

    let collection = bindings::unbounded(py)?;
    let python_object = collection.bind(py).clone();
    assert_eq!(python_object.getattr("calls")?.extract::<usize>()?, 0);
    let mut iterator = collection.try_iter(py)?;
    assert_eq!(python_object.getattr("calls")?.extract::<usize>()?, 0);
    assert_eq!(iterator.next().expect("first iterator item")?, 1);
    assert_eq!(python_object.getattr("calls")?.extract::<usize>()?, 1);
    drop(collection);
    assert_eq!(iterator.next().expect("second iterator item")?, 2);
    drop(iterator);
    assert_eq!(python_object.getattr("calls")?.extract::<usize>()?, 2);

    let values = bindings::values(py)?;
    assert_eq!(values.get_item(py, -1)?, 30);
    assert_eq!(values.get(py, 0)?, Some(10));
    assert_eq!(values.get(py, 99)?, None);
    assert_eq!(values.iter(py)?, vec![10, 20, 30]);

    let keyed = bindings::keyed(py)?;
    assert_eq!(keyed.get_item(py, "answer")?, 42);
    assert_eq!(keyed.get_item(py, 0i64)?, 7);
    assert_eq!(keyed.get_by_key(py, "answer")?, Some(42));
    assert_eq!(keyed.get_by_key(py, "missing")?, None);
    assert!(keyed.get_item(py, "missing").unwrap_err().is_instance_of::<pyo3::exceptions::PyKeyError>(py));
    assert!(values.get_item(py, 99).unwrap_err().is_instance_of::<pyo3::exceptions::PyIndexError>(py));
    assert!(bindings::bad_value(py)?.get_item(py, "bad").unwrap_err().is_instance_of::<PyTypeError>(py));

    let mixed = bindings::mixed(py)?;
    let mut mixed_iterator = mixed.try_iter(py)?;
    assert_eq!(mixed_iterator.next().expect("valid first item")?, 1);
    assert!(mixed_iterator
        .next()
        .expect("second item is yielded")
        .unwrap_err()
        .is_instance_of::<PyTypeError>(py));

    assert_eq!(mixed_iterator.next().expect("iteration continues after conversion error")?, 3);
    assert!(mixed_iterator.next().is_none());

    let broken = bindings::broken(py)?;
    let mut broken_iterator = broken.try_iter(py)?;
    assert!(broken_iterator
        .next()
        .expect("Python iterator reports its failure")
        .unwrap_err()
        .is_instance_of::<PyRuntimeError>(py));

    println!("PASS: lazy typed collection iteration and generic item access");
    Ok(())
}

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        let code = std::ffi::CString::new(include_str!("../runtime.py"))
            .expect("runtime fixture CString");
        let runtime = pyo3::types::PyModule::from_code(
            py,
            code.as_c_str(),
            pyo3::ffi::c_str!("collection_protocol_runtime.py"),
            pyo3::ffi::c_str!("collection_protocol_runtime"),
        )?;
        use pyo3::types::PyAnyMethods as _;
        py.import("sys")?.getattr("modules")?.set_item("collection_protocol_runtime", runtime)?;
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
        .unwrap_or_else(|error| panic!("edition-{edition} consumer failed before exit: {error}"));
    assert!(
        output.status.success(),
        "edition-{edition} consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{bindings}",
        output.stdout,
        output.stderr
    );
    assert!(
        output
            .stdout
            .contains("PASS: lazy typed collection iteration"),
        "edition-{edition} consumer exited without runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
}
