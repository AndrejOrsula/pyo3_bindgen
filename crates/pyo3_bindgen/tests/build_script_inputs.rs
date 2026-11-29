#![allow(clippy::unwrap_used)]
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

const SCHEMA_JSON: &str = r#"{
  "modules": [
    {
      "name": "math",
      "is_package": false,
      "functions": [
        {
          "name": "math.sqrt",
          "kind": "Function",
          "params": [
            {
              "name": "x",
              "kind": "PositionalOnly",
              "annotation": "float",
              "has_default": false
            }
          ],
          "return_type": "float"
        }
      ]
    }
  ]
}"#;
const SCHEMA_BUILD: &str = r#"use pyo3_bindgen::{Codegen, SchemaIr};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=PYO3_BINDGEN_SCHEMA");
    let schema_path = PathBuf::from(
        std::env::var_os("PYO3_BINDGEN_SCHEMA").unwrap_or_else(|| "schema.json".into()),
    );
    println!("cargo:rerun-if-changed={}", schema_path.display());
    let schema: SchemaIr = serde_json::from_slice(&std::fs::read(schema_path)?)?;
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?)
        .join("bindings.rs");
    Codegen::default()
        .modules_from_ir(schema)?
        .build_if_changed(output)?;
    Ok(())
}"#;
const SCHEMA_MAIN: &str = r#"include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        assert_eq!(math::sqrt(py, 81.0)?, 9.0);
        assert!(math::sqrt(py, -1.0).is_err());
        Ok(())
    })
}"#;
const DYNAMIC_PYTHON: &str = r#"def payload():
    return {"answer": 42, "label": "life"}"#;
const DYNAMIC_MAIN: &str = r#"use pyo3::prelude::*;

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> PyResult<()> {
    Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        let value: Bound<'_, PyAny> = tutorial::payload(py)?;
        let answer: i64 = value.get_item("answer")?.extract()?;
        let label: String = value.get_item("label")?.extract()?;
        assert_eq!(answer, 42);
        assert_eq!(label, "life");
        assert!(value.get_item("label")?.extract::<i64>().is_err());
        Ok(())
    })
}"#;
const BUILDER_PYTHON: &str = r#"def greet(name: str, prefix: str = "Hello") -> str:
    return f"{prefix}, {name}!""#;
const BUILDER_OPTIONS: &str = r"        .with_generation_options(pyo3_bindgen::GenerationOptions::new().with_call_builders(true))";
const BUILDER_MAIN: &str = r#"include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> pyo3::PyResult<()> {
    pyo3::Python::attach(|py| {
        tutorial::pyo3_embed_python_source_code(py)?;
        assert_eq!(tutorial::greet_builder(py, "Ada")?.call()?, "Hello, Ada!");
        assert_eq!(tutorial::greet_builder(py, "Ada")?.with_prefix("Hi")?.call()?, "Hi, Ada!");
        Ok(())
    })
}"#;

fn section<'a>(readme: &'a str, title: &str) -> &'a str {
    let rest = readme
        .split_once(&format!("{title}\n"))
        .unwrap_or_else(|| panic!("README is missing section {title}"))
        .1;
    rest.split_once("\n### ").map_or(rest, |(body, _)| body)
}

fn snippet<'a>(section: &'a str, language: &str, index: usize) -> &'a str {
    section
        .split(&format!("```{language}\n"))
        .nth(index + 1)
        .unwrap_or_else(|| panic!("README section is missing {language} block {index}"))
        .split_once("\n```")
        .expect("README code fence must close")
        .0
}

fn consumer(
    root: &Path,
    name: &str,
    dependencies: &str,
    build: &str,
    main: &str,
) -> bounded_consumer::ConsumerWorkspace {
    let consumer = bounded_consumer::ConsumerWorkspace::new(name);
    // Keep the documented dependencies verbatim. Only replace the facade's registry source.
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            r#"[package]
name = "{name}"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

{dependencies}

[patch.crates-io]
pyo3_bindgen = {{ path = {:?} }}
"#,
            root.join("crates/pyo3_bindgen")
                .to_str()
                .expect("workspace facade path must be valid UTF-8")
        ),
    )
    .expect("consumer manifest must be writable");
    assert!(build.contains("build_if_changed"));
    assert!(build.contains("fn main()"));
    // Observe completed invocations without altering the documented generation function.
    let instrumented = format!(
        "{}\n{}",
        build.replacen("fn main()", "fn generate_bindings()", 1),
        r#"
fn main() -> Result<(), Box<dyn std::error::Error>> {
    generate_bindings()?;
    use std::io::Write;
    let out_dir = std::env::var("OUT_DIR")?;
    let manifest_dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    std::fs::write(manifest_dir.join("observed-out-dir"), &out_dir)?;
    let path = std::path::PathBuf::from(out_dir).join("runs");
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(b"x")?;
    Ok(())
}
"#
    );
    fs::write(consumer.path().join("build.rs"), instrumented)
        .expect("instrumented consumer build script must be writable");
    fs::write(consumer.path().join("src/main.rs"), main)
        .expect("consumer main source must be writable");
    consumer
}

fn run(
    consumer: &mut bounded_consumer::ConsumerWorkspace,
    environment: &[(&str, &str)],
) -> bounded_consumer::BoundedCommandOutput {
    let output =
        bounded_consumer::cargo_run_with_env(consumer, environment).unwrap_or_else(|error| {
            panic!(
                "documented consumer at {} failed: {error}\n{}\n{}",
                consumer.path().display(),
                error.stdout(),
                error.stderr()
            )
        });
    assert!(
        output.status.success(),
        "documented consumer at {} failed with status {}\n{}\n{}",
        consumer.path().display(),
        output.status,
        output.stdout,
        output.stderr
    );
    output
}

fn output_directory(consumer: &bounded_consumer::ConsumerWorkspace) -> PathBuf {
    // Cargo's build directory layout is private and differs across supported toolchains.
    let output = PathBuf::from(
        fs::read_to_string(consumer.path().join("observed-out-dir"))
            .expect("instrumented build script must record OUT_DIR"),
    );
    assert!(
        output.is_absolute(),
        "Cargo must provide an absolute OUT_DIR"
    );
    assert!(
        output.join("runs").is_file(),
        "instrumented build script must record at least one completed run"
    );
    output
}

fn assert_retained(bindings: &Path, before: &fs::Metadata, bytes: &[u8]) {
    let after = fs::metadata(bindings).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino());
    }
    assert_eq!(fs::read(bindings).unwrap(), bytes);
}

fn change_input(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    // Ensure a strictly newer input even on a filesystem with coarse modification times.
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(2)))
        .unwrap();
}

#[test]
fn schema_build_tracks_inputs_and_retains_equal_output() {
    let Some(root) = bounded_consumer::workspace_root("schema_build") else {
        return;
    };
    let usage = fs::read_to_string(root.join("README.md")).unwrap();
    let dependencies = snippet(section(&usage, "### Build script"), "toml", 0).replacen(
        "\n\n[dependencies]",
        "\nserde_json = \"1\"\n\n[dependencies]",
        1,
    );
    let mut consumer = consumer(
        &root,
        "schema_build",
        &dependencies,
        SCHEMA_BUILD,
        SCHEMA_MAIN,
    );
    let schema = SCHEMA_JSON;
    for name in ["schema.json", "equivalent.json"] {
        fs::write(consumer.path().join(name), schema).unwrap();
    }
    run(&mut consumer, &[("PYO3_BINDGEN_SCHEMA", "schema.json")]);
    let out = output_directory(&consumer);
    let bindings = out.join("bindings.rs");
    let before = fs::metadata(&bindings).unwrap();
    let bytes = fs::read(&bindings).unwrap();
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"x");

    let repeated = run(&mut consumer, &[("PYO3_BINDGEN_SCHEMA", "schema.json")]);
    assert_eq!(
        fs::read(out.join("runs")).unwrap(),
        b"x",
        "unchanged declared inputs must not rerun the build script\n{}",
        repeated.stderr
    );
    run(&mut consumer, &[("PYO3_BINDGEN_SCHEMA", "equivalent.json")]);
    assert_eq!(
        fs::read(out.join("runs")).unwrap(),
        b"xx",
        "a changed environment input must rerun the build script"
    );
    assert_retained(&bindings, &before, &bytes);

    let changed = schema.replacen(
        "\"name\": \"math\",",
        "\"name\": \"math\", \"docstring\": \"Changed schema documentation.\",",
        1,
    );
    assert_ne!(changed, schema);
    change_input(&consumer.path().join("equivalent.json"), &changed);
    run(&mut consumer, &[("PYO3_BINDGEN_SCHEMA", "equivalent.json")]);
    assert_eq!(
        fs::read(out.join("runs")).unwrap(),
        b"xxx",
        "changed schema contents must rerun the build script"
    );
    assert_ne!(fs::read(&bindings).unwrap(), bytes);
    assert!(
        fs::read_to_string(&bindings)
            .unwrap()
            .contains("Changed schema documentation.")
    );
}

#[test]
fn documented_live_build_tracks_source_and_environment() {
    let Some(root) = bounded_consumer::workspace_root("documented_live_build") else {
        return;
    };
    let usage = fs::read_to_string(root.join("README.md")).unwrap();
    let live = section(&usage, "### Build script");
    let mut consumer = consumer(
        &root,
        "documented_live_build",
        snippet(live, "toml", 0),
        snippet(live, "rs", 0),
        snippet(live, "rs", 1),
    );
    let source = snippet(live, "py", 0);
    fs::write(consumer.path().join("tutorial.py"), source).unwrap();
    let first_path = consumer.path().join("imports-a");
    let second_path = consumer.path().join("imports-b");
    fs::create_dir(&first_path).unwrap();
    fs::create_dir(&second_path).unwrap();
    let first_env = [("PYTHONPATH", first_path.to_str().unwrap())];
    let second_env = [("PYTHONPATH", second_path.to_str().unwrap())];
    run(&mut consumer, &first_env);
    let out = output_directory(&consumer);
    let bindings = out.join("bindings.rs");
    let before = fs::metadata(&bindings).unwrap();
    let bytes = fs::read(&bindings).unwrap();
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"x");
    run(&mut consumer, &first_env);
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"x");
    run(&mut consumer, &second_env);
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"xx");
    assert_retained(&bindings, &before, &bytes);

    change_input(
        &consumer.path().join("tutorial.py"),
        &format!("# Input tracking regression.\n{source}"),
    );
    run(&mut consumer, &second_env);
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"xxx");
    assert_ne!(fs::read(&bindings).unwrap(), bytes);
    assert!(
        fs::read_to_string(&bindings)
            .unwrap()
            .contains("Input tracking regression.")
    );
}

#[test]
fn dynamic_consumer_extracts_and_rejects_mismatched_values() {
    let Some(root) = bounded_consumer::workspace_root("dynamic_consumer") else {
        return;
    };
    let usage = fs::read_to_string(root.join("README.md")).unwrap();
    let live = section(&usage, "### Build script");
    let mut consumer = consumer(
        &root,
        "dynamic_consumer",
        snippet(live, "toml", 0),
        snippet(live, "rs", 0),
        DYNAMIC_MAIN,
    );
    fs::write(consumer.path().join("tutorial.py"), DYNAMIC_PYTHON).unwrap();
    run(&mut consumer, &[]);
}

#[test]
fn builder_consumer_omits_and_supplies_python_defaults() {
    let Some(root) = bounded_consumer::workspace_root("builder_consumer") else {
        return;
    };
    let usage = fs::read_to_string(root.join("README.md")).unwrap();
    let live = section(&usage, "### Build script");
    let anchor = "Codegen::new(config)";
    let (before, after) = snippet(live, "rs", 0)
        .split_once(anchor)
        .expect("the README build script must contain the insertion point");
    let build = format!("{before}{anchor}\n{BUILDER_OPTIONS}{after}");
    let mut consumer = consumer(
        &root,
        "builder_consumer",
        snippet(live, "toml", 0),
        &build,
        BUILDER_MAIN,
    );
    fs::write(consumer.path().join("tutorial.py"), BUILDER_PYTHON).unwrap();
    run(&mut consumer, &[]);
}
