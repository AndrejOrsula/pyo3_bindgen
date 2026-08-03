use pyo3::types::PyAnyMethods;
use pyo3_bindgen_engine::Codegen;

const CHILD_ENV: &str = "PYO3_BINDGEN_PRELOADED_RUNTIME_CHILD";

#[test]
fn preloaded_module_contract_is_enforced_in_a_fresh_process() {
    if std::env::var_os(CHILD_ENV).is_some() {
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("preloaded_module_contract_child")
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .output()
        .expect("fresh-process contract probe must start");
    assert!(
        output.status.success(),
        "fresh-process contract probe failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn preloaded_module_contract_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }

    pyo3::Python::initialize();
    pyo3::Python::attach(|py| {
        let unprimed = pyo3::types::PyModule::new(py, "unprimed_target").unwrap();
        let error = match Codegen::default().module(&unprimed) {
            Ok(_) => panic!("unprimed preloaded module was accepted"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("prime_live_runtime"));

        let inspect = py.import("inspect").unwrap();
        let original_signature = inspect.getattr("signature").unwrap();
        inspect
            .setattr("signature", pyo3::types::PyDict::new(py))
            .unwrap();
        let error = Codegen::prime_live_runtime(py)
            .expect_err("a replaced stdlib anchor must not become the live baseline");
        assert!(
            error.to_string().contains("inspect.signature"),
            "unexpected priming error: {error}",
        );
        inspect.setattr("signature", original_signature).unwrap();

        Codegen::prime_live_runtime(py).unwrap();
        let primed = pyo3::types::PyModule::new(py, "primed_target").unwrap();
        Codegen::default()
            .module(&primed)
            .expect("explicitly primed preloaded module must be accepted");
    });
}
