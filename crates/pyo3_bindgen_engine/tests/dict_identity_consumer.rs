//! Runtime coverage for identity-preserving Python dictionary arguments.

use pyo3_bindgen_engine::{Codegen, Config};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "dict_identity_runtime";
const SOURCE: &str = r#"
from typing import Any, Optional

def mutate(values: dict[str, Any]) -> None:
    values["mutated"] = True

def mutate_optional(values: Optional[dict[str, Any]]) -> None:
    if values is not None:
        values["optional_mutated"] = True

def count_optional(values: Optional[dict[str, int]]) -> int:
    return sum(values.values()) if values is not None else 0

def count(values: dict[str, int]) -> int:
    return sum(values.values())
"#;

#[test]
fn dictionary_handle_preserves_identity_and_maps_still_convert() {
    let bindings = Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .module_from_str(SOURCE, MODULE_NAME)
    .expect("register dictionary source")
    .generate_artifact_with_report()
    .expect("generate dictionary bindings")
    .artifact
    .contents()
    .to_owned();

    run_consumer(&bindings);
}

fn run_consumer(bindings: &str) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("dict_identity")
        .expect("allocate bounded dictionary consumer");
    let root = consumer.path();
    fs::create_dir(root.join("src")).expect("create consumer src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname=\"dict_identity_consumer\"\nversion=\"0.0.0\"\nedition=\"2024\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\"]}}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .expect("write consumer manifest");
    fs::write(root.join("src/bindings.rs"), bindings).expect("write generated bindings");
    fs::write(root.join("runtime.py"), SOURCE).expect("write Python runtime fixture");
    fs::write(
        root.join("src/main.rs"),
        r#"
mod arbitrary_outer { include!("bindings.rs"); }

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        use pyo3::types::{PyAnyMethods as _, PyDict, PyDictMethods as _};
        let code = std::ffi::CString::new(include_str!("../runtime.py"))
            .expect("runtime fixture CString");
        let runtime = pyo3::types::PyModule::from_code(
            py,
            code.as_c_str(),
            pyo3::ffi::c_str!("dict_identity_runtime.py"),
            pyo3::ffi::c_str!("dict_identity_runtime"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("dict_identity_runtime", runtime)?;

        let values = PyDict::new(py);
        values.set_item("before", true)?;
        arbitrary_outer::dict_identity_runtime::mutate(py, &values)?;
        assert!(
            values.contains("mutated")?,
            "dynamic dict arguments must retain the caller's dictionary identity"
        );
        arbitrary_outer::dict_identity_runtime::mutate_optional(py, None)?;
        arbitrary_outer::dict_identity_runtime::mutate_optional(py, Some(values.clone()))?;
        assert!(
            values.contains("optional_mutated")?,
            "Some dynamic dict arguments must retain the caller's identity"
        );

        // Rust maps still convert into a dynamic dictionary parameter.
        let hash_map = std::collections::HashMap::from([("a".to_owned(), 2_i64), ("b".to_owned(), 3)]);
        arbitrary_outer::dict_identity_runtime::mutate(py, hash_map.clone())?;
        let btree_map = std::collections::BTreeMap::from([("c".to_owned(), 7_i64)]);
        arbitrary_outer::dict_identity_runtime::mutate(py, &btree_map)?;

        // Typed dictionaries keep their `HashMap` API.
        assert_eq!(
            arbitrary_outer::dict_identity_runtime::count(py, &hash_map)?,
            5,
            "typed HashMap arguments must convert to Python dictionaries"
        );
        assert_eq!(
            arbitrary_outer::dict_identity_runtime::count_optional(py, None)?,
            0,
            "None must survive optional typed dictionary conversion"
        );
        assert_eq!(
            arbitrary_outer::dict_identity_runtime::count_optional(py, Some(hash_map))?,
            5,
            "Some typed HashMap arguments must convert with their values intact"
        );
        println!("PASS: dict identity preserved; HashMap and BTreeMap converted");
        Ok(())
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
        .unwrap_or_else(|error| panic!("dictionary consumer failed before exit: {error}"));
    assert!(
        output.status.success(),
        "dictionary consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{bindings}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("PASS: dict identity preserved"),
        "dictionary consumer lacked runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
    println!("{}", output.stdout.trim_end());
}
