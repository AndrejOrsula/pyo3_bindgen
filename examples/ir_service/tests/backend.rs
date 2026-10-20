use serde_json::Value;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[path = "../src/limits.rs"]
mod limits;
#[path = "../src/sandbox.rs"]
mod sandbox;

use sandbox::{Backend, BackendError};

const MINIMAL_IR: &[u8] = br#"{"schema":{"modules":[{"name":"example","is_package":false}]}}"#;

#[tokio::test]
async fn linux_backend_preflights_and_runs_the_real_worker() {
    let executable = std::path::Path::new(env!("CARGO_BIN_EXE_pyo3_bindgen_ir_service"));
    let backend = Backend::preflight(executable)
        .await
        .expect("host enforces cgroup, tmpfs, network, mount, and capability limits");

    let output = backend
        .run(MINIMAL_IR.to_vec(), CancellationToken::new())
        .await
        .expect("real worker completes inside the isolated service");
    let response: Value = serde_json::from_slice(&output.stdout).expect("worker emits JSON");
    assert!(response.get("rust").is_some(), "response: {response}");
    assert!(response.get("analysis").is_some(), "response: {response}");
    assert!(response.get("report").is_some(), "response: {response}");
    assert!(output.stderr.len() <= 128 * 1024);

    let error = backend
        .run(vec![0; 1024 * 1024 + 1], CancellationToken::new())
        .await
        .expect_err("oversized input must not spawn a service");
    assert_eq!(error, BackendError::InputTooLarge);
}

#[tokio::test]
async fn linux_backend_kills_descendants_on_cancel_overflow_oom_and_deadline() {
    let helper = std::env::current_exe().expect("integration test executable");
    let backend =
        Arc::new(Backend::for_test_worker(&helper).expect("prepare real Linux sandbox runtime"));

    let cancellation = CancellationToken::new();
    let cancel_backend = backend.clone();
    let cancel_token = cancellation.clone();
    let cancel_job = tokio::spawn(async move {
        cancel_backend
            .run_test_worker(b"cancel".to_vec(), cancel_token)
            .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    cancellation.cancel();
    let cancel_result = cancel_job.await.expect("cancellation runner task join");
    assert!(
        matches!(&cancel_result, Err(BackendError::Cancelled)),
        "cancellation result: {cancel_result:?}"
    );

    let overflow_result = backend
        .run_test_worker(b"overflow".to_vec(), CancellationToken::new())
        .await;
    assert!(
        matches!(overflow_result, Err(BackendError::OutputTooLarge)),
        "the output reader must stop the exact service after its cap"
    );

    let previous_unit = sandbox::last_test_unit();
    let oom_backend = backend.clone();
    let oom_task = tokio::spawn(async move {
        oom_backend
            .run_test_worker(b"oom".to_vec(), CancellationToken::new())
            .await
    });
    let oom_unit = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(unit) = sandbox::last_test_unit() {
                if Some(unit.clone()) != previous_unit {
                    break unit;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("backend launched the OOM test unit");
    let mut observed_oom_kill = false;
    let mut oom_samples = 0usize;
    let mut last_events = None;
    let monitor_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    while !oom_task.is_finished() && tokio::time::Instant::now() < monitor_deadline {
        if let Some(cgroup) = unit_cgroup(&oom_unit).await {
            if let Ok(events) = std::fs::read_to_string(cgroup.join("memory.events")) {
                oom_samples += 1;
                last_events = Some(events.clone());
                observed_oom_kill |= events
                    .lines()
                    .find_map(|line| line.strip_prefix("oom_kill "))
                    .is_some_and(|value| value.parse::<u64>().is_ok_and(|count| count > 0));
            }
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        matches!(
            oom_task.await.expect("OOM runner task join"),
            Err(BackendError::Failed | BackendError::TimedOut)
        ),
        "a worker above the cgroup memory limit must fail and leave no descendants"
    );
    assert!(
        observed_oom_kill,
        "cgroup memory.events must record the real OOM kill; unit={oom_unit}, samples={oom_samples}, events={last_events:?}"
    );

    assert!(
        matches!(
            backend
                .run_test_worker(b"timeout".to_vec(), CancellationToken::new())
                .await,
            Err(BackendError::Failed | BackendError::TimedOut)
        ),
        "the transient service deadline must terminate the worker group"
    );
}

#[test]
fn backend_worker_helper() {
    if std::env::var_os("IR_BACKEND_TEST_HELPER").is_none() {
        return;
    }

    let mut input = Vec::new();
    std::io::stdin()
        .read_to_end(&mut input)
        .expect("read test mode");
    match input.as_slice() {
        b"cancel" | b"timeout" => {
            let mut child = helper_child(b"child");
            if input == b"cancel" {
                std::io::stdout()
                    .write_all(b"child started\n")
                    .expect("write test handshake");
                std::io::stdout().flush().expect("flush test handshake");
            }
            loop {
                thread::sleep(Duration::from_secs(1));
                let _ = child.try_wait();
            }
        }
        b"child" => loop {
            thread::sleep(Duration::from_secs(60));
        },
        b"overflow" => {
            let stdout = std::io::stdout();
            let mut stdout = stdout.lock();
            let bytes = [b'x'; 8192];
            for _ in 0..(16 * 1024 * 1024 / bytes.len() + 2) {
                stdout.write_all(&bytes).expect("write oversized output");
            }
            stdout.flush().expect("flush oversized output");
        }
        b"oom" => {
            let mut child = helper_child(b"child");
            let mut bytes = Vec::with_capacity(768 * 1024 * 1024);
            let page = vec![0_u8; 8 * 1024 * 1024];
            while bytes.len() < 768 * 1024 * 1024 {
                bytes.extend_from_slice(&page);
                thread::sleep(Duration::from_millis(5));
            }
            std::hint::black_box(bytes);
            let _ = child.kill();
            let _ = child.wait();
            panic!("cgroup memory limit did not stop the test worker");
        }
        _ => panic!("unknown backend test mode"),
    }
}

async fn unit_cgroup(unit: &str) -> Option<std::path::PathBuf> {
    let output = tokio::process::Command::new("/usr/bin/systemctl")
        .args(["--user", "show", "--property=ControlGroup", "--value", unit])
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let relative = String::from_utf8(output.stdout).ok()?;
    let relative = relative.trim().trim_start_matches('/');
    (!relative.is_empty()).then(|| std::path::Path::new("/sys/fs/cgroup").join(relative))
}

fn helper_child(mode: &[u8]) -> std::process::Child {
    let mut child = Command::new("/worker")
        .args(["--exact", "backend_worker_helper", "--nocapture"])
        .env_clear()
        .env("IR_BACKEND_TEST_HELPER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sandbox child");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(mode)
        .expect("send child mode");
    child
}
