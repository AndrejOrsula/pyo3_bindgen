use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn fixed_worker_generates_without_initializing_python() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pyo3_bindgen_ir_service"))
        .arg("--worker")
        .env("PYTHONHOME", "/definitely-not-a-python-home")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start worker binary");
    child
        .stdin
        .take()
        .expect("worker stdin")
        .write_all(br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#)
        .expect("write IR request");
    let output = child.wait_with_output().expect("wait for worker");
    assert!(output.status.success(), "worker exit: {}", output.status);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("worker JSON");
    assert!(value.get("error").is_none(), "worker returned {value}");
    assert!(value["rust"].is_string(), "worker rust field: {value}");
    assert!(
        value["analysis"].is_object(),
        "worker analysis field: {value}"
    );
    assert!(value["report"].is_object(), "worker report field: {value}");
    assert!(output.stderr.is_empty(), "worker emitted diagnostics");
}

#[test]
fn malformed_metadata_is_reported_without_initializing_python() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pyo3_bindgen_ir_service"))
        .arg("--worker")
        .env("PYTHONHOME", "/definitely-not-a-python-home")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start worker binary");
    child
        .stdin
        .take()
        .expect("worker stdin")
        .write_all(br#"{"schema":{"modules":[{"name":"example","is_package":false}]},"extensions":{"pyo3_bindgen.stub":{"invalid":true}}}"#)
        .expect("write IR request");
    let output = child.wait_with_output().expect("wait for worker");
    assert!(output.status.success(), "worker exit: {}", output.status);
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).expect("worker JSON");
    assert!(value.get("error").is_none(), "worker returned {value}");
    let Some(diagnostics) = value["report"]["diagnostics"].as_array() else {
        panic!(
            "worker report diagnostics should be an array: {}",
            value["report"]
        );
    };
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic["code"] == "overload_unconsumed"
                && diagnostic["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("status is Invalid"))
        }),
        "malformed metadata status missing: {}",
        value["report"]
    );
    assert!(output.stderr.is_empty(), "worker emitted diagnostics");
}
