//! Legacy behavior shared by the annotation, builder and capture features.
//!
//! The maintained Python and IR are independent inputs. Rust/report fixtures freeze each
//! acquisition path separately; live and IR provenance/hierarchy need not be identical.
//! Python 3.14 STRING inspection currently loses the renamed live annotation's owner; its
//! distinct goldens retain that precision gap without weakening the older typed API oracle.
//! Python 3.8 spells the postponed Literal tuple differently in the imported model hash.
//! Golden mismatches retain newly generated files in a system temporary directory for review.
//! Copy a reviewed file from there to update a fixture; tests never overwrite their oracles.
#![allow(clippy::unwrap_used)]

use pyo3::{prelude::*, types::PyModule};
use pyo3_bindgen_engine::{Codegen, Config, GeneratedArtifact, SchemaIr};
use std::{ffi::CString, fs, path::PathBuf, process::Command};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

const SOURCE: &str = include_str!("fixtures/compatibility/module.py");
const ALIASES: &str = include_str!("fixtures/compatibility/aliases.py");
const SCHEMA: &str = include_str!("fixtures/compatibility/schema.json");
const EAGER: &str = include_str!("fixtures/compatibility/eager.py");

#[derive(Clone, Copy, Debug)]
enum Acquisition {
    SourceText,
    Imported,
    ExternalIr,
}

impl Acquisition {
    const ALL: [Self; 3] = [Self::SourceText, Self::Imported, Self::ExternalIr];

    const fn name(self) -> &'static str {
        match self {
            Self::SourceText => "source_text",
            Self::Imported => "imported",
            Self::ExternalIr => "external_ir",
        }
    }
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compatibility")
}

fn fixture_config() -> Config {
    Config {
        // Keep the corpus bounded; omit provenance constants but retain source-mode helpers.
        // Reports still retain all source and operation identities.
        generate_dependencies: false,
        traverse_submodules: false,
        generate_provenance: false,
        ..Config::default()
    }
}

fn generate(acquisition: Acquisition, config: Config) -> GeneratedArtifact {
    let codegen = Codegen::new(config);
    let codegen = match acquisition {
        Acquisition::SourceText => codegen
            .module_from_str(SOURCE, "compatibility")
            .unwrap()
            .module_from_str(ALIASES, "compatibility_alias")
            .unwrap(),
        Acquisition::Imported => {
            Python::initialize();
            Python::attach(|py| {
                Codegen::prime_live_runtime(py).unwrap();
                let module = PyModule::from_code(
                    py,
                    &CString::new(SOURCE).unwrap(),
                    pyo3::ffi::c_str!("compatibility.py"),
                    pyo3::ffi::c_str!("compatibility"),
                )
                .unwrap();
                let codegen = codegen.module(&module).unwrap();
                let aliases = PyModule::from_code(
                    py,
                    &CString::new(ALIASES).unwrap(),
                    pyo3::ffi::c_str!("compatibility_alias.py"),
                    pyo3::ffi::c_str!("compatibility_alias"),
                )
                .unwrap();
                codegen.module(&aliases).unwrap()
            })
        }
        Acquisition::ExternalIr => codegen
            .modules_from_ir(serde_json::from_str::<SchemaIr>(SCHEMA).unwrap())
            .unwrap(),
    };
    codegen.generate_artifact_with_report().unwrap()
}

/// Check interpreter metadata independently before using a null placeholder in the stored
/// report template. Every other field is frozen, including interpreter-specific model hashes.
fn report_template(generated: &GeneratedArtifact, acquisition: Acquisition) -> String {
    let mut report = generated.report.clone();
    if matches!(acquisition, Acquisition::ExternalIr) {
        assert!(report.python.is_none());
    } else {
        Python::attach(|py| {
            let sys = py.import("sys").unwrap();
            let platform = py.import("platform").unwrap();
            assert_eq!(
                serde_json::to_value(&report.python).unwrap(),
                serde_json::json!({
                    "implementation": platform.call_method0("python_implementation").unwrap().extract::<String>().unwrap(),
                    "version": sys.getattr("version").unwrap().extract::<String>().unwrap(),
                    "executable": sys.getattr("executable").unwrap().extract::<Option<String>>().unwrap(),
                })
            );
        });
        report.python = None;
    }
    serde_json::to_string_pretty(&report).unwrap() + "\n"
}

#[test]
fn acquisition_paths_preserve_canonical_bytes_reports_and_identities() {
    let _fixture = python_fixture::isolate();
    let mut files = Vec::new();
    for acquisition in Acquisition::ALL {
        let generated = generate(acquisition, fixture_config());
        let repeated = generate(acquisition, fixture_config());
        assert_eq!(generated.artifact.as_ref(), repeated.artifact.as_ref());
        assert_eq!(generated.report, repeated.report);
        assert_eq!(generated.work, repeated.work);
        let (deferred_alias, legacy_literal) =
            Python::attach(|py| (py.version_info() >= (3, 14), py.version_info() < (3, 9)));
        let rust_name = if deferred_alias && !matches!(acquisition, Acquisition::ExternalIr) {
            format!("python314/{}.rs", acquisition.name())
        } else {
            format!("{}.rs", acquisition.name())
        };
        let report_name = if deferred_alias && matches!(acquisition, Acquisition::Imported) {
            "python314/imported.report.json".to_owned()
        } else if legacy_literal && matches!(acquisition, Acquisition::Imported) {
            "python38/imported.report.json".to_owned()
        } else {
            format!("{}.report.json", acquisition.name())
        };
        files.extend([
            (rust_name, generated.artifact.as_ref().to_owned()),
            (report_name, report_template(&generated, acquisition)),
        ]);
    }
    assert_goldens(files);
}

fn assert_goldens(files: Vec<(String, String)>) {
    let mut actual = bounded_consumer::OwnedTempDir::allocate("compatibility_golden").unwrap();
    let mut mismatches = Vec::new();
    for (name, contents) in files {
        fs::create_dir_all(actual.path().join(&name).parent().unwrap()).unwrap();
        fs::write(actual.path().join(&name), &contents).unwrap();
        if !matches!(fs::read_to_string(fixture_dir().join(&name)), Ok(expected) if expected == contents)
        {
            mismatches.push(name);
        }
    }
    if !mismatches.is_empty() {
        actual.retain();
        panic!(
            "compatibility fixture mismatch: {mismatches:?}; review generated files in {}",
            actual.path().display()
        );
    }
}

#[test]
fn unmodified_default_config_preserves_provenance_and_identity() {
    let _fixture = python_fixture::isolate();
    let generated = generate_default();
    assert!(
        generated
            .artifact
            .as_ref()
            .contains("PYO3_BINDGEN_INPUT_HASH")
    );
    assert_goldens(vec![
        (
            "default.rs".to_owned(),
            generated.artifact.as_ref().to_owned(),
        ),
        (
            "default.report.json".to_owned(),
            report_template(&generated, Acquisition::SourceText),
        ),
    ]);
}

fn generate_default() -> GeneratedArtifact {
    Codegen::default()
        .module_from_str(
            include_str!("fixtures/compatibility/default.py"),
            "compatibility_default",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
}

fn generate_eager() -> GeneratedArtifact {
    Python::initialize();
    let codegen = Python::attach(|py| {
        Codegen::prime_live_runtime(py).unwrap();
        let module = PyModule::from_code(
            py,
            &CString::new(EAGER).unwrap(),
            pyo3::ffi::c_str!("compatibility_eager.py"),
            pyo3::ffi::c_str!("compatibility_eager"),
        )
        .unwrap();
        Codegen::new(fixture_config()).module(&module).unwrap()
    });
    codegen.generate_artifact_with_report().unwrap()
}

#[test]
fn eager_annotation_origins_preserve_legacy_bytes_and_identity() {
    let _fixture = python_fixture::isolate();
    let generated = generate_eager();
    let repeated = generate_eager();
    assert_eq!(generated.artifact.as_ref(), repeated.artifact.as_ref());
    assert_eq!(generated.report, repeated.report);
    let report_path = if Python::attach(|py| py.version_info() >= (3, 14)) {
        "python314/eager.report.json"
    } else {
        "eager.report.json"
    };
    assert_goldens(vec![
        (
            "eager.rs".to_owned(),
            generated.artifact.as_ref().to_owned(),
        ),
        (
            report_path.to_owned(),
            report_template(&generated, Acquisition::Imported),
        ),
    ]);
}

#[test]
fn disabled_enums_keep_dynamic_references_and_discovery_completeness() {
    let _fixture = python_fixture::isolate();
    for acquisition in Acquisition::ALL {
        let generated = generate(
            acquisition,
            Config {
                generate_enums: false,
                ..fixture_config()
            },
        );
        assert!(generated.report.complete);
        assert!(
            generated
                .report
                .modules
                .iter()
                .all(|module| module.enums.is_empty())
        );
        assert!(!generated.artifact.as_ref().contains("pub enum Color"));
        assert!(!generated.artifact.as_ref().contains("pub struct Color"));
        let signature = generated
            .artifact
            .as_ref()
            .split("pub fn paint")
            .nth(1)
            .unwrap()
            .split('{')
            .next()
            .unwrap();
        assert!(
            signature.contains("impl ::pyo3::IntoPyObject"),
            "{acquisition:?}: {signature}"
        );
        assert!(
            signature.contains("::pyo3::types::PyAny"),
            "{acquisition:?}: {signature}"
        );
    }
}

#[test]
fn enum_collision_requires_explicit_fallback_and_reports_its_cause() {
    let mut schema: SchemaIr = serde_json::from_str(SCHEMA).unwrap();
    schema.modules[0].enums[0]
        .variants
        .push(pyo3_bindgen_engine::EnumVariantIr {
            py_name: "Blue".to_owned(),
            value_repr: "'alias'".to_owned(),
        });
    let error = Codegen::new(fixture_config())
        .modules_from_ir(schema.clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Rust enum variant name collision"),
        "{error}"
    );
    let fallback = Codegen::new(Config {
        enum_ir_class_fallback: true,
        ..fixture_config()
    })
    .modules_from_ir(schema)
    .unwrap()
    .generate_artifact_with_report()
    .unwrap();
    assert!(fallback.artifact.as_ref().contains("pub struct Color"));
    assert!(!fallback.artifact.as_ref().contains("pub enum Color"));
    assert_eq!(fallback.report.warning_count(), 1);
    assert_eq!(
        fallback.report.diagnostics[0].code,
        "enum_ir_mirror_fallback"
    );
    assert_eq!(
        fallback.report.diagnostics[0].path.as_deref(),
        Some("compatibility.Color")
    );
}

#[test]
fn generated_consumers_run_in_editions_2021_and_2024() {
    let _fixture = python_fixture::isolate();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("compatibility_runtime").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/eager.py"), EAGER).unwrap();
    fs::write(
        consumer.path().join("src/eager.rs"),
        generate_eager().artifact.as_ref(),
    )
    .unwrap();
    fs::write(
        consumer.path().join("src/default.rs"),
        generate_default().artifact.as_ref(),
    )
    .unwrap();
    for acquisition in Acquisition::ALL {
        let generated = generate(acquisition, fixture_config());
        fs::write(
            consumer
                .path()
                .join("src")
                .join(format!("{}.rs", acquisition.name())),
            generated.artifact.as_ref(),
        )
        .unwrap();
    }
    fs::write(
        consumer.path().join("src/lib.rs"),
        include_str!("fixtures/compatibility/consumer.rs"),
    )
    .unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                r#"[package]
name = "pyo3_bindgen_compatibility_consumer"
version = "0.0.0"
edition = "{edition}"
publish = false

[workspace]

[features]
deferred-annotations = []

[dependencies]
pyo3 = {{ version = "={pyo3_version}", features = ["auto-initialize"] }}
"#
            ),
        )
        .unwrap();
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["test", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        if Python::attach(|py| py.version_info() >= (3, 14)) {
            command.args(["--features", "deferred-annotations"]);
        }
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| {
                panic!("edition-{edition} consumer failed before exit: {error}")
            });
        assert!(
            output.status.success(),
            "edition-{edition} consumer failed: {}\n{}",
            output.stdout,
            output.stderr
        );
    }
}
