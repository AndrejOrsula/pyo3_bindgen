#![allow(clippy::unwrap_used)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

use assert_cmd::cargo::cargo_bin_cmd;
use owned_temp::TempDir;
use serde_json::Value;
use std::fs;
use std::time::Duration;

const LIVE_ANNOTATION: &str = "np.ndarray[typing.Tuple[int, int], np.dtype[np.float64]]";
const IR: &str = r#"{"modules":[{"name":"typed_numpy_cli","is_package":false,"functions":[
  {"name":"typed_numpy_cli.convert","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float64]]"}],"return_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float64]]"}
]}]}"#;

fn fixture() -> TempDir {
    let directory = TempDir::create("typed-numpy-cli");
    fs::write(directory.join("schema.json"), IR).expect("IR fixture must be writable");
    directory
}

fn command(directory: &TempDir) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .current_dir(directory)
        .timeout(Duration::from_secs(30))
        .env_remove("RUST_LOG")
        .env("PYTHONHOME", directory.join("unavailable-python"));
    command
}

fn generated(directory: &TempDir, extra: &[&str]) -> Vec<u8> {
    command(directory)
        .args(["--ir", "schema.json"])
        .args(extra)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone()
}

#[test]
fn typed_numpy_flag_is_gated_by_the_existing_cargo_feature() {
    let directory = fixture();
    let baseline = generated(&directory, &[]);
    let baseline = String::from_utf8(baseline).expect("generated baseline Rust must be UTF-8");

    if cfg!(feature = "numpy") {
        let explicit = String::from_utf8(generated(&directory, &["--typed-numpy"]))
            .expect("generated typed NumPy Rust must be UTF-8");
        assert!(baseline.contains("::numpy::PyUntypedArray"));
        assert!(explicit.contains("::numpy::PyArray2<::core::primitive::f64>"));
        assert!(
            explicit.contains("&::pyo3::Bound<'py, ::numpy::PyArray2<::core::primitive::f64>>")
        );
    } else {
        command(&directory)
            .args(["--ir", "schema.json", "--typed-numpy"])
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "unexpected argument '--typed-numpy'",
            ));
        command(&directory)
            .args([
                "capture",
                "--module-name",
                "typed_numpy_cli",
                "--typed-numpy",
            ])
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "unexpected argument '--typed-numpy'",
            ));
        assert!(!baseline.contains("::numpy::PyArray2<"));
    }
}

#[test]
fn typed_numpy_analysis_uses_type_family_only_with_numpy_feature() {
    let directory = fixture();
    let baseline = command(&directory)
        .args(["--ir", "schema.json", "--analysis", "baseline.json"])
        .assert()
        .code(if cfg!(unix) { 0 } else { 3 });
    assert_eq!(baseline.get_output().stdout, generated(&directory, &[]));
    let baseline_bytes = fs::read(directory.join("baseline.json"))
        .expect("baseline analysis output must be readable");
    let baseline_analysis: Value = serde_json::from_slice(&baseline_bytes)
        .expect("baseline analysis output must be valid JSON");
    assert!(baseline_analysis["options"].get("type_families").is_none());

    let mut typed = command(&directory);
    typed.args([
        "--ir",
        "schema.json",
        "--typed-numpy",
        "--analysis",
        "analysis.json",
    ]);
    if !cfg!(feature = "numpy") {
        typed.assert().code(2).stderr(predicates::str::contains(
            "unexpected argument '--typed-numpy'",
        ));
        return;
    }
    let result = typed.assert().code(if cfg!(unix) { 0 } else { 3 });
    let rust = String::from_utf8(result.get_output().stdout.clone())
        .expect("generated typed NumPy Rust must be UTF-8");
    let analysis_bytes =
        fs::read(directory.join("analysis.json")).expect("typed analysis output must be readable");
    let analysis: Value =
        serde_json::from_slice(&analysis_bytes).expect("typed analysis output must be valid JSON");
    if cfg!(feature = "numpy") {
        assert!(rust.contains("::numpy::PyArray2<::core::primitive::f64>"));
        assert_eq!(analysis["options"]["type_families"]["numpy_dtype_rank"], 1);
        let schema: Value = serde_json::from_str(include_str!("../../../schemas/analysis.json"))
            .expect("analysis schema fixture must be valid JSON");
        let validator =
            jsonschema::draft202012::new(&schema).expect("analysis schema fixture must compile");
        validator
            .validate(&analysis)
            .expect("typed analysis output must satisfy the schema");
    } else {
        assert!(!rust.contains("::numpy::PyArray2<"));
        assert_eq!(analysis, baseline_analysis);
        assert!(analysis["options"].get("type_families").is_none());
    }
}

#[test]
fn typed_numpy_flag_reaches_live_registration() {
    if !cfg!(feature = "numpy") {
        let directory = fixture();
        command(&directory)
            .args(["--module-name", "typed_numpy_live", "--typed-numpy"])
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "unexpected argument '--typed-numpy'",
            ));
        return;
    }
    let directory = fixture();
    let source = format!(
        "from __future__ import annotations\nfrom importlib.util import find_spec\n_numpy_available = find_spec('numpy') is not None\nwith open('numpy_probe.txt', 'w') as probe: probe.write('available' if _numpy_available else 'missing')\ndef ordinary(value: int) -> int: return value\nif _numpy_available:\n    import numpy as np\n    import typing\n    def convert(value: {LIVE_ANNOTATION}) -> {LIVE_ANNOTATION}: return value\n"
    );
    fs::write(directory.join("typed_numpy_live.py"), source)
        .expect("live typed NumPy Python fixture must be writable");
    let run = |enabled: bool| {
        let mut command = command(&directory);
        command
            .env_remove("PYTHONHOME")
            .env("PYTHONPATH", directory.path())
            .args([
                "--module-name",
                "typed_numpy_live",
                "--no-traverse-submodules",
            ]);
        if enabled {
            command.arg("--typed-numpy");
        }
        command.assert().success().get_output().stdout.clone()
    };
    let baseline = String::from_utf8(run(false)).expect("baseline live Rust output must be UTF-8");
    if fs::read_to_string(directory.join("numpy_probe.txt"))
        .expect("live Python fixture must record NumPy availability")
        == "missing"
    {
        eprintln!("skipping live typed NumPy assertions: embedded Python has no NumPy");
        return;
    }
    let rust = String::from_utf8(run(true)).expect("typed live Rust output must be UTF-8");
    if cfg!(feature = "numpy") {
        assert!(rust.contains("::numpy::PyArray2<::core::primitive::f64>"));
        assert!(!baseline.contains("::numpy::PyArray2<"));
    } else {
        assert_eq!(rust, baseline);
        assert!(!rust.contains("::numpy::PyArray2<"));
    }
}
