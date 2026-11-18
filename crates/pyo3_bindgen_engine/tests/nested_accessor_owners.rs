use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use std::fmt::Write as _;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const SOURCE: &str = r#"
class Base:
    class Inner:
        def __init__(self, value: int):
            self.value = value

    def __init__(self):
        self._base_item = Base.Inner(17)
        self._derived_item = None

    @property
    def item(self) -> "Inner":
        return self._base_item


class Derived(Base):
    class Inner:
        def __init__(self, value: int):
            self.value = value

    @Base.item.setter
    def item(self, value: "Inner"):
        self._derived_item = value
"#;

fn generate(deduplicate: bool, selected: bool) -> String {
    let config = Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        deduplicate_inherited_members: deduplicate,
        ..Config::default()
    };
    let mut codegen = Codegen::new(config)
        .with_generation_options(GenerationOptions::new().with_nested_classes(true));
    if selected {
        codegen = codegen
            .with_selection(SelectionOptions::new(["owners.Derived.item"]))
            .expect("select the nested property");
    }
    codegen
        .module_from_str(SOURCE, "owners")
        .expect("register nested accessor fixture")
        .generate_artifact_with_report()
        .expect("generate nested accessor bindings")
        .artifact
        .contents()
        .to_owned()
}

#[test]
fn accessor_types_follow_each_declaring_class_in_full_and_selected_surfaces() {
    let variants = [
        ("full_dedup", generate(true, false)),
        ("full_flat", generate(false, false)),
        ("selected_dedup", generate(true, true)),
        ("selected_flat", generate(false, true)),
    ];
    let mut directory = bounded_consumer::OwnedTempDir::allocate("nested_accessor_owners")
        .expect("allocate bounded nested accessor consumer");
    let root = directory.path();
    fs::create_dir(root.join("src")).expect("create consumer source directory");
    for (name, generated) in &variants {
        fs::write(root.join("src").join(format!("{name}.rs")), generated)
            .expect("write generated variant");
    }

    let mut modules = String::new();
    for (name, _) in &variants {
        writeln!(modules, "#[path = \"{name}.rs\"] mod {name};").unwrap();
    }
    let consumer = format!(
        r#"
use pyo3::{{Python, types::PyAnyMethods}};
{modules}
use full_flat::owners::DerivedMethods as _;
use selected_flat::owners::DerivedMethods as _;

#[test]
fn each_accessor_uses_its_declaring_nested_class() -> pyo3::PyResult<()> {{
    Python::attach(|py| {{
        full_dedup::owners::pyo3_embed_python_source_code(py)?;
        let python = py.import("owners")?;
        let derived = python.getattr("Derived")?.call0()?;
        let python_derived_inner = python.getattr("Derived")?.getattr("Inner")?;
        let base_value = derived.getattr("item")?;
        let setter_value = python_derived_inner.call1((73,))?;

        let full = full_dedup::owners::Derived::from_py_any(derived.clone())?;
        full.set_item(py, &full_dedup::owners::__nested_classes::Derived::Inner::InnerClass::from_py_any(setter_value.clone())?)?;
        let observed: full_dedup::owners::__nested_classes::Base::Inner::InnerClass = full.item(py)?;
        assert!(observed.into_py_any().bind(py).is(base_value.as_any()), "deduplicated getter should use the base nested class wrapper");
        assert!(derived.getattr("_derived_item")?.is(setter_value.as_any()), "deduplicated setter should preserve the derived nested class value");

        let flat = full_flat::owners::Derived::from_py_any(derived.clone())?;
        flat.set_item(py, &full_flat::owners::__nested_classes::Derived::Inner::InnerClass::from_py_any(setter_value.clone())?)?;
        let observed: full_flat::owners::__nested_classes::Base::Inner::InnerClass = flat.item(py)?;
        assert!(observed.into_py_any().bind(py).is(base_value.as_any()), "flat getter should use the base nested class wrapper");

        let selected = selected_dedup::owners::Derived::from_py_any(derived.clone())?;
        selected.set_item(py, &selected_dedup::owners::__nested_classes::Derived::Inner::InnerClass::from_py_any(setter_value.clone())?)?;
        let observed: selected_dedup::owners::__nested_classes::Base::Inner::InnerClass = selected.item(py)?;
        assert!(observed.into_py_any().bind(py).is(base_value.as_any()), "selected deduplicated getter should use the base nested class wrapper");

        let selected = selected_flat::owners::Derived::from_py_any(derived.clone())?;
        selected.set_item(py, &selected_flat::owners::__nested_classes::Derived::Inner::InnerClass::from_py_any(setter_value.clone())?)?;
        let observed: selected_flat::owners::__nested_classes::Base::Inner::InnerClass = selected.item(py)?;
        assert!(observed.into_py_any().bind(py).is(base_value.as_any()), "selected flat getter should use the base nested class wrapper");
        assert!(derived.getattr("_derived_item")?.is(setter_value.as_any()), "selected flat setter should preserve the derived nested class value");
        Ok(())
    }})
}}
"#
    );
    fs::write(root.join("src/lib.rs"), consumer).expect("write runtime consumer");
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_nested_accessor_owners_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("write consumer manifest");

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet", "--", "--nocapture"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
        .env("CARGO_INCREMENTAL", "0");
    let result = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .expect("consumer Cargo process should run");
    assert!(
        result.status.success(),
        "generated nested accessor consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr,
    );
    assert!(
        result.stdout.contains("running 1 test")
            && result.stdout.contains("test result: ok. 1 passed"),
        "consumer did not execute its Python identity assertions:\n{}",
        result.stdout
    );
}
