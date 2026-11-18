#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    Codegen, FunctionKindIr, MethodKindIr, ParameterKindIr, StubOptions, StubTargetProfile,
    produce_stubs,
};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn options(root: &bounded_consumer::OwnedTempDir) -> StubOptions {
    StubOptions::new(StubTargetProfile::try_new(3, 10, "linux").unwrap())
        .with_source_root(root.path())
        .with_module_name("stub_new_semantics")
}

#[test]
fn implicit_special_methods_match_python_binding_through_generated_runtime_calls() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_new_semantics").unwrap();
    fs::write(
        root.path().join("stub_new_semantics.pyi"),
        "class Widget:\n    def __new__(cls, value: int) -> Widget: ...\n    def __init__(self, value: int) -> None: ...\n\nclass Number:\n    def __new__(cls, value: int) -> int: ...\n\nclass ExplicitStatic:\n    @staticmethod\n    def __new__(cls, value: int) -> int: ...\n\nclass ExplicitClass:\n    @classmethod\n    def __new__(cls, value: int) -> int: ...\n\nclass Base:\n    def __init_subclass__(cls, token: str = 'child') -> None: ...\n    def __class_getitem__(cls, key: int) -> str: ...\n\nclass ExplicitStaticHook:\n    @staticmethod\n    def __class_getitem__(cls, key: int) -> str: ...\n\nclass ExplicitClassHook:\n    @classmethod\n    def __init_subclass__(cls, token: str = 'child') -> None: ...\n\nclass Plain:\n    def __init__(self, value: int) -> None: ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(&root)).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let classes = &output.schema().modules[0].classes;
    let widget = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.Widget")
        .unwrap();
    let constructor = widget
        .methods
        .iter()
        .find(|method| method.name == "stub_new_semantics.Widget.__new__")
        .unwrap();
    assert_eq!(
        constructor.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        }
    );
    assert_eq!(constructor.params.len(), 2);
    assert_eq!(constructor.params[0].name, "cls");
    assert_eq!(
        constructor.params[0].kind,
        ParameterKindIr::PositionalOrKeyword
    );
    assert_eq!(constructor.params[1].name, "value");

    let number = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.Number")
        .unwrap();
    assert_eq!(
        number.methods[0].kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        }
    );
    assert_eq!(number.methods[0].params[0].name, "cls");
    assert_eq!(number.methods[0].params.len(), 2);

    let explicit_static = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.ExplicitStatic")
        .unwrap()
        .methods
        .first()
        .unwrap();
    assert_eq!(
        explicit_static.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        }
    );
    assert_eq!(explicit_static.params[0].name, "cls");
    assert_eq!(explicit_static.params.len(), 2);

    let explicit_class = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.ExplicitClass")
        .unwrap()
        .methods
        .first()
        .unwrap();
    assert_eq!(
        explicit_class.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Class,
        }
    );
    assert_eq!(explicit_class.params.len(), 1);
    assert_eq!(explicit_class.params[0].name, "value");

    let plain = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.Plain")
        .unwrap()
        .methods
        .first()
        .unwrap();
    assert_eq!(plain.name, "stub_new_semantics.Plain.__init__");
    assert_eq!(
        plain.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor,
        }
    );

    let base = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.Base")
        .unwrap();
    for (name, parameter) in [("__init_subclass__", "token"), ("__class_getitem__", "key")] {
        let method = base
            .methods
            .iter()
            .find(|method| method.name.ends_with(name))
            .unwrap();
        assert_eq!(
            method.kind,
            FunctionKindIr::Method {
                method_type: MethodKindIr::Class,
            }
        );
        assert_eq!(method.params.len(), 1);
        assert_eq!(method.params[0].name, parameter);
    }

    let explicit_static_hook = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.ExplicitStaticHook")
        .unwrap()
        .methods
        .first()
        .unwrap();
    assert_eq!(
        explicit_static_hook.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static,
        }
    );
    assert_eq!(explicit_static_hook.params[0].name, "cls");
    assert_eq!(explicit_static_hook.params.len(), 2);

    let explicit_class_hook = classes
        .iter()
        .find(|class| class.name == "stub_new_semantics.ExplicitClassHook")
        .unwrap()
        .methods
        .first()
        .unwrap();
    assert_eq!(
        explicit_class_hook.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Class,
        }
    );
    assert_eq!(explicit_class_hook.params.len(), 1);
    assert_eq!(explicit_class_hook.params[0].name, "token");

    let generated = Codegen::default()
        .modules_from_stub(output)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .as_ref()
        .to_owned();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("stub_new_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        r#"
use pyo3::{prelude::*, types::PyModule};
include!("bindings.rs");

#[test]
fn generated_new_call_passes_cls_once_and_retains_the_explicit_parameter() -> PyResult<()> {
    Python::attach(|py| {
        let code = std::ffi::CString::new(
            "class Widget:\n    def __new__(cls, value):\n        instance = object.__new__(cls)\n        instance.value = value\n        return instance\n    def __init__(self, value): pass\nclass Number:\n    def __new__(cls, value): return 100 + value\nclass Base:\n    def __init_subclass__(cls, token='child'):\n        cls.token = token\n    def __class_getitem__(cls, key): return cls.__name__ + ':' + str(key)\nclass Derived(Base, token='created'): pass\n",
        )
        .unwrap();
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("stub_new_semantics.py"),
            pyo3::ffi::c_str!("stub_new_semantics"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("stub_new_semantics", module.clone())?;
        let widget = module.getattr("Widget")?;
        let instance = stub_new_semantics::Widget::__new__(py, &widget, 7)?;
        assert!(instance.as_any(py).is_instance(&widget)?);
        assert_eq!(instance.as_any(py).getattr("value")?.extract::<i64>()?, 7);
        let number = module.getattr("Number")?;
        assert_eq!(stub_new_semantics::Number::__new__(py, &number, 7)?, 107);
        let base = module.getattr("Base")?;
        stub_new_semantics::Base::__init_subclass__(py, "manual")?;
        assert_eq!(stub_new_semantics::Base::__class_getitem__(py, 7)?, "Base:7");
        assert_eq!(base.getattr("token")?.extract::<String>()?, "manual");
        assert_eq!(base.get_item(8i64)?.extract::<String>()?, "Base:8");
        assert_eq!(
            module
                .getattr("Derived")?
                .getattr("token")?
                .extract::<String>()?,
            "created"
        );
        assert_eq!(widget.call1((9,))?.getattr("value")?.extract::<i64>()?, 9);
        println!("stub-special-method-runtime-passed");
        Ok(())
    })
}
"#,
    )
    .unwrap();

    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_stub_new_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet", "--", "--nocapture"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    let result = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap();
    assert!(
        result.status.success(),
        "generated __new__ consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr
    );
    assert!(
        result.stdout.contains("stub-special-method-runtime-passed"),
        "generated runtime test marker missing:\n{}\n{}",
        result.stdout,
        result.stderr
    );
}
