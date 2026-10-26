use pyo3_bindgen_engine::{Codegen, Config, ExternalIrMetadata, GenerationOptions, SchemaIr};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const SOURCE: &str = r#"
from typing import Any, Dict

class Base:
    def typed(self, value: int) -> int:
        return value + 1

    def opaque(self, value: Any) -> int:
        return int(value)

    def opaque_dict(self, value: Dict[Any, Any]) -> int:
        return len(value)

    def dynamic_return(self) -> Any:
        return {"ok": True}

    def observed(self) -> int:
        return self.typed(40)

    def optional(self, value: Any = 4) -> int:
        return int(value)

    def __call__(self, value: int) -> int:
        return value + 2

    @property
    def value(self) -> int:
        return getattr(self, "_value", 3)

    @value.setter
    def value(self, value: Any) -> None:
        self._value = int(value)

class Child(Base):
    def typed(self, value: int) -> int:
        return value + 10

"#;

const CONSUMER: &str = r##"
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};
mod live_dedup { include!("live_dedup.rs"); }
mod live_flat { include!("live_flat.rs"); }
mod ir_dedup { include!("ir_dedup.rs"); }
mod ir_flat { include!("ir_flat.rs"); }

macro_rules! check_live_dedup {
    ($bindings:ident, $module:ident, $py:ident) => {{
        use $bindings::$module::BaseMethods as _;
        use $bindings::PyObjectBase as _;
        fn generic_typed<T: $bindings::$module::BaseMethods + ?Sized>(
            value: &T,
            $py: Python<'_>,
        ) -> PyResult<i64> { value.typed($py, 1) }
        fn generic_opaque<T: $bindings::$module::BaseMethods>(
            value: &T,
            $py: Python<'_>,
        ) -> PyResult<i64> { value.opaque($py, "9") }

        let child = $bindings::$module::Child::from_py_any(
            $py.import("dyn_method_traits")?.getattr("Child")?.call0()?,
        )?;
        let dynamic_base: &dyn $bindings::$module::BaseMethods = &child;
        let converted_base = $bindings::$module::Base::from_py_any(
            dynamic_base.bind($py).clone(),
        )?;
        assert!(
            converted_base.downcast::<$bindings::$module::Child>($py).is_ok(),
            "base conversion should preserve the wrapped child type"
        );
        assert_eq!(dynamic_base.typed($py, 2)?, 12, "dyn base should dispatch to Child::typed");
        assert_eq!(generic_typed(dynamic_base, $py)?, 11, "generic base trait call should dispatch");
        assert_eq!(dynamic_base.observed($py)?, 50, "inherited method should call the child override");
        assert_eq!(
            dynamic_base.optional_builder($py)?.with_value(8)?.call()?,
            8,
            "optional argument builder should pass the supplied value"
        );
        assert_eq!(generic_opaque(&child, $py)?, 9, "opaque argument should remain callable through a generic bound");
        assert_eq!(child.opaque_builder($py, 11)?.call()?, 11, "opaque argument builder should pass its value");
        let dict = PyDict::new($py);
        dict.set_item("key", "value")?;
        assert_eq!(child.opaque_dict($py, dict)?, 1, "opaque dictionary argument should reach Python");
        assert!(
            dynamic_base.dynamic_return($py)?.get_item("ok")?.extract::<bool>()?,
            "dynamic return should preserve the returned mapping"
        );
        child.set_value($py, 17)?;
        assert_eq!(dynamic_base.value($py)?, 17, "setter should update the inherited property");
        assert!(
            child.downcast::<$bindings::$module::Base>($py).is_ok(),
            "child wrapper should downcast to its base type"
        );

        // Rust 1.85 does not allow dyn ChildMethods to upcast to dyn BaseMethods.
        let dynamic_child: &dyn $bindings::$module::ChildMethods = &child;
        assert_eq!(dynamic_child.observed($py)?, 50, "child trait should expose inherited behavior");

        let callable = $bindings::$module::Base::from_py_any(
            $py.import("dyn_method_traits")?.getattr("Base")?.call0()?,
        )?;
        assert!(
            callable.try_downcast::<$bindings::$module::Child>($py)?.is_none(),
            "base instance should not downcast to the more specific child type"
        );
        assert!(
            callable.downcast::<$bindings::$module::Child>($py).is_err(),
            "checked child downcast should reject a base instance"
        );
        let callable_trait: &dyn $bindings::$module::BaseMethods = &callable;
        assert!(
            $bindings::$module::Child::from_py_any(callable_trait.bind($py).clone()).is_err(),
            "child wrapper construction should reject a base instance"
        );
        assert_eq!(callable_trait.call($py, 5)?, 7, "callable trait should invoke __call__");
        assert_eq!(callable_trait.value($py)?, 3, "base property should return its default value");
        Ok::<(), pyo3::PyErr>(())
    }};
}

macro_rules! check_live_flat {
    ($bindings:ident, $module:ident, $py:ident) => {{
        use $bindings::$module::ChildMethods as _;
        fn generic_typed<T: $bindings::$module::BaseMethods + ?Sized>(
            value: &T,
            $py: Python<'_>,
        ) -> PyResult<i64> { value.typed($py, 1) }

        let base = $bindings::$module::Base::from_py_any(
            $py.import("dyn_method_traits")?.getattr("Base")?.call0()?,
        )?;
        let dynamic_base: &dyn $bindings::$module::BaseMethods = &base;
        assert_eq!(dynamic_base.typed($py, 2)?, 3, "dyn base should call the base implementation");
        assert_eq!(generic_typed(dynamic_base, $py)?, 2, "generic base trait call should dispatch");
        assert_eq!(dynamic_base.optional_builder($py)?.with_value(8)?.call()?, 8, "optional builder should pass the supplied value");
        assert!(
            dynamic_base.dynamic_return($py)?.get_item("ok")?.extract::<bool>()?,
            "dynamic return should preserve the returned mapping"
        );
        assert_eq!(dynamic_base.value($py)?, 3, "base property should return its default value");

        let child = $bindings::$module::Child::from_py_any(
            $py.import("dyn_method_traits")?.getattr("Child")?.call0()?,
        )?;
        let dynamic_child: &dyn $bindings::$module::ChildMethods = &child;
        assert_eq!(dynamic_child.typed($py, 2)?, 12, "dyn child should call the child override");
        assert_eq!(dynamic_child.observed($py)?, 50, "inherited method should call the child override");
        assert_eq!(child.opaque_builder($py, 11)?.call()?, 11, "opaque argument builder should pass its value");
        let dict = PyDict::new($py);
        dict.set_item("key", "value")?;
        assert_eq!(child.opaque_dict($py, dict)?, 1, "opaque dictionary argument should reach Python");
        child.set_value($py, 17)?;
        assert_eq!(dynamic_child.value($py)?, 17, "setter should update the inherited property");

        let callable_trait: &dyn $bindings::$module::BaseMethods = &base;
        assert_eq!(callable_trait.call($py, 5)?, 7, "callable trait should invoke __call__");
        Ok::<(), pyo3::PyErr>(())
    }};
}

macro_rules! check_external_overload_dedup {
    ($bindings:ident, $py:ident) => {{
        let base = $bindings::dyn_overload_ir::Base::from_py_any(
            $py.import("dyn_overload_ir")?.getattr("Base")?.call0()?,
        )?;
        let child = $bindings::dyn_overload_ir::Child::from_py_any(
            $py.import("dyn_overload_ir")?.getattr("Child")?.call0()?,
        )?;
        let dynamic: &dyn $bindings::dyn_overload_ir::BaseMethods = &child;
        assert_eq!(dynamic.choose_overload_1($py, 2)?, 32, "dynamic base trait should select the integer overload");
        assert_eq!(base.choose_overload_2($py, "2")?, 32, "base wrapper should select the string overload");
        let dynamic_child: &dyn $bindings::dyn_overload_ir::ChildMethods = &child;
        assert_eq!(dynamic_child.choose_overload_1($py, 3)?, 33, "child trait should inherit the integer overload");
        Ok::<(), pyo3::PyErr>(())
    }};
}

macro_rules! check_external_overload_flat {
    ($bindings:ident, $py:ident) => {{
        let base = $bindings::dyn_overload_ir::Base::from_py_any(
            $py.import("dyn_overload_ir")?.getattr("Base")?.call0()?,
        )?;
        let child = $bindings::dyn_overload_ir::Child::from_py_any(
            $py.import("dyn_overload_ir")?.getattr("Child")?.call0()?,
        )?;
        let dynamic_base: &dyn $bindings::dyn_overload_ir::BaseMethods = &base;
        assert_eq!(dynamic_base.choose_overload_1($py, 2)?, 32, "dynamic base trait should select the integer overload");
        assert_eq!(base.choose_overload_2($py, "2")?, 32, "base wrapper should select the string overload");
        let dynamic_child: &dyn $bindings::dyn_overload_ir::ChildMethods = &child;
        assert_eq!(dynamic_child.choose_overload_1($py, 3)?, 33, "child trait should inherit the integer overload");
        Ok::<(), pyo3::PyErr>(())
    }};
}
#[test]
fn generated_traits_work_as_dyn_objects() -> PyResult<()> {
    Python::attach(|py| {
        let code = std::ffi::CString::new(r#"from typing import Any, Dict
class Base:
    def typed(self, value: int) -> int: return value + 1
    def opaque(self, value: Any) -> int: return int(value)
    def opaque_dict(self, value: Dict[Any, Any]) -> int: return len(value)
    def dynamic_return(self) -> Any: return {"ok": True}
    def observed(self) -> int: return self.typed(40)
    def optional(self, value: Any = 4) -> int: return int(value)
    def __call__(self, value: int) -> int: return value + 2
    @property
    def value(self) -> int: return getattr(self, "_value", 3)
    @value.setter
    def value(self, value: Any) -> None: self._value = int(value)
class Child(Base):
    def typed(self, value: int) -> int: return value + 10
"#).unwrap();
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("dyn_method_traits.py"),
            pyo3::ffi::c_str!("dyn_method_traits"),
        )?;
        py.import("sys")?
            .getattr("modules")?
            .set_item("dyn_method_traits", module)?;
        let ir_code = std::ffi::CString::new(r#"class Base:
    def choose(self, value): return int(value) + 30
class Child(Base): pass
"#).unwrap();
        let ir_module = PyModule::from_code(
            py,
            &ir_code,
            pyo3::ffi::c_str!("dyn_overload_ir.py"),
            pyo3::ffi::c_str!("dyn_overload_ir"),
        )?;
        py.import("sys")?
            .getattr("modules")?
            .set_item("dyn_overload_ir", ir_module)?;
        check_live_dedup!(live_dedup, dyn_method_traits, py);
        check_live_flat!(live_flat, dyn_method_traits, py);
        check_external_overload_dedup!(ir_dedup, py);
        check_external_overload_flat!(ir_flat, py);
        Ok(())
    })
}
"##;

fn generate_live(deduplicate: bool) -> String {
    Codegen::new(Config {
        deduplicate_inherited_members: deduplicate,
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(GenerationOptions::new().with_call_builders(true))
    .module_from_str(SOURCE, "dyn_method_traits")
    .expect("trusted Python hierarchy should load")
    .generate_artifact_with_report()
    .expect("small method hierarchy should generate")
    .artifact
    .contents()
    .to_owned()
}

fn generate_external(deduplicate: bool) -> String {
    let schema: SchemaIr = serde_json::from_value(json!({
        "modules": [{
            "name": "dyn_overload_ir",
            "is_package": false,
            "classes": [{
                "name": "dyn_overload_ir.Base",
                "base_classes": [],
                "methods": [{
                    "name": "dyn_overload_ir.Base.choose",
                    "kind": {"Method": {"method_type": "Instance"}},
                    "params": [
                        {"name": "self", "kind": "PositionalOrKeyword", "annotation": "", "has_default": false},
                        {"name": "value", "kind": "PositionalOrKeyword", "annotation": "", "has_default": false}
                    ],
                    "return_type": "",
                    "docstring": null
                }],
                "properties": []
            }, {
                "name": "dyn_overload_ir.Child",
                "base_classes": ["dyn_overload_ir.Base"],
                "methods": [],
                "properties": []
            }]
        }]
    }))
    .expect("external hierarchy schema should parse");
    let schema_bytes = serde_json::to_vec(&schema).expect("canonical schema bytes");
    let digest = format!("{:x}", Sha256::digest(&schema_bytes));
    let extensions = json!({
        "pyo3_bindgen.overloads": {
            "schema_identity": {
                "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                "sha256": digest,
                "bytes": schema_bytes.len()
            },
            "groups": [{
                "path": "dyn_overload_ir.Base.choose",
                "kind": {"Method": {"method_type": "Instance"}},
                "signatures": [
                    {"parameters": [{"name": "self", "kind": "positional_or_keyword", "annotation": "", "has_default": false}, {"name": "value", "kind": "positional_or_keyword", "annotation": "int", "has_default": false}], "return_type": "int"},
                    {"parameters": [{"name": "self", "kind": "positional_or_keyword", "annotation": "", "has_default": false}, {"name": "value", "kind": "positional_or_keyword", "annotation": "Any", "has_default": false}], "return_type": "int"}
                ]
            }]
        }
    });
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("overload metadata JSON"),
    )
    .expect("metadata should match its schema");
    Codegen::new(Config {
        deduplicate_inherited_members: deduplicate,
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(
        GenerationOptions::new()
            .with_overloads(true)
            .with_call_builders(true),
    )
    .with_external_ir_metadata(metadata)
    .expect("attach overload metadata before registration")
    .modules_from_ir(schema)
    .expect("register external hierarchy")
    .generate_artifact_with_report()
    .expect("external hierarchy should generate")
    .artifact
    .contents()
    .to_owned()
}

#[test]
fn dyn_method_traits_compile_and_run_for_editions_2021_and_2024() {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("dyn_method_traits")
        .expect("consumer tempdir should be allocated");
    fs::create_dir(consumer.path().join("src")).unwrap();
    for (name, source) in [
        ("live_dedup.rs", generate_live(true)),
        ("live_flat.rs", generate_live(false)),
        ("ir_dedup.rs", generate_external(true)),
        ("ir_flat.rs", generate_external(false)),
    ] {
        fs::write(consumer.path().join("src").join(name), source).unwrap();
    }
    fs::write(consumer.path().join("src/main.rs"), CONSUMER).unwrap();

    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"dyn_method_traits_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\nrust-version = \"1.85\"\npublish = false\n[workspace]\n[dependencies]\npyo3 = {{ version = \"={}\", default-features = false, features = [\"auto-initialize\"] }}\n",
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .unwrap();
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["test", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("dyn method consumer failed before exit: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} dynamic method consumer failed: {}\n{}",
            output.stdout,
            output.stderr
        );
        assert!(
            output.stdout.contains("1 passed"),
            "edition-{edition} consumer should run its dynamic trait test:\n{}",
            output.stdout
        );
    }
}
