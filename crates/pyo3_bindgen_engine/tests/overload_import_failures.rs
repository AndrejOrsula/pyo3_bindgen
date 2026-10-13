use pyo3::types::{PyAnyMethods, PyModule};
use pyo3_bindgen_engine::{
    Codegen, Config, GenerationOptions,
    capture::{CaptureLossReason, CaptureOptions},
};
use std::process::Command;

const CHILD_CASE_ENV: &str = "PYO3_BINDGEN_OVERLOAD_IMPORT_FAILURE_CASE";
const CHILD_RESULT_PREFIX: &str = "OVERLOAD_IMPORT_FAILURE_CHILD_RESULT=";

#[test]
fn overload_import_failures_are_classified_through_live_capture_in_children() {
    let case = match std::env::var(CHILD_CASE_ENV) {
        Ok(case) => case,
        Err(_) => {
            let child_test =
                "overload_import_failures_are_classified_through_live_capture_in_children";
            for case in ["missing", "nested"] {
                let output = Command::new(std::env::current_exe().expect("test executable path"))
                    .args(["--exact", child_test, "--nocapture"])
                    .env(CHILD_CASE_ENV, case)
                    .output()
                    .expect("start isolated overload capture process");
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let marker = format!("{CHILD_RESULT_PREFIX}{case}");
                assert!(
                    output.status.success() && stdout.matches(&marker).count() == 1,
                    "isolated {case} capture did not complete its assertions\nstatus={}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    output.status,
                );
            }
            return;
        }
    };
    assert!(matches!(case.as_str(), "missing" | "nested"));
    pyo3::Python::initialize();
    pyo3::Python::attach(|py| {
        let typing = py.import("typing").expect("import stdlib typing");
        if typing
            .hasattr("get_overloads")
            .expect("check typing provider")
        {
            typing
                .delattr("get_overloads")
                .expect("remove provider before engine priming");
        }
        Codegen::prime_live_runtime(py).expect("prime runtime without typing provider");

        let sys = py.import("sys").expect("import sys");
        let modules = sys.getattr("modules").expect("sys.modules");
        modules
            .call_method1("pop", ("typing_extensions", py.None()))
            .expect("clear extension module cache");

        let hook_source = format!(
            "class MissingTypingExtensionsFinder:\n    def find_spec(self, fullname, path=None, target=None):\n        if fullname == 'typing_extensions':\n            if {case:?} == 'missing':\n                raise ModuleNotFoundError('typing_extensions is absent', name='typing_extensions')\n            raise ModuleNotFoundError('nested dependency is absent', name='missing_dependency')\n"
        );
        let hook_code = std::ffi::CString::new(hook_source).expect("finder source without NUL");
        let finder_module = PyModule::from_code(
            py,
            hook_code.as_c_str(),
            pyo3::ffi::c_str!("overload_import_failure_finder.py"),
            pyo3::ffi::c_str!("overload_import_failure_finder"),
        )
        .expect("define isolated finder");
        let finder = finder_module
            .getattr("MissingTypingExtensionsFinder")
            .expect("finder type")
            .call0()
            .expect("finder instance");
        sys.getattr("meta_path")
            .expect("sys.meta_path")
            .call_method1("insert", (0, finder))
            .expect("install isolated finder");

        let source = "import typing\n@typing.overload\ndef choose(value: int) -> int: ...\n@typing.overload\ndef choose(value: str) -> str: ...\ndef choose(value): return value\n";
        let partial = Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_overloads(true))
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .expect("enable partial capture")
            .module_from_str(source, "overload_import_failure")
            .expect("register overloaded module")
            .capture()
            .expect("partial capture should retain ordinary callable");
        let expected_reason = if case == "missing" {
            CaptureLossReason::OverloadsUnavailable
        } else {
            CaptureLossReason::OverloadsUnreadable
        };
        assert!(
            partial
                .manifest()
                .assessment()
                .losses()
                .iter()
                .any(|loss| loss.reason() == expected_reason),
            "{case} import must produce {expected_reason:?}; got {:?}",
            partial.manifest().assessment().losses(),
        );
        assert!(
            !partial.manifest().assessment().complete(),
            "{case} import failure must keep partial capture incomplete",
        );

        let strict = Codegen::new(config())
            .with_generation_options(GenerationOptions::new().with_overloads(true))
            .with_capture(CaptureOptions::default())
            .expect("enable strict capture")
            .module_from_str(source, "overload_import_failure_strict")
            .expect("register strict overloaded module")
            .capture();
        assert!(
            strict.is_err(),
            "strict capture must reject {case} import loss"
        );
        println!("{CHILD_RESULT_PREFIX}{case}");
    });
}

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}
