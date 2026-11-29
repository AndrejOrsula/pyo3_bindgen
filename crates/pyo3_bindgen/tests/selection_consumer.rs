#![allow(clippy::unwrap_used)]
use std::fs;

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

const SELECTION_PYTHON: &str = r"def keep(value: int) -> int:
    return value + 1


def omit() -> int:
    return 99
";
const SELECTION_BUILD: &str = r#"    let selected = Codegen::new(config)
        .with_selection(pyo3_bindgen::selection::SelectionOptions::new(["tutorial.keep"]))?
        .module_from_str(&std::fs::read_to_string("tutorial.py")?, "tutorial")?
        .generate_artifact_with_selection()?;
    assert_eq!(selected.manifest().roots(), ["tutorial.keep"]);
    assert!(!selected.generated().artifact.contents().contains("pub fn omit"));
    selected.generated().artifact.write(output)?;
"#;
const SELECTION_MAIN: &str = r#"include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::keep(py, 41)?, 42);
        Ok(())
    })
}
"#;

fn blocks<'a>(section: &'a str, language: &str) -> Vec<&'a str> {
    section
        .split(&format!("```{language}\n"))
        .skip(1)
        .map(|block| block.split("```").next().unwrap())
        .collect()
}

#[test]
fn selection_and_python_free_ir_compile_and_run_through_the_facade() {
    let Some(root) = bounded_consumer::workspace_root("selection_consumer") else {
        return;
    };
    let usage = fs::read_to_string(root.join("README.md")).unwrap();
    let section = |heading: &str| {
        let (_, body) = usage
            .split_once(&format!("### {heading}\n"))
            .unwrap_or_else(|| panic!("README is missing {heading}"));
        body.split("\n### ").next().unwrap()
    };
    let build = blocks(section("Build script"), "rs")[0];
    let (setup, chain) = build
        .split_once("    Codegen::new(config)")
        .expect("the README build script must contain the generation chain");
    let (_, finish) = chain
        .split_once(".build_if_changed(output)?;")
        .expect("the README build script must write the bindings");
    let selection_build = format!("{setup}{}{finish}", SELECTION_BUILD.trim_end());
    for edition in ["2021", "2024"] {
        for live in [false, true] {
            let mut consumer = bounded_consumer::ConsumerWorkspace::new("selection-api");
            fs::write(
                consumer.path().join("Cargo.toml"),
                format!(
                    r#"[package]
name = "selection_consumer"
version = "0.0.0"
edition = "{edition}"
publish = false
[workspace]
[dependencies]
pyo3 = {{ version = "=0.30.1", features = ["auto-initialize"] }}
[build-dependencies]
pyo3_bindgen = {{ path = {:?}, default-features = false }}
serde_json = "1"
"#,
                    root.join("crates/pyo3_bindgen")
                ),
            )
            .unwrap();
            if live {
                fs::write(consumer.path().join("tutorial.py"), SELECTION_PYTHON).unwrap();
                fs::write(consumer.path().join("build.rs"), &selection_build).unwrap();
                fs::write(consumer.path().join("src/main.rs"), SELECTION_MAIN).unwrap();
            } else {
                fs::write(consumer.path().join("build.rs"), r###"
use pyo3_bindgen::{Codegen, SchemaIr, selection::{ReferencedTypes, SelectedArtifact, SelectionOptions}};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: This consumer targets CPython, where Py_IsInitialized is callable before
    // initialization and does not access Python objects or require the GIL.
    assert_eq!(unsafe { pyo3_bindgen::pyo3::ffi::Py_IsInitialized() }, 0);
    let schema: SchemaIr = serde_json::from_str(r##"{"modules":[{"name":"math","is_package":false,"functions":[
        {"name":"math.sqrt","kind":"Function","params":[{"name":"value","annotation":"float","kind":"PositionalOnly"}],"return_type":"float"},
        {"name":"math.sin","kind":"Function","params":[{"name":"value","annotation":"float","kind":"PositionalOnly"}],"return_type":"float"}
    ]}]}"##)?;
    let options = SelectionOptions::new(["math.sqrt"]).with_referenced_types(ReferencedTypes::Include);
    assert_eq!(options.roots(), ["math.sqrt"]);
    assert_eq!(options.referenced_types(), ReferencedTypes::Include);
    let selected: SelectedArtifact = Codegen::default().with_selection(options)?.modules_from_ir(schema)?.generate_artifact_with_selection_detailed()?;
    // SAFETY: This consumer targets CPython, where Py_IsInitialized is callable before
    // initialization and does not access Python objects or require the GIL.
    assert_eq!(unsafe { pyo3_bindgen::pyo3::ffi::Py_IsInitialized() }, 0);
    assert_eq!(selected.manifest().selected_model(), "single");
    assert!(selected.manifest().effective_features().iter().any(|value| value == "python>=3.8"));
    assert!(selected.manifest().retained_symbols().any(|value| value == "math.sqrt"));
    assert_eq!(selected.manifest().affected_positions(), 0);
    assert_eq!(selected.manifest().omitted_targets(), 0);
    let wire: serde_json::Value = serde_json::from_slice(selected.manifest_artifact().bytes())?;
    assert_eq!(wire["rust"]["sha256"], selected.manifest().rust_sha256());
    assert!(!selected.generated().artifact.contents().contains("pub fn sin"));
    let (generated, _, _) = selected.into_parts();
    generated.artifact.write(std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("bindings.rs"))?;
    Ok(())
}
"###).unwrap();
                fs::write(
                    consumer.path().join("src/main.rs"),
                    r#"
include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| { assert_eq!(math::sqrt(py, 81.0)?, 9.0); Ok(()) })
}
"#,
                )
                .unwrap();
            }
            let output =
                bounded_consumer::cargo_run_with_env(&mut consumer, &[]).unwrap_or_else(|error| {
                    panic!(
                        "edition {edition}, live {live}: {error}\n{}\n{}",
                        error.stdout(),
                        error.stderr()
                    )
                });
            assert!(
                output.status.success(),
                "edition {edition}, live {live}\n{}\n{}",
                output.stdout,
                output.stderr
            );
        }
    }
}
