use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{Codegen, Config};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const SOURCE: &str = "class Shape:\n    def area(self) -> int:\n        return 42\n\n    def observed_area(self) -> int:\n        return self.area()\n\nclass Circle(Shape):\n    def area(self) -> int:\n        return 64\n\nclass Square(Shape):\n    pass\n";

fn generate_source_as(source: &str, module_name: &str, config: Config) -> (String, &'static str) {
    let result = Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        ..config
    })
    .with_analysis()
    .expect("analysis must be enabled before source registration")
    .module_from_str(source, module_name)
    .expect("trusted Python hierarchy should load")
    .generate_artifact_with_analysis()
    .expect("small hierarchy should generate");
    (
        result.generated().artifact.contents().to_owned(),
        result.analysis().selected_model(),
    )
}

fn generate_source(source: &str, config: Config) -> (String, &'static str) {
    generate_source_as(source, "inheritance_base_traits", config)
}

fn generated(deduplicate: bool, forwarders: bool) -> (String, &'static str) {
    generate_source(
        SOURCE,
        Config {
            deduplicate_inherited_members: deduplicate,
            generate_inherent_forwarders: forwarders,
            ..Config::default()
        },
    )
}

#[test]
fn small_hierarchy_preserves_base_trait_bounds_and_flat_opt_out() {
    use std::fmt::Write as _;

    let cases = [
        ("dedup_forwarders", true, true),
        ("dedup_traits_only", true, false),
        ("flat_forwarders", false, true),
        ("flat_traits_only", false, false),
    ];
    let mut sources = Vec::new();
    for (name, deduplicate, forwarders) in cases {
        let (source, model) = generated(deduplicate, forwarders);
        assert_eq!(
            model,
            if deduplicate { "deduplicated" } else { "flat" },
            "reported model must describe the emitted interface"
        );
        if deduplicate {
            assert!(
                source.contains("pub trait CircleMethods: ShapeMethods"),
                "default hierarchy must preserve the base trait for {name}"
            );
            assert!(
                source.contains("pub trait SquareMethods: ShapeMethods {}"),
                "every descendant must share the base trait for {name}"
            );
        } else {
            assert!(
                source.contains("pub trait CircleMethods"),
                "explicit flat mode must retain the concrete class trait for {name}"
            );
            assert!(
                !source.contains("CircleMethods: ShapeMethods"),
                "explicit flat mode must retain its historical interface"
            );
            assert!(
                !source.contains("SquareMethods: ShapeMethods"),
                "explicit flat mode must retain its historical interface"
            );
        }
        assert_eq!(
            source.contains("pub fn area"),
            forwarders && deduplicate,
            "forwarder setting must be reflected for {name}"
        );
        sources.push((name, source));
    }
    let (no_hierarchy, no_hierarchy_model) = generate_source_as(
        "class Shape:\n    def area(self) -> int:\n        return 42\n",
        "inheritance_single",
        Config::default(),
    );
    assert_eq!(no_hierarchy_model, "single");
    assert!(!no_hierarchy.contains("pub trait PyObjectBase"));
    let (classes_disabled, classes_disabled_model) = generate_source_as(
        SOURCE,
        "inheritance_disabled",
        Config {
            generate_classes: false,
            ..Config::default()
        },
    );
    assert_eq!(classes_disabled_model, "single");
    assert!(!classes_disabled.contains("pub struct Circle"));
    assert!(!classes_disabled.contains("pub trait PyObjectBase"));

    let selected_source = Codegen::new(Config {
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        generate_inherent_forwarders: false,
        ..Config::default()
    })
    .with_selection(SelectionOptions::new(["inheritance_base_traits.Circle"]))
    .expect("selected Circle root should be valid")
    .module_from_str(SOURCE, "inheritance_base_traits")
    .expect("selected hierarchy source should load")
    .generate_artifact_with_selection()
    .expect("selected Circle hierarchy should generate")
    .generated()
    .artifact
    .contents()
    .to_owned();
    assert!(
        selected_source.contains("pub trait CircleMethods: ShapeMethods"),
        "selected concrete root must retain its structural base trait"
    );
    sources.push(("selected_circle", selected_source));

    let mut consumer = bounded_consumer::OwnedTempDir::allocate("inheritance_base_traits")
        .expect("consumer tempdir should be allocated");
    fs::create_dir(consumer.path().join("src"))
        .expect("consumer source directory should be created");
    for (name, source) in &sources {
        fs::write(
            consumer.path().join("src").join(format!("{name}.rs")),
            source,
        )
        .expect("generated hierarchy bindings should be written");
    }
    let mut modules = String::new();
    for (name, _) in &sources {
        writeln!(modules, "#[path = \"{name}.rs\"] mod {name};")
            .expect("module declarations should be formatted");
    }
    let mut generic_bounds = String::new();
    let deduplicated_cases = cases.iter().filter(|(_, deduplicate, _)| *deduplicate);
    for (name, _, _) in deduplicated_cases {
        writeln!(generic_bounds, "fn base_only_{name}<T: {name}::inheritance_base_traits::ShapeMethods>(value: &T, py: Python<'_>) -> PyResult<i64> {{ value.area(py) }}")
            .expect("base-trait consumer helper should be formatted");
    }
    writeln!(generic_bounds, "fn base_only_selected_circle<T: selected_circle::inheritance_base_traits::ShapeMethods>(value: &T, py: Python<'_>) -> PyResult<i64> {{ value.observed_area(py) }}")
        .expect("selected base-trait consumer helper should be formatted");
    let mut invocations = String::new();
    for (name, deduplicate, forwarders) in &cases {
        for class in ["Circle", "Square"] {
            let variable = class.to_lowercase();
            let trait_name = if *deduplicate {
                "ShapeMethods".to_owned()
            } else {
                format!("{class}Methods")
            };
            let generic = if *deduplicate {
                let expected = if class == "Circle" { 64 } else { 42 };
                format!("assert_eq!(base_only_{name}(&{variable}, py)?, {expected}); ")
            } else {
                String::new()
            };
            let dot_call = if *deduplicate && !forwarders {
                let expected = if class == "Circle" { 64 } else { 42 };
                format!(
                    "use {name}::inheritance_base_traits::ShapeMethods as _; assert_eq!({variable}.area(py)?, {expected}); "
                )
            } else {
                String::new()
            };
            let expected = if class == "Circle" { 64 } else { 42 };
            writeln!(invocations, "{{ let class = py.import(\"inheritance_base_traits\")?.getattr(\"{class}\")?; let {variable} = {name}::inheritance_base_traits::{class}::from_py_any(class.call0()?)?; {generic}{dot_call} let value = {name}::inheritance_base_traits::{trait_name}::area(&{variable}, py)?; assert_eq!(value, {expected}); }}")
                .expect("generated hierarchy invocation should be formatted");
        }
    }
    writeln!(invocations, "{{ let class = py.import(\"inheritance_base_traits\")?.getattr(\"Circle\")?; let circle = selected_circle::inheritance_base_traits::Circle::from_py_any(class.call0()?)?; assert_eq!(base_only_selected_circle(&circle, py)?, 64); }}")
        .expect("selected hierarchy invocation should be formatted");
    let consumer_source = format!(
        r#"
use pyo3::prelude::*;
use pyo3::types::PyModule;
{modules}
{generic_bounds}
#[test]
fn generated_hierarchy_runs() -> PyResult<()> {{
    Python::attach(|py| {{
        let code = std::ffi::CString::new({SOURCE:?})
            .expect("fixed hierarchy Python source must not contain NUL bytes");
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("inheritance_base_traits.py"),
            pyo3::ffi::c_str!("inheritance_base_traits"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("inheritance_base_traits", module)?;
        {invocations}
        Ok(())
    }})
}}
"#
    );
    fs::write(consumer.path().join("src/lib.rs"), consumer_source)
        .expect("generated hierarchy consumer source should be written");
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_inheritance_base_traits_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .expect("generated hierarchy consumer manifest should be written");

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
        .expect("consumer Cargo process should run");
    assert!(
        result.status.success(),
        "generated hierarchy consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr,
    );
    assert!(
        result.stdout.contains("running 1 test")
            && result.stdout.contains("test result: ok. 1 passed"),
        "consumer command must report execution of the generated interface test:\n{}\n{}",
        result.stdout,
        result.stderr,
    );
}
