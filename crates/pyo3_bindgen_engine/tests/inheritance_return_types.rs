use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const TYPES_SOURCE: &str = "
class EnvSpec:
    pass
";

const CHILD_SOURCE: &str = "
from gymnasium_inheritance import Wrapper

class ChildWrapper(Wrapper):
    pass
";

#[test]
fn inherited_optional_class_property_compiles_and_runs_in_consumer() {
    // Padding one inherited docstring makes the adaptive planner select the compact
    // inheritance model whose rule-(b) forwarder exposes this collision.
    let docstring =
        "Inherited environment metadata remains available through wrappers. ".repeat(80);
    let inherited_method = format!(
        "    def inherited_metadata(self) -> int:\n        \"\"\"{docstring}\"\"\"\n        return 1\n"
    );
    let root_source = format!(
        "from __future__ import annotations\nimport gymnasium_inheritance\nfrom typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from gymnasium_inheritance.types import EnvSpec\n\nclass Env:\n    spec: EnvSpec | None = None\n{inherited_method}\nclass Wrapper(Env):\n    @property\n    def spec(self) -> EnvSpec | None:\n        return None\n"
    );
    let generate = |options| {
        Codegen::new(Config {
            generate_dependencies: false,
            traverse_submodules: true,
            ..Config::default()
        })
        .with_generation_options(options)
        .module_from_str(TYPES_SOURCE, "gymnasium_inheritance.types")
        .expect("trusted Python type fixture should load")
        .module_from_str(&root_source, "gymnasium_inheritance")
        .expect("trusted Python owner fixture should load")
        .module_from_str(CHILD_SOURCE, "gymnasium_inheritance.child")
        .expect("trusted Python inheritance fixture should load")
        .generate_artifact_with_report()
        .expect("inheritance fixture should generate")
        .artifact
        .as_ref()
        .to_owned()
    };
    let generated = generate(GenerationOptions::new());
    let nested_classes_generated = generate(GenerationOptions::new().with_nested_classes(true));
    for (mode, artifact) in [
        ("default", generated.as_str()),
        ("nested_classes", nested_classes_generated.as_str()),
    ] {
        assert!(
            artifact.contains("pub trait ChildWrapperMethods: super::WrapperMethods {}"),
            "{mode} fixture must select the deduplicated inherited WrapperMethods model"
        );
        assert!(
            artifact.contains("<Self as super::WrapperMethods>::spec(self, py)"),
            "{mode} fixture must emit the spec forwarder through WrapperMethods"
        );
    }

    let mut consumer = bounded_consumer::OwnedTempDir::allocate("gym_inheritance")
        .expect("inheritance consumer tempdir should be allocated");
    fs::create_dir(consumer.path().join("src"))
        .expect("inheritance consumer source directory should be created");
    fs::write(consumer.path().join("src/bindings_default.rs"), generated)
        .expect("default generated bindings should be written");
    fs::write(
        consumer.path().join("src/bindings_nested_classes.rs"),
        nested_classes_generated,
    )
    .expect("nested-class generated bindings should be written");
    let python_source = format!(
        "import sys, types\nfor name in ('gymnasium_inheritance', 'gymnasium_inheritance.types'):\n    package = types.ModuleType(name)\n    package.__path__ = []\n    sys.modules[name] = package\ntypes_module = types.ModuleType('gymnasium_inheritance.types')\nexec({TYPES_SOURCE:?}, types_module.__dict__)\nsys.modules[types_module.__name__] = types_module\nroot_module = types.ModuleType('gymnasium_inheritance')\nroot_module.__path__ = []\nexec({root_source:?}, root_module.__dict__)\nsys.modules[root_module.__name__] = root_module\nchild_module = types.ModuleType('gymnasium_inheritance.child')\nexec({CHILD_SOURCE:?}, child_module.__dict__)\nsys.modules[child_module.__name__] = child_module\n"
    );
    let consumer_source = format!(
        r#"
use pyo3::prelude::*;
use pyo3::types::PyModule;
#[path = "bindings_default.rs"]
mod default_bindings;
#[path = "bindings_nested_classes.rs"]
mod nested_classes_bindings;
#[test]
fn generated_bindings_execute_with_the_inherited_property() -> PyResult<()> {{
    Python::attach(|py| {{
        let code = std::ffi::CString::new({python_source:?})
            .expect("fixed inheritance Python source must not contain NUL bytes");
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("gymnasium_inheritance.py"),
            pyo3::ffi::c_str!("gymnasium_inheritance"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("gymnasium_inheritance", module)?;
        let child_module = py.import("gymnasium_inheritance.child")?;
        let class = child_module.getattr("ChildWrapper")?;
        let child = default_bindings::gymnasium_inheritance::child::ChildWrapper::from_py_any(
            class.call0()?,
        )?;
        let value: Option<Bound<'_, PyAny>> = child.spec(py)?;
        assert!(value.is_none(), "default generated property should preserve None");
        let child = nested_classes_bindings::gymnasium_inheritance::child::ChildWrapper::from_py_any(
            class.call0()?,
        )?;
        let value: Option<Bound<'_, PyAny>> = child.spec(py)?;
        assert!(
            value.is_none(),
            "nested-class generated property should preserve None"
        );
        println!("inherited-optional-property-runtime-ok");
        Ok(())
    }})
}}
"#
    );
    fs::write(consumer.path().join("src/lib.rs"), consumer_source)
        .expect("inheritance consumer source should be written");
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_gym_inheritance_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("inheritance consumer manifest should be written");

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet", "--", "--nocapture"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"))
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_INCREMENTAL", "0");
    let result = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .expect("bounded inheritance consumer Cargo process should run");
    assert!(
        result.status.success(),
        "generated inheritance consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr
    );
    assert!(
        result
            .stdout
            .contains("inherited-optional-property-runtime-ok"),
        "consumer output did not prove the generated runtime call ran:\n{}",
        result.stdout
    );
}
