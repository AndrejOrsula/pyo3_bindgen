#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    Codegen, GenerationOptions, StubOptions, StubTargetProfile, produce_stubs,
};
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn write(root: &std::path::Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn stub_fixture(root: &std::path::Path) {
    write(root, "dep.pyi", "class Item:\n    label: str\n");
    write(root, "pkg/__init__.pyi", "");
    write(
        root,
        "pkg/base.pyi",
        "from typing import Any, List, overload\nfrom dep import Item\n\nclass dep: ...\nclass Name: ...\nclass Base:\n    def __init__(self, value: int) -> None: ...\n    @staticmethod\n    def inherited_static() -> str: ...\n    @classmethod\n    def from_item(cls, value: Item) -> 'Base': ...\n    @staticmethod\n    def item_round_trip(value: Item) -> Item: ...\n    @staticmethod\n    def item_list_round_trip(values: List[Item]) -> List[Item]: ...\n    @staticmethod\n    def local_round_trip(value: Name) -> Name: ...\n    @staticmethod\n    def unresolved(value: Unknown) -> Unknown: ...\n    @staticmethod\n    def primitive(value: int) -> int: ...\n    @staticmethod\n    def dynamic(value: Any) -> Any: ...\n    @overload\n    @classmethod\n    def parse(cls, value: int) -> int: ...\n    @overload\n    @classmethod\n    def parse(cls, value: str) -> str: ...\n    @classmethod\n    def parse(cls, value): ...\n",
    );
    write(
        root,
        "pkg/child.pyi",
        "import builtins\nfrom pkg.base import Base\n\nclass dep: ...\nclass LocalItem: ...\nclass Name: ...\nclass Unknown: ...\nclass int: ...\nclass Any: ...\nclass Child(Base): ...\n\nclass Root:\n    @staticmethod\n    def choose() -> str: ...\nclass Left(Root):\n    @staticmethod\n    def choose() -> str: ...\nclass Right(Root): ...\nclass Diamond(Left, Right): ...\nclass Reverse(Right, Left): ...\nclass AttributeShadow(Left):\n    choose: builtins.int\nclass MethodShadow(Left):\n    def choose(self, value: builtins.int) -> bool: ...\n",
    );
}

fn runtime_fixture(root: &std::path::Path) {
    write(
        root,
        "dep.py",
        "class Item:\n    def __init__(self, label):\n        self.label = label\n",
    );
    write(root, "pkg/__init__.py", "");
    write(
        root,
        "pkg/base.py",
        "from dep import Item\nclass dep:\n    pass\nclass Name:\n    pass\nclass Base:\n    def __init__(self, value):\n        self.value = value\n        self.created_as = type(self).__module__ + '.' + type(self).__name__\n    @staticmethod\n    def inherited_static():\n        return 'base-static'\n    @classmethod\n    def from_item(cls, value):\n        return cls(value.label)\n    @staticmethod\n    def item_round_trip(value):\n        return value\n    @staticmethod\n    def item_list_round_trip(values):\n        return values\n    @staticmethod\n    def local_round_trip(value):\n        return value\n    @staticmethod\n    def unresolved(value):\n        return value\n    @staticmethod\n    def primitive(value):\n        return value + 1\n    @staticmethod\n    def dynamic(value):\n        return value\n    @classmethod\n    def parse(cls, value):\n        if isinstance(value, int):\n            return value + 10\n        return cls.__module__ + '.' + cls.__name__ + ':' + value\n",
    );
    write(
        root,
        "pkg/child.py",
        "from pkg.base import Base\nclass dep:\n    pass\nclass LocalItem:\n    pass\nclass Name:\n    pass\nclass Unknown:\n    pass\nclass int:\n    pass\nclass Any:\n    pass\nclass Child(Base):\n    pass\nclass Root:\n    @staticmethod\n    def choose():\n        return 'root'\nclass Left(Root):\n    @staticmethod\n    def choose():\n        return 'left'\nclass Right(Root):\n    pass\nclass Diamond(Left, Right):\n    pass\nclass Reverse(Right, Left):\n    pass\nclass AttributeShadow(Left):\n    choose = 17\nclass MethodShadow(Left):\n    def choose(self, value):\n        return value == 5\n",
    );
}

#[test]
fn inherited_stub_bindings_run_against_python_runtime_in_both_editions() {
    let stubs = bounded_consumer::OwnedTempDir::allocate("stub_inheritance_sources").unwrap();
    stub_fixture(stubs.path());
    let runtime = bounded_consumer::OwnedTempDir::allocate("stub_inheritance_runtime").unwrap();
    runtime_fixture(runtime.path());

    let output = produce_stubs(
        StubOptions::new(StubTargetProfile::new(3, 8, "linux").unwrap())
            .with_source_root(stubs.path())
            .with_module_name("pkg.child"),
    )
    .expect("produce static stubs without executing Python");
    assert!(output.complete(), "{:?}", output.diagnostics());

    let report = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_overloads(true))
        .modules_from_stub(output)
        .expect("register the stub graph and replay overload metadata")
        .generate_artifact_with_report()
        .expect("generate inherited bindings");
    let generated = report.artifact.as_ref();
    assert!(
        generated.contains("parse_overload_1") && generated.contains("parse_overload_2"),
        "inherited overload signatures must replay at the child path:\n{generated}"
    );

    let mut consumer =
        bounded_consumer::OwnedTempDir::allocate("stub_inheritance_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/main.rs"),
        r#"
use pyo3::prelude::*;
use pyo3::types::PyAnyMethods;
include!("bindings.rs");

fn main() -> PyResult<()> {
    Python::attach(|py| {
        let root = std::env::var("PYO3_BINDGEN_STUB_RUNTIME_ROOT")
            .expect("runtime fixture root is supplied by the parent test");
        py.import("sys")?.getattr("path")?.call_method1("insert", (0, root))?;
        use pkg::child::{AttributeShadow, Child, Diamond, MethodShadow, Reverse};

        let child = Child::new(py, 23)?;
        assert_eq!(
            child.as_any(py).getattr("created_as")?.extract::<String>()?,
            "pkg.child.Child"
        );
        assert_eq!(Child::inherited_static(py)?, "base-static");

        let item = dep::Item::from_py_any(
            py.import("dep")?.getattr("Item")?.call1(("kept",))?,
        )?;
        let from_item = Child::from_item(py, &item)?;
        assert_eq!(
            from_item.as_any(py).getattr("__class__")?.getattr("__module__")?.extract::<String>()?,
            "pkg.child"
        );
        assert_eq!(
            from_item.as_any(py).getattr("__class__")?.getattr("__name__")?.extract::<String>()?,
            "Child"
        );
        let round_trip = Child::item_round_trip(py, &item)?;
        assert!(round_trip.as_any(py).is(item.as_any(py)));
        assert_eq!(round_trip.label(py)?, "kept");
        let list_round_trip =
            Child::item_list_round_trip(py, std::slice::from_ref(&item))?;
        assert_eq!(list_round_trip.len(), 1);
        assert!(list_round_trip[0].as_any(py).is(item.as_any(py)));

        let base_name = pkg::base::Name::from_py_any(
            py.import("pkg.base")?.getattr("Name")?.call0()?,
        )?;
        let local_round_trip = Child::local_round_trip(py, &base_name)?;
        assert!(local_round_trip.as_any(py).is(base_name.as_any(py)));

        let unknown = py.import("pkg.child")?.getattr("Unknown")?.call0()?;
        let unresolved = Child::unresolved(py, unknown.as_any())?;
        assert!(unresolved.is(unknown.as_any()));
        assert_eq!(Child::primitive(py, 6)?, 7);
        let dynamic_input = py.import("pkg.child")?.getattr("Any")?.call0()?;
        let dynamic = Child::dynamic(py, dynamic_input.as_any())?;
        assert!(dynamic.is(dynamic_input.as_any()));

        assert_eq!(Child::parse_overload_1(py, 7)?, 17);
        assert_eq!(Child::parse_overload_2(py, "text")?, "pkg.child.Child:text");

        assert_eq!(Diamond::choose(py)?, "left");
        assert_eq!(Reverse::choose(py)?, "left");
        let mro = py.import("pkg.child")?.getattr("Diamond")?.getattr("__mro__")?;
        let names = mro
            .try_iter()?
            .map(|item| item?.getattr("__name__")?.extract::<String>())
            .collect::<PyResult<Vec<_>>>()?;
        assert_eq!(names, ["Diamond", "Left", "Right", "Root", "object"]);
        let attribute_shadow = py
            .import("pkg.child")?
            .getattr("AttributeShadow")?;
        assert_eq!(attribute_shadow.getattr("choose")?.extract::<i64>()?, 17);
        let attribute_shadow = AttributeShadow::from_py_any(attribute_shadow.call0()?)?;
        assert_eq!(attribute_shadow.choose(py)?, 17);
        let method_shadow = MethodShadow::from_py_any(
            py.import("pkg.child")?.getattr("MethodShadow")?.call0()?,
        )?;
        assert!(method_shadow.choose(py, 5)?);

        println!("stub-inheritance-runtime-passed");
        Ok(())
    })
}

"#,
    )
    .unwrap();

    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"pyo3_bindgen_stub_inheritance_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
            ),
        )
        .unwrap();
        let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("PYO3_BINDGEN_STUB_RUNTIME_ROOT", runtime.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("edition-{edition} stub consumer failed: {error}"));
        assert!(
            result.status.success(),
            "edition-{edition} generated consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{generated}",
            result.stdout,
            result.stderr
        );
        assert!(
            result.stdout.contains("stub-inheritance-runtime-passed"),
            "edition-{edition} consumer exited without runtime assertions:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
}
