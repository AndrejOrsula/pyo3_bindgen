use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime},
};

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

fn check(
    consumer: &mut bounded_consumer::ConsumerWorkspace,
    schema: &str,
) -> bounded_consumer::BoundedCommandOutput {
    let output =
        bounded_consumer::cargo_check_with_env(consumer, &[("PYO3_BINDGEN_SCHEMA", schema)])
            .unwrap_or_else(|error| panic!("build-script consumer failed: {error}"));
    assert!(
        output.status.success(),
        "{}\n{}",
        output.stdout,
        output.stderr
    );
    output
}

#[test]
fn documented_schema_build_tracks_inputs_and_retains_equal_output() {
    let Some(root) = bounded_consumer::workspace_root("documented_schema_build") else {
        return;
    };
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    let section = readme
        .split_once("### Reproducible schema builds\n")
        .unwrap()
        .1;
    let source = section
        .split_once("```rs\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    assert!(source.contains("build_if_changed"));
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("documented_schema_build");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            r#"
[package]
name = "documented_schema_build"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
pyo3 = {{ version = "=0.29.2", features = ["auto-initialize"] }}

[build-dependencies]
pyo3_bindgen = {{ path = {:?} }}
serde_json = "1"
"#,
            root.join("crates/pyo3_bindgen").to_str().unwrap()
        ),
    )
    .unwrap();
    let instrumented = format!(
        "{}\n{}",
        source.replacen("fn main()", "fn generate_bindings()", 1),
        r#"
fn main() -> Result<(), Box<dyn std::error::Error>> {
    generate_bindings()?;
    use std::io::Write;
    let path = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("runs");
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(b"x")?;
    Ok(())
}
"#
    );
    fs::write(consumer.path().join("build.rs"), instrumented).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        "include!(concat!(env!(\"OUT_DIR\"), \"/bindings.rs\"));\n",
    )
    .unwrap();
    let schema = r#"{"modules":[{"name":"example","is_package":false}]}"#;
    for name in ["schema.json", "equivalent.json"] {
        fs::write(consumer.path().join(name), schema).unwrap();
    }
    check(&mut consumer, "schema.json");
    let outputs: Vec<PathBuf> = fs::read_dir(consumer.path().join("target/debug/build"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("out"))
        .filter(|path| path.join("runs").is_file())
        .collect();
    assert_eq!(outputs.len(), 1);
    let out = &outputs[0];
    let bindings = out.join("bindings.rs");
    let before = fs::metadata(&bindings).unwrap();
    let bytes = fs::read(&bindings).unwrap();
    assert_eq!(fs::read(out.join("runs")).unwrap(), b"x");

    let repeated = check(&mut consumer, "schema.json");
    assert_eq!(
        fs::read(out.join("runs")).unwrap(),
        b"x",
        "unchanged declared inputs must not rerun the build script\n{}",
        repeated.stderr
    );
    check(&mut consumer, "equivalent.json");
    assert_eq!(
        fs::read(out.join("runs")).unwrap(),
        b"xx",
        "a changed environment input must rerun the build script"
    );
    let after = fs::metadata(&bindings).unwrap();
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(before.ino(), after.ino());
    }
    assert_eq!(fs::read(&bindings).unwrap(), bytes);

    let changed = consumer.path().join("equivalent.json");
    fs::write(&changed, r#"{"modules":[{"name":"example","is_package":false,"docstring":"Changed schema documentation."}]}"#).unwrap();
    // Ensure a strictly newer input even on a filesystem with coarse modification times.
    fs::File::options()
        .write(true)
        .open(changed)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(2)))
        .unwrap();
    check(&mut consumer, "equivalent.json");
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
