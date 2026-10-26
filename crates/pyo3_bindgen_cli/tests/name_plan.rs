use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

const MAX_NAMES: usize = 100_000;
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

#[cfg(target_os = "linux")]
#[test]
fn name_plan_output_io_failure_is_not_usage_rejection() {
    let mut raw = std::process::Command::new("sh");
    raw.args([
        "-c",
        "exec \"$1\" name-plan > /dev/full",
        "name-plan-io",
        env!("CARGO_BIN_EXE_pyo3_bindgen"),
    ]);
    let mut command = assert_cmd::Command::from_std(raw);
    command
        .write_stdin(r#"{"python_names":["Example"]}"#)
        .timeout(std::time::Duration::from_secs(10));
    command.assert().code(3).stderr(predicate::str::contains(
        "ERROR[output_publication_uncertain]",
    ));

    let mut help = std::process::Command::new("sh");
    help.args([
        "-c",
        "exec \"$1\" name-plan --help > /dev/full",
        "name-plan-help-io",
        env!("CARGO_BIN_EXE_pyo3_bindgen"),
    ]);
    let output = help
        .output()
        .expect("name-plan help subprocess should produce output");
    assert_eq!(
        output.status.code(),
        Some(3),
        "help output failure should be classified as publication uncertainty: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("ERROR[output_publication_uncertain]: failed to deliver name-plan help:")
    );
}

fn request_with_names(count: usize, name: &str) -> Vec<u8> {
    let mut request = String::from(r#"{"python_names":["#);
    for index in 0..count {
        if index > 0 {
            request.push(',');
        }
        request.push('"');
        request.push_str(name);
        request.push('"');
    }
    request.push_str("]}");
    request.into_bytes()
}

fn request_with_size(size: usize) -> Vec<u8> {
    const PREFIX: &[u8] = b"{\"python_names\":[\"";
    const SUFFIX: &[u8] = b"\"]}";
    assert!(
        size >= PREFIX.len() + SUFFIX.len(),
        "requested request size must fit the JSON prefix and suffix"
    );

    let mut request = Vec::with_capacity(size);
    request.extend_from_slice(PREFIX);
    request.resize(size - SUFFIX.len(), b'!');
    request.extend_from_slice(SUFFIX);
    request
}

fn assert_invalid_request(request: Vec<u8>, signal: &str) {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .arg("name-plan")
        .write_stdin(request)
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("ERROR[invalid_arguments]"))
        .stderr(predicate::str::contains(signal));
}

fn assert_exact_invalid_request(request: Vec<u8>, stderr: &str) {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .arg("name-plan")
        .write_stdin(request)
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::eq(stderr));
}

fn assert_empty_variants(request: Vec<u8>) {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .arg("name-plan")
        .write_stdin(request)
        .assert()
        .success()
        .stdout(predicate::eq("{\"variants\":[]}\n"))
        .stderr(predicate::str::is_empty());
}

#[test]
fn name_plan_help_does_not_read_stdin_or_start_python() {
    for flag in ["--help", "-h"] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_pyo3_bindgen"))
            .args(["name-plan", flag])
            .env("PYTHONHOME", "/definitely/missing/python")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("name-plan help subprocess should start");
        let held_stdin = child
            .stdin
            .take()
            .expect("name-plan help subprocess should have piped stdin");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if child
                .try_wait()
                .expect("name-plan help subprocess status should be readable")
                .is_some()
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let kill = child.kill();
                let wait = child.wait();
                drop(held_stdin);
                panic!("name-plan {flag} waited for stdin (kill: {kill:?}, wait: {wait:?})");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(held_stdin);

        let output = child
            .wait_with_output()
            .expect("name-plan help subprocess output should be collected");
        assert!(
            output.status.success(),
            "name-plan {flag} failed: {output:?}"
        );
        let stdout =
            String::from_utf8(output.stdout).expect("name-plan help output should be valid UTF-8");
        for expected in [
            "Usage: pyo3_bindgen name-plan",
            "python_names",
            "variants",
            "No Python interpreter is started.",
        ] {
            assert!(stdout.contains(expected), "missing {expected:?} in help");
        }
        assert_eq!(
            output.stderr.as_slice(),
            b"",
            "unexpected stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn batch_name_plan_is_ordered_drop_empty_and_first_collision_wins() {
    let mut command = cargo_bin_cmd!("pyo3_bindgen");
    command
        .arg("name-plan")
        .write_stdin(
            r#"{"python_names":["AL_PHA","al_pha","3GAMMA","!!!","self","café"]}"#,
        )
        .assert()
        .success()
        .stdout(predicate::eq(
            "{\"variants\":[{\"python_name\":\"AL_PHA\",\"rust_name\":\"AlPha\"},{\"python_name\":\"3GAMMA\",\"rust_name\":\"V3gamma\"},{\"python_name\":\"self\",\"rust_name\":\"VSelf\"},{\"python_name\":\"café\",\"rust_name\":\"Café\"}]}\n",
        ));
}

#[test]
fn name_plan_rejects_invalid_requests_without_partial_output() {
    let mut invalid_utf8 = b"{\"python_names\":[\"".to_vec();
    invalid_utf8.push(0xff);
    invalid_utf8.extend_from_slice(b"\"]}");

    let cases = [
        ("empty", Vec::new(), "invalid name-plan JSON request"),
        ("malformed", b"{".to_vec(), "invalid name-plan JSON request"),
        ("invalid UTF-8", invalid_utf8, "invalid unicode code point"),
        (
            "trailing JSON",
            br#"{"python_names":[]} trailing"#.to_vec(),
            "trailing characters",
        ),
        ("missing names", br"{}".to_vec(), "missing field"),
        (
            "wrong root type",
            b"[]".to_vec(),
            "invalid name-plan JSON request",
        ),
        (
            "wrong names type",
            br#"{"python_names":"x"}"#.to_vec(),
            "invalid type",
        ),
        (
            "wrong element type",
            br#"{"python_names":[1]}"#.to_vec(),
            "invalid type",
        ),
        (
            "unknown field",
            br#"{"python_names":[],"extra":true}"#.to_vec(),
            "unknown field",
        ),
        (
            "too many names",
            request_with_names(MAX_NAMES + 1, "!"),
            "name-plan request exceeds 100000 names",
        ),
        (
            "request too large",
            request_with_size(MAX_REQUEST_BYTES + 1),
            "name-plan request exceeds 8388608 bytes",
        ),
    ];

    for (_case, request, signal) in cases {
        assert_invalid_request(request, signal);
    }
}

#[test]
fn name_plan_reports_deterministic_diagnostics() {
    assert_exact_invalid_request(
        b"{".to_vec(),
        "ERROR[invalid_arguments]: invalid name-plan JSON request: EOF while parsing an object at line 1 column 1\n",
    );
    assert_exact_invalid_request(
        br#"{"python_names":[],"extra":true}"#.to_vec(),
        "ERROR[invalid_arguments]: invalid name-plan JSON request: unknown field `extra`, expected `python_names` at line 1 column 26\n",
    );
}

#[test]
fn name_plan_accepts_empty_and_limit_boundaries() {
    assert_empty_variants(request_with_names(0, "!"));
    assert_empty_variants(request_with_names(MAX_NAMES, "!"));
    assert_empty_variants(request_with_size(MAX_REQUEST_BYTES));
}

#[test]
fn name_plan_rejects_extra_arguments_without_partial_output() {
    for args in [
        &["name-plan", "unexpected"][..],
        &["name-plan", "--help", "unexpected"][..],
        &["name-plan", "-h", "unexpected"][..],
    ] {
        let mut command = cargo_bin_cmd!("pyo3_bindgen");
        command
            .args(args)
            .write_stdin(br#"{"python_names":[]}"#)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::eq(
                "ERROR[invalid_arguments]: name-plan accepts no command-line arguments\n",
            ));
    }
}
