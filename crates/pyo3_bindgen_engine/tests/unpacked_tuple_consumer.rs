//! Runtime regression for PEP 646 tuple annotations.

use pyo3_bindgen_engine::{Codegen, Config};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "unpacked_tuple_runtime";
const SOURCE: &str = r#"
def unpacked_result() -> tuple[int, *tuple[str, ...]]:
    return (7, "alpha", "beta")
"#;

#[test]
fn unpacked_tuple_return_extracts_every_value() {
    use pyo3::types::PyAnyMethods as _;

    // PEP 646 unpacking in built-in tuple annotations requires Python 3.11.
    // Check Python's version before Codegen compiles or evaluates the fixture source.
    pyo3::Python::initialize();
    let supported = pyo3::Python::attach(|py| -> pyo3::PyResult<bool> {
        Ok(py
            .import("sys")?
            .getattr("version_info")?
            .get_item(1)?
            .extract::<u8>()?
            >= 11)
    })
    .expect("inspect Python version before evaluating fixture");
    if !supported {
        println!("SKIP: PEP 646 tuple annotation requires Python 3.11+");
        return;
    }

    let bindings = Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .traverse_submodules(false)
            .generate_provenance(false)
            .build(),
    )
    .module_from_str(SOURCE, MODULE_NAME)
    .expect("register unpacked-tuple source")
    .generate_artifact_with_report()
    .expect("generate unpacked-tuple bindings")
    .artifact
    .contents()
    .to_owned();

    run_consumer(&bindings);
}

fn run_consumer(bindings: &str) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("unpacked_tuple")
        .expect("allocate bounded unpacked-tuple consumer");
    let root = consumer.path();
    fs::create_dir(root.join("src")).expect("create consumer src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname=\"unpacked_tuple_consumer\"\nversion=\"0.0.0\"\nedition=\"2024\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\"]}}\n",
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
        // Keep the fixture unevaluated on unsupported interpreters.
        let version = py.import("sys")?.getattr("version_info")?.get_item(1)?.extract::<u8>()?;
        if version < 11 {
            println!("SKIP: PEP 646 tuple annotation requires Python 3.11+");
            return Ok(());
        }

        use pyo3::types::PyAnyMethods as _;
        let code = std::ffi::CString::new(include_str!("../runtime.py"))
            .expect("runtime fixture CString");
        let runtime = pyo3::types::PyModule::from_code(
            py,
            code.as_c_str(),
            pyo3::ffi::c_str!("unpacked_tuple_runtime.py"),
            pyo3::ffi::c_str!("unpacked_tuple_runtime"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("unpacked_tuple_runtime", runtime)?;
        let result = arbitrary_outer::unpacked_tuple_runtime::unpacked_result(py)?;
        assert_eq!(result.len()?, 3, "unpacked tuple must preserve every value");
        assert_eq!(
            result.get_item(0)?.extract::<i64>()?,
            7,
            "unpacked tuple must preserve its fixed integer prefix"
        );
        assert_eq!(
            result.get_item(1)?.extract::<String>()?,
            "alpha",
            "unpacked tuple must preserve its first variadic string"
        );
        assert_eq!(
            result.get_item(2)?.extract::<String>()?,
            "beta",
            "unpacked tuple must preserve its second variadic string"
        );
        println!("PASS: unpacked tuple values extracted");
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
        .unwrap_or_else(|error| panic!("unpacked-tuple consumer failed before exit: {error}"));
    assert!(
        output.status.success(),
        "unpacked-tuple consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{bindings}",
        output.stdout,
        output.stderr
    );
    assert!(
        output
            .stdout
            .contains("PASS: unpacked tuple values extracted"),
        "unpacked-tuple consumer lacked runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
    println!("{}", output.stdout.trim_end());
}
