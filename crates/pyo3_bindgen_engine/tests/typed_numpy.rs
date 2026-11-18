#![allow(clippy::unwrap_used)]
#[cfg(feature = "numpy")]
use pyo3::types::PyDict;
#[cfg(feature = "numpy")]
use pyo3::types::PyModule;
#[cfg(feature = "numpy")]
use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
#[cfg(feature = "numpy")]
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{Codegen, GenerationOptions, SchemaIr};
#[cfg(feature = "numpy")]
use serde_json::Value;
#[cfg(feature = "numpy")]
use std::env;
#[cfg(feature = "numpy")]
use std::ffi::CString;
#[cfg(feature = "numpy")]
use std::fs;
#[cfg(feature = "numpy")]
use std::path::Path;
#[cfg(feature = "numpy")]
use std::process::Command;

#[cfg(feature = "numpy")]
#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const IR: &str = r#"{"modules":[{"name":"numpy_probe","is_package":false,
  "functions":[
    {"name":"numpy_probe.echo","kind":"Function","params":[
      {"name":"value","kind":"PositionalOrKeyword","annotation":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]","has_default":true}],
      "return_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]"},
    {"name":"numpy_probe.unknown_dtype","kind":"Function","params":[],
      "return_type":"numpy.ndarray[tuple[int], numpy.dtype[numpy.complex64]]"},
    {"name":"numpy_probe.unknown_rank","kind":"Function","params":[],
      "return_type":"numpy.ndarray[tuple[int, ...], numpy.dtype[numpy.float32]]"},
    {"name":"numpy_probe.wrong_dtype","kind":"Function","params":[],
      "return_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]"},
    {"name":"numpy_probe.wrong_rank","kind":"Function","params":[],
      "return_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]"},
    {"name":"numpy_probe.typing_alias","kind":"Function","params":[],
      "return_type":"numpy.typing.NDArray[numpy.float32]"},
    {"name":"numpy_probe.literal_shape","kind":"Function","params":[],
      "return_type":"numpy.ndarray[tuple[Literal[2], Literal[3]], numpy.dtype[numpy.float32]]"}
  ]}]}"#;

fn codegen() -> Codegen {
    Codegen::default()
        .modules_from_ir(serde_json::from_str::<SchemaIr>(IR).expect("valid IR"))
        .expect("external IR source")
}

#[cfg(feature = "numpy")]
fn embedded_numpy_available() -> bool {
    use pyo3::prelude::*;

    Python::initialize();
    Python::attach(|py| {
        let importlib_util = py.import("importlib.util").unwrap();
        if importlib_util
            .call_method1("find_spec", ("numpy",))
            .unwrap()
            .is_none()
        {
            return false;
        }
        py.import("numpy")
            .expect("NumPy is installed but cannot be imported by the embedded interpreter");
        true
    })
}

#[cfg(feature = "numpy")]
fn report_missing_numpy_runtime(test: &str) {
    eprintln!("skipping {test}: embedded Python has no NumPy");
}

#[cfg(feature = "numpy")]
#[test]
fn typed_numpy_is_opt_in_fixed_rank_and_analysis_tracked() {
    let baseline = codegen()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let disabled = codegen()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(false))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert_eq!(
        disabled.analyzed().generated().artifact.bytes(),
        baseline.analyzed().generated().artifact.bytes()
    );
    assert_eq!(disabled.sidecar().bytes(), baseline.sidecar().bytes());

    let enabled = codegen()
        .with_generation_options(
            GenerationOptions::new()
                .with_typed_numpy(true)
                .with_call_builders(true),
        )
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    let rust = enabled.analyzed().generated().artifact.contents();
    assert!(rust.contains("PyArray2<::core::primitive::f32>"), "{rust}");
    assert!(
        rust.contains("p_value: &::pyo3::Bound<'py, ::numpy::PyArray2<::core::primitive::f32>>"),
        "{rust}"
    );
    assert!(rust.contains("PyUntypedArray"), "{rust}");
    let document: Value = serde_json::from_slice(enabled.sidecar().bytes()).unwrap();
    assert_eq!(
        document["options"]["type_families"]["numpy_dtype_rank"], 1,
        "typed NumPy type family entry: {document}"
    );
    let wire = document.to_string();
    assert!(wire.contains("numpy_untyped"), "{wire}");
    let ir_parity = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(
                r#"{"modules":[{"name":"numpy_property_parity","is_package":false,"classes":[{"name":"numpy_property_parity.Box","properties":[{"name":"value","py_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]","setter_type":"numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]","readonly":false}]}]}]}"#,
            )
            .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let property_type_lines = |rust: &str| {
        let mut lines = rust
            .lines()
            .filter(|line| line.contains("PyArray2<::core::primitive::f32>"))
            .map(|line| line.trim().trim_end_matches(['{', ';']).trim())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        lines.sort();
        lines
    };
    let ir_property_lines = property_type_lines(ir_parity.artifact.contents());
    // Getter and setter signatures each appear in the BoxMethods trait and Box's inherent impl.
    assert_eq!(
        ir_property_lines.len(),
        4,
        "{}",
        ir_parity.artifact.contents()
    );
    let mut consumer_source = rust.to_owned();
    let has_numpy = embedded_numpy_available();
    if !has_numpy {
        report_missing_numpy_runtime("NumPy-backed live property and runtime assertions");
    }
    if has_numpy {
        let property_options = GenerationOptions::new().with_typed_numpy(true);
        let evaluated_property = Codegen::default()
        .with_generation_options(property_options.clone())
        .module_from_str(
            "import numpy as np, typing\nclass Box:\n    def __init__(self): self._value = np.arange(6, dtype=np.float32).reshape(2, 3)\n    @property\n    def value(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return self._value\n    @value.setter\n    def value(self, value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> None: self._value = value\n    @property\n    def wrong_dtype(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return np.arange(6, dtype=np.float64).reshape(2, 3)\n    @property\n    def wrong_rank(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return np.arange(6, dtype=np.float32)\n",
            "numpy_property_evaluated",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
        let future_property = Codegen::default()
        .with_generation_options(property_options)
        .module_from_str(
            "from __future__ import annotations\nimport typing\nfrom typing import Literal\nimport numpy as np\nclass Box:\n    def __init__(self): self._value = np.arange(6, dtype=np.float32).reshape(2, 3)\n    @property\n    def value(self) -> np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]: return self._value\n    @value.setter\n    def value(self, value: np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]) -> None: self._value = value\n    @property\n    def wrong_dtype(self) -> np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]: return np.arange(6, dtype=np.float64).reshape(2, 3)\n    @property\n    def wrong_rank(self) -> np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]: return np.arange(6, dtype=np.float32)\n",
            "numpy_property_future",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
        for property in [&evaluated_property, &future_property] {
            assert_eq!(
                property
                    .artifact
                    .contents()
                    .matches("PyArray2<::core::primitive::f32>")
                    .count(),
                8,
                "getter/setter and two invalid getters must all retain the fixed array type"
            );
        }
        let live_parity = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .module_from_str(
            "import numpy as np, typing\nclass Box:\n    @property\n    def value(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return np.zeros((2, 2), dtype=np.float32)\n    @value.setter\n    def value(self, value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> None: pass\n",
            "numpy_property_parity",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
        assert_eq!(
            property_type_lines(live_parity.artifact.contents()),
            ir_property_lines
        );
        consumer_source.push_str(evaluated_property.artifact.contents());
        consumer_source.push_str(future_property.artifact.contents());
    }
    bounded_consumer::assert_consumer_compiles(
        &consumer_source,
        "typed_numpy_generated",
        bounded_consumer::ConsumerManifest::Fixture("numpy_consumer"),
        &["--quiet", "--locked"],
    );
    if has_numpy {
        assert_typed_numpy_runtime(&consumer_source);
    }
}

#[cfg(feature = "numpy")]
fn assert_typed_numpy_runtime(generated: &str) {
    let mut directory = bounded_consumer::OwnedTempDir::allocate("typed_numpy_runtime").unwrap();
    let root = directory.path();
    fs::create_dir(root.join("src")).unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/numpy_consumer");
    for (source, destination) in [
        ("Cargo.toml.fixture", "Cargo.toml"),
        ("Cargo.lock.fixture", "Cargo.lock"),
    ] {
        fs::copy(fixture.join(source), root.join(destination)).unwrap();
    }
    let source = format!(
        r#"{generated}

#[cfg(test)]
mod typed_numpy_runtime_tests {{
    use pyo3::prelude::*;

    #[test]
        fn accepted_layouts_and_rejected_dtype_rank() -> PyResult<()> {{
            Python::attach(|py| {{
                py.run(pyo3::ffi::c_str!("import numpy as np, sys, types\nmodule = types.ModuleType('numpy_probe')\nmodule.echo = lambda value: value\nmodule.wrong_dtype = lambda: np.arange(6, dtype=np.float64).reshape(2, 3)\nmodule.wrong_rank = lambda: np.arange(6, dtype=np.float32)\nsys.modules['numpy_probe'] = module"), None, None)?;
            let c_array = py.eval(pyo3::ffi::c_str!("np.arange(12, dtype=np.float32).reshape(3, 4)"), None, None)?;
            let c_array = c_array.cast_into::<numpy::PyArray2<f32>>()?;
            assert!(crate::numpy_probe::echo(py, &c_array)?.is(&c_array));
            assert!(crate::numpy_probe::echo_builder(py)?.with_value(&c_array)?.call()?.is(&c_array));
            let f_array = py.eval(pyo3::ffi::c_str!("np.asfortranarray(np.arange(12, dtype=np.float32).reshape(3, 4))"), None, None)?;
            let f_array = f_array.cast_into::<numpy::PyArray2<f32>>()?;
            assert!(crate::numpy_probe::echo(py, &f_array)?.is(&f_array));
            assert!(crate::numpy_probe::echo_builder(py)?.with_value(&f_array)?.call()?.is(&f_array));
            let strided = py.eval(pyo3::ffi::c_str!("np.arange(24, dtype=np.float32).reshape(4, 6)[:, ::2]"), None, None)?;
            let strided = strided.cast_into::<numpy::PyArray2<f32>>()?;
            assert!(crate::numpy_probe::echo(py, &strided)?.is(&strided));
            assert!(crate::numpy_probe::echo_builder(py)?.with_value(&strided)?.call()?.is(&strided));
            let wrong_dtype = py.eval(pyo3::ffi::c_str!("np.arange(6, dtype=np.float64).reshape(2, 3)"), None, None)?;
            assert!(wrong_dtype.cast::<numpy::PyArray2<f32>>().is_err());
            let wrong_rank = py.eval(pyo3::ffi::c_str!("np.arange(6, dtype=np.float32)"), None, None)?;
            assert!(wrong_rank.cast::<numpy::PyArray2<f32>>().is_err());
            let dtype_error = crate::numpy_probe::wrong_dtype(py).unwrap_err();
            assert!(dtype_error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            let rank_error = crate::numpy_probe::wrong_rank(py).unwrap_err();
            assert!(rank_error.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            crate::numpy_property_evaluated::pyo3_embed_python_source_code(py)?;
            crate::numpy_property_future::pyo3_embed_python_source_code(py)?;
            use crate::numpy_property_evaluated::BoxMethods as EvaluatedBoxMethods;
            let mut evaluated = crate::numpy_property_evaluated::Box::new(py)?;
            let evaluated_value = evaluated.value(py)?;
            evaluated.set_value(py, &evaluated_value)?;
            let evaluated_wrong_dtype = evaluated.wrong_dtype(py).unwrap_err();
            assert!(evaluated_wrong_dtype.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            let evaluated_wrong_rank = evaluated.wrong_rank(py).unwrap_err();
            assert!(evaluated_wrong_rank.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            use crate::numpy_property_future::BoxMethods as FutureBoxMethods;
            let mut future = crate::numpy_property_future::Box::new(py)?;
            let future_value = future.value(py)?;
            future.set_value(py, &future_value)?;
            let future_wrong_dtype = future.wrong_dtype(py).unwrap_err();
            assert!(future_wrong_dtype.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            let future_wrong_rank = future.wrong_rank(py).unwrap_err();
            assert!(future_wrong_rank.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
            Ok(())
        }})
    }}
}}
"#
    );
    fs::write(root.join("src/lib.rs"), source).unwrap();
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .arg("test")
        .args(["--quiet", "--locked"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap();
    assert!(
        output.status.success(),
        "typed NumPy consumer failed\nstdout: {}\nstderr: {}",
        output.stdout,
        output.stderr
    );
}

#[cfg(feature = "numpy")]
#[test]
fn live_numpy_aliases_and_future_annotations_normalize_before_lowering() {
    if !embedded_numpy_available() {
        report_missing_numpy_runtime("live NumPy alias normalization assertions");
        return;
    }
    let options = GenerationOptions::new().with_typed_numpy(true);
    let evaluated = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "import numpy as np, typing\ndef echo(value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return value\ndef literal(value: np.ndarray[typing.Tuple[typing.Literal[2], typing.Literal[3]], np.dtype[np.float32]]) -> np.ndarray[typing.Tuple[typing.Literal[2], typing.Literal[3]], np.dtype[np.float32]]: return value\n",
            "live_numpy_evaluated",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        evaluated
            .artifact
            .contents()
            .matches("PyArray2<::core::primitive::f32>")
            .count(),
        4
    );

    let future = Codegen::default()
        .with_generation_options(options)
        .module_from_str(
            "from __future__ import annotations\nimport numpy as np, typing\nfrom typing import Literal\ndef echo(value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return value\ndef literal(value: np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]) -> np.ndarray[typing.Tuple[Literal[2], Literal[3]], np.dtype[np.float32]]: return value\n",
            "live_numpy_future",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        future
            .artifact
            .contents()
            .matches("PyArray2<::core::primitive::f32>")
            .count(),
        4
    );
}

#[cfg(feature = "numpy")]
#[test]
fn nested_numpy_wrappers_match_evaluated_future_and_ir_lowering() {
    use pyo3::types::PyAnyMethods;

    let options = GenerationOptions::new().with_typed_numpy(true);
    let ir = Codegen::default()
        .with_generation_options(options.clone())
        .modules_from_ir(
            serde_json::from_str::<SchemaIr>(
                r#"{"modules":[{"name":"numpy_wrappers","is_package":false,"functions":[{"name":"numpy_wrappers.optional","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"Optional[numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]]","has_default":false}],"return_type":"Optional[numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]]"},{"name":"numpy_wrappers.nested","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":"list[numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]]","has_default":false}],"return_type":"list[numpy.ndarray[tuple[int, int], numpy.dtype[numpy.float32]]]"}]}]}"#,
            )
            .unwrap(),
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let ir_rust = ir.artifact.contents().to_owned();
    assert_eq!(
        ir_rust.matches("PyArray2<::core::primitive::f32>").count(),
        4
    );
    assert!(ir_rust.contains("Option<"));
    assert!(ir_rust.contains("Vec<"));
    if !embedded_numpy_available() {
        report_missing_numpy_runtime("nested NumPy live and future annotation assertions");
        return;
    }
    let evaluated = Codegen::default()
        .with_generation_options(options.clone())
        .module_from_str(
            "import numpy as np, typing\ndef optional(value: typing.Optional[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]) -> typing.Optional[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]: return value\ndef nested(value: typing.List[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]) -> typing.List[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]: return value\n",
            "numpy_wrappers",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    pyo3::Python::initialize();
    pyo3::Python::attach(|py| {
        py.import("sys")
            .unwrap()
            .getattr("modules")
            .unwrap()
            .call_method1("pop", ("numpy_wrappers",))
            .unwrap();
    });
    let future = Codegen::default()
        .with_generation_options(options)
        .module_from_str(
            "from __future__ import annotations\nimport numpy as np, typing\ndef optional(value: typing.Optional[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]) -> typing.Optional[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]: return value\ndef nested(value: typing.List[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]) -> typing.List[np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]]: return value\n",
            "numpy_wrappers",
        )
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let typed_lines = |rust: &str| {
        rust.lines()
            .filter(|line| line.contains("PyArray2<::core::primitive::f32>"))
            .map(str::trim)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let mut expected = typed_lines(evaluated.artifact.contents());
    expected.sort();
    assert_eq!(expected.len(), 4, "{}", evaluated.artifact.contents());
    assert!(evaluated.artifact.contents().contains("Option<"));
    assert!(evaluated.artifact.contents().contains("Vec<"));
    let mut future_lines = typed_lines(future.artifact.contents());
    future_lines.sort();
    assert_eq!(future_lines, expected);
    let mut ir_lines = typed_lines(&ir_rust);
    ir_lines.sort();
    assert_eq!(ir_lines, expected);
}

#[cfg(feature = "numpy")]
#[test]
fn typed_numpy_report_and_selection_identity_include_static_dtype_facts() {
    use pyo3::types::{PyAnyMethods, PyDictMethods, PyModuleMethods};

    if !embedded_numpy_available() {
        report_missing_numpy_runtime("typed NumPy report and selection identity assertions");
        return;
    }

    pyo3::Python::initialize();
    let (
        baseline_float32,
        baseline_float64,
        typed_float32,
        typed_float64,
        selected_float32,
        selected_float64,
    ) = pyo3::Python::attach(|py| {
        Codegen::prime_live_runtime(py).unwrap();
        let module = PyModule::from_code(
            py,
            pyo3::ffi::c_str!("import numpy as np, typing\ndef echo(value): return value\n"),
            pyo3::ffi::c_str!("numpy_identity.py"),
            pyo3::ffi::c_str!("numpy_identity"),
        )
        .unwrap();
        let function = module.getattr("echo").unwrap();
        let observations = PyDict::new(py);
        let set_dtype = |dtype: &str| {
            let expression = CString::new(format!(
                "np.ndarray[typing.Tuple[int, int], np.dtype[np.{dtype}]]"
            ))
            .unwrap();
            let annotation = py
                .eval(expression.as_c_str(), Some(&module.dict()), None)
                .unwrap();
            observations.set_item("value", &annotation).unwrap();
            observations.set_item("return", annotation).unwrap();
            function.setattr("__annotations__", &observations).unwrap();
        };
        let generate = |typed_numpy: bool, selected: bool| {
            let mut codegen = Codegen::default()
                .with_generation_options(GenerationOptions::new().with_typed_numpy(typed_numpy));
            if selected {
                codegen = codegen
                    .with_selection(SelectionOptions::new(["numpy_identity.echo"]))
                    .unwrap();
            }
            codegen = codegen.module(&module).unwrap();
            if selected {
                codegen
                    .generate_artifact_with_selection()
                    .unwrap()
                    .generated()
                    .report
                    .operation_id
                    .clone()
                    .unwrap()
            } else {
                codegen
                    .generate_with_report()
                    .unwrap()
                    .report
                    .operation_id
                    .unwrap()
            }
        };

        set_dtype("float32");
        let baseline_float32 = generate(false, false);
        let typed_float32 = generate(true, false);
        let selected_float32 = generate(true, true);
        set_dtype("float64");
        let baseline_float64 = generate(false, false);
        let typed_float64 = generate(true, false);
        let selected_float64 = generate(true, true);
        (
            baseline_float32,
            baseline_float64,
            typed_float32,
            typed_float64,
            selected_float32,
            selected_float64,
        )
    });

    assert_eq!(baseline_float32, baseline_float64);
    assert_ne!(typed_float32, baseline_float32);
    assert_ne!(typed_float32, typed_float64);
    assert_ne!(selected_float32, selected_float64);
    assert!(typed_float32.starts_with("op:"));
}

#[cfg(feature = "numpy")]
#[test]
fn late_typed_numpy_enable_fails_but_final_disabled_policy_restores_defaults() {
    if !embedded_numpy_available() {
        report_missing_numpy_runtime("late typed NumPy policy assertions");
        return;
    }
    let source = "import numpy as np, typing\ndef echo(value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return value\nclass Box:\n    @property\n    def value(self) -> np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]: return None\n    @value.setter\n    def value(self, value: np.ndarray[typing.Tuple[int, int], np.dtype[np.float32]]) -> None: pass\n";
    let baseline = Codegen::default()
        .module_from_str(source, "late_numpy_probe")
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();

    let late_enabled = Codegen::default()
        .module_from_str(source, "late_numpy_probe")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true));
    assert!(
        late_enabled
            .clone()
            .generate_artifact_with_report()
            .unwrap_err()
            .to_string()
            .contains("enabled before source registration")
    );
    let late_disabled = late_enabled
        .with_generation_options(GenerationOptions::new().with_typed_numpy(false))
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(late_disabled.artifact.bytes(), baseline.artifact.bytes());
    assert_eq!(
        late_disabled.report.operation_id,
        baseline.report.operation_id
    );

    let disabled_before_registration = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .with_generation_options(GenerationOptions::new().with_typed_numpy(false))
        .module_from_str(source, "late_numpy_probe")
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        disabled_before_registration.artifact.bytes(),
        baseline.artifact.bytes()
    );
    assert_eq!(
        disabled_before_registration.report.operation_id,
        baseline.report.operation_id
    );

    let normalized_then_disabled = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .module_from_str(source, "late_numpy_probe")
        .unwrap()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(false))
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(
        normalized_then_disabled.artifact.bytes(),
        baseline.artifact.bytes()
    );
    assert_eq!(
        normalized_then_disabled.report.operation_id,
        baseline.report.operation_id
    );
}

#[cfg(not(feature = "numpy"))]
#[test]
fn typed_numpy_option_without_numpy_feature_keeps_untyped_api() {
    let generated = codegen()
        .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
        .generate_artifact_with_report()
        .unwrap();
    let rust = generated.artifact.contents();
    assert!(!rust.contains("::numpy"), "{rust}");
    assert!(rust.contains("PyAny"), "{rust}");
}
