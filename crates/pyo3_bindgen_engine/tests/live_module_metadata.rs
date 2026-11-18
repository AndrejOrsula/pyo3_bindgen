#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

use pyo3::types::{PyAnyMethods, PyList};
use pyo3_bindgen_engine::{Codegen, Config};
use std::process::Command;
use std::{env, error, fs};

fn generate(source: &str, name: &str) -> Result<String, Box<dyn error::Error>> {
    let tokens = Codegen::new(Config::builder().generate_provenance(false).build())
        .module_from_str(source, name)?
        .generate()?;
    Ok(prettyplease::unparse(&syn::parse2(tokens)?))
}

#[test]
fn non_string_class_module_metadata_is_rejected_without_string_conversion() {
    let source = r#"
import builtins

class BadOrigin:
    def __str__(self):
        builtins._pyo3_bindgen_metadata_str_calls.append("called")
        return "live_module_metadata_bad_object"

class Invalid:
    pass

Invalid.__module__ = BadOrigin()
"#;

    pyo3::Python::initialize();
    let (result, str_was_called) = pyo3::Python::attach(|py| {
        use pyo3::types::PyListMethods;

        let builtins = py.import(pyo3::intern!(py, "builtins"))?;
        let calls = PyList::empty(py);
        builtins.setattr("_pyo3_bindgen_metadata_str_calls", &calls)?;
        let result = generate(source, "live_module_metadata_bad_object");
        let str_was_called = calls.len() != 0;
        builtins.delattr("_pyo3_bindgen_metadata_str_calls")?;
        Ok::<_, pyo3::PyErr>((result, str_was_called))
    })
    .unwrap();
    let error = result.expect_err("a class with non-string __module__ must fail acquisition");
    assert!(
        !str_was_called,
        "validation must reject the object without calling its __str__: {error}"
    );
}

#[test]
fn class_module_none_is_rejected() {
    let source = "class Invalid:\n    pass\nInvalid.__module__ = None\n";
    assert!(
        generate(source, "live_module_metadata_class_none").is_err(),
        "classes require a string defining module"
    );
}

#[test]
fn string_subclass_module_metadata_uses_its_string_content() {
    let source = r#"
class ModuleName(str):
    def __str__(self):
        raise RuntimeError("string subclass conversion was invoked")

class Valid:
    pass

Valid.__module__ = ModuleName("live_module_metadata_string_subclass")
"#;
    let generated = generate(source, "live_module_metadata_string_subclass")
        .expect("a string subclass is valid defining-module metadata");
    assert!(
        generated.contains("pub struct Valid"),
        "string subclass content must resolve the class to the current module:\n{generated}"
    );
}

#[test]
fn builtin_descriptor_without_module_metadata_keeps_its_existing_class_behavior() {
    let source = "class ListMethods(list):\n    append = list.append\n";
    let generated = generate(source, "live_module_metadata_descriptor")
        .expect("built-in descriptors may lack __module__ metadata");
    assert!(
        generated.contains("fn append"),
        "a built-in method descriptor missing __module__ must remain available:\n{generated}"
    );
}

#[test]
fn callable_none_origins_bind_through_the_owner_and_run() {
    let source = "
from math import sqrt

def python_function(value: int) -> int:
    return value + 1

python_function.__module__ = None

class Widget:
    def __init__(self, value: int):
        self.value = value

    def python_method(self, value: int) -> int:
        return self.value + value

Widget.python_method.__module__ = None

c_builtin = str.maketrans
assert c_builtin.__module__ is None

plain_value = object()
";
    let generated = generate(source, "live_module_metadata")
        .expect("callable None and ordinary missing metadata must be accepted");

    assert!(
        generated.contains("pub fn python_function") && generated.contains("fn python_method"),
        "None-origin functions and methods must remain in the generated surface:\n{generated}"
    );
    assert!(
        generated.contains("pub fn c_builtin"),
        "a C builtin with None origin must remain in the generated surface:\n{generated}"
    );
    assert!(
        generated.contains("pub fn plain_value"),
        "an ordinary value missing __module__ must retain its attribute behavior:\n{generated}"
    );
    assert!(
        generated.contains("pub fn sqrt"),
        "an imported callable must remain a module re-export:\n{generated}"
    );

    let mut working_directory = bounded_consumer::OwnedTempDir::allocate("live_module_metadata")
        .expect("consumer directory must be allocated exclusively");
    let crate_dir = working_directory.path().to_owned();
    fs::create_dir(crate_dir.join("src")).unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        crate_dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "pyo3_bindgen_live_module_metadata_consumer"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
pyo3 = {{ version = "={pyo3_version}", features = ["auto-initialize"] }}
"#
        ),
    )
    .unwrap();
    fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            "{generated}

#[cfg(test)]
mod tests {{
    use super::live_module_metadata::{{self, Widget, WidgetMethods}};

    #[test]
    fn callable_wrappers_use_the_exposed_owner() -> pyo3::PyResult<()> {{
        pyo3::Python::attach(|py| {{
            live_module_metadata::pyo3_embed_python_source_code(py)?;
            assert_eq!(live_module_metadata::python_function(py, 4)?, 5);
            let widget = Widget::new(py, 10)?;
            assert_eq!(widget.python_method(py, 7)?, 17);
            Ok(())
        }})
    }}
}}
"
        ),
    )
    .unwrap();

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .arg("test")
        .arg("--lib")
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", crate_dir.join("target"));
    let output = working_directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| {
            panic!(
                "generated defining-module consumer failed: {error}\nstdout:\n{}\nstderr:\n{}",
                error.stdout(),
                error.stderr()
            )
        });
    assert!(
        output.status.success(),
        "generated defining-module consumer failed\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("running 1 test")
            && output
                .stdout
                .contains("test tests::callable_wrappers_use_the_exposed_owner ... ok"),
        "consumer command must execute the single intended runtime oracle:\n{}",
        output.stdout
    );
}
