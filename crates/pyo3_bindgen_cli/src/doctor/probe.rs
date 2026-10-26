//! Private, bounded same-executable protocol for explicitly requested trusted Python work.

use super::dispatch::DoctorArgs;
use super::document::{Diagnostic, EncodedString, Inspection};
use crate::ExitClass;
use pyo3_bindgen::pyo3::prelude::*;
use pyo3_bindgen::pyo3::types::PyString;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{mem, thread};

const MAX_CAPTURE: usize = 1024 * 1024;
const READ_CHUNK: usize = 8 * 1024;
const POLL: Duration = Duration::from_millis(20);
const REAP_TIMEOUT: Duration = Duration::from_secs(5);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME: &[u8] = b"\n\x1ePYO3_BINDGEN_DOCTOR ";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Runtime {
    pub implementation: String,
    pub version: String,
    pub executable: EncodedString,
    pub prefix: EncodedString,
    pub base_prefix: EncodedString,
    pub sys_path: Vec<EncodedString>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Module {
    pub name: String,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Response {
    runtime: Option<Runtime>,
    runtime_error: Option<String>,
    modules: Vec<Module>,
    output_error: Option<String>,
}

fn python_string(value: &Bound<'_, PyAny>) -> PyResult<EncodedString> {
    let value = value.cast::<PyString>()?;
    Ok(EncodedString {
        value: value.to_string_lossy().into_owned(),
        lossy: value.to_str().is_err(),
    })
}

fn runtime(py: Python<'_>) -> PyResult<Runtime> {
    let sys = py.import("sys")?;
    let mut sys_path = Vec::new();
    for item in sys.getattr("path")?.try_iter()? {
        sys_path.push(python_string(&item?)?);
    }
    Ok(Runtime {
        implementation: sys.getattr("implementation")?.getattr("name")?.extract()?,
        version: sys.getattr("version")?.extract()?,
        executable: python_string(&sys.getattr("executable")?)?,
        prefix: python_string(&sys.getattr("prefix")?)?,
        base_prefix: python_string(&sys.getattr("base_prefix")?)?,
        sys_path,
    })
}

pub(super) fn run_child(modules: &[String]) -> ExitClass {
    // Startup and imports can terminate the process or run arbitrary trusted hooks. The
    // parent remains outside Python and owns the deadline; this is not a sandbox.
    if !pyo3_bindgen::environment::initialize_probe_python() {
        return ExitClass::Failure;
    }
    let response = Python::attach(|py| {
        let (runtime, runtime_error) = match runtime(py) {
            Ok(runtime) => (Some(runtime), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let modules = modules
            .iter()
            .map(|name| {
                let error = py
                    .import(name.as_str())
                    .err()
                    .map(|error| error.to_string());
                Module {
                    name: name.clone(),
                    status: if error.is_some() { "error" } else { "ok" }.to_owned(),
                    error,
                }
            })
            .collect();
        // The embedding API does not finalize Python. Flush ordinary Python buffers before
        // writing the frame; overridden streams remain trusted and inside the deadline.
        let mut output_errors = Vec::new();
        if let Ok(sys) = py.import("sys") {
            for name in ["stdout", "stderr"] {
                if let Ok(stream) = sys.getattr(name) {
                    if let Err(error) = stream.call_method0("flush") {
                        output_errors.push(format!("{name}: {error}"));
                    }
                }
            }
        }
        Response {
            runtime,
            runtime_error,
            modules,
            output_error: (!output_errors.is_empty()).then(|| output_errors.join("; ")),
        }
    });
    let result = serde_json::to_vec(&response)
        .map_err(io::Error::other)
        .and_then(|json| {
            let mut stdout = io::stdout().lock();
            stdout.write_all(FRAME)?;
            stdout.write_all(&json)?;
            stdout.write_all(b"\n")?;
            stdout.flush()
        });
    if result.is_ok() {
        ExitClass::Success
    } else {
        ExitClass::Failure
    }
}

/// Bytes read from one probe stream by its reader thread.
#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    oversized: bool,
    error: Option<io::Error>,
    closed: bool,
}

/// One probe stream drained into memory by a dedicated reader thread.
///
/// The reader keeps at most `MAX_CAPTURE` bytes plus one sentinel byte. On the sentinel it
/// stops and drops its pipe end, so further writes fail rather than grow the capture. A
/// descendant that inherited the write end can keep the stream open indefinitely; the
/// parent therefore only ever waits for a closed stream with a deadline.
struct Capture {
    name: &'static str,
    state: Arc<Mutex<Captured>>,
}

impl Capture {
    fn spawn(name: &'static str, stream: impl Read + Send + 'static) -> io::Result<Self> {
        let state = Arc::new(Mutex::new(Captured::default()));
        let shared = Arc::clone(&state);
        thread::Builder::new()
            .name(format!("doctor-probe-{name}"))
            .spawn(move || drain(stream, &shared))?;
        Ok(Self { name, state })
    }

    fn lock(&self) -> MutexGuard<'_, Captured> {
        lock(&self.state)
    }

    fn limit_diagnostic(&self) -> Diagnostic {
        diagnostic(
            "probe_output_limit",
            format!("Probe {} exceeded the 1 MiB capture limit.", self.name),
        )
    }

    /// Waits until the stream closes or `deadline` passes and returns the retained bytes
    /// with the diagnostic, if any, that makes them untrustworthy.
    fn collect(&self, deadline: Instant) -> (Option<Vec<u8>>, Option<Diagnostic>) {
        loop {
            {
                let mut captured = self.lock();
                if captured.oversized {
                    return (None, Some(self.limit_diagnostic()));
                }
                if let Some(error) = captured.error.take() {
                    let failure = diagnostic(
                        "probe_io_failed",
                        format!("Cannot read probe {}: {error}", self.name),
                    );
                    return (Some(mem::take(&mut captured.bytes)), Some(failure));
                }
                if captured.closed {
                    return (Some(mem::take(&mut captured.bytes)), None);
                }
                if Instant::now() >= deadline {
                    let failure = diagnostic(
                        "probe_io_failed",
                        format!(
                            "Probe {} stayed open {} seconds after the direct probe stopped; a descendant process retains it.",
                            self.name,
                            DRAIN_TIMEOUT.as_secs()
                        ),
                    );
                    return (Some(captured.bytes.clone()), Some(failure));
                }
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
}

fn lock(state: &Mutex<Captured>) -> MutexGuard<'_, Captured> {
    // The reader never panics while holding the lock; recovering keeps the bytes it stored.
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn drain(mut stream: impl Read, state: &Mutex<Captured>) {
    let mut buffer = [0; READ_CHUNK];
    loop {
        let result = stream.read(&mut buffer);
        let mut captured = lock(state);
        match result {
            Ok(0) => {
                captured.closed = true;
                return;
            }
            Ok(read) => {
                let room = (MAX_CAPTURE + 1).saturating_sub(captured.bytes.len());
                captured.bytes.extend_from_slice(&buffer[..read.min(room)]);
                if captured.bytes.len() > MAX_CAPTURE {
                    captured.oversized = true;
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) => {
                captured.error = Some(error);
                return;
            }
        }
    }
}

fn diagnostic(code: &'static str, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        severity: "error",
        code,
        message: message.into(),
        guidance: "Check the captured probe output, Python startup environment and explicitly requested trusted modules; retry after correcting the reported cause.",
    }
}

fn terminate(child: &mut Child) -> io::Result<ExitStatus> {
    if let Ok(Some(status)) = child.try_wait() {
        return Ok(status);
    }
    // A concurrent natural exit can make kill fail. Reaping remains the decisive evidence.
    let kill = child.kill();
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Err(error) => return Err(error),
            Ok(None) => (),
        }
        if started.elapsed() >= REAP_TIMEOUT {
            return Err(kill.err().unwrap_or_else(|| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "direct probe termination was not confirmed",
                )
            }));
        }
        thread::sleep(POLL);
    }
}

/// Why monitoring stopped before the direct probe exited.
enum Interrupted {
    /// A capture reached its sentinel byte; collecting that capture reports it.
    Oversized,
    Failed(Diagnostic),
}

fn monitor(
    child: &mut Child,
    captures: &[Capture],
    started: Instant,
    timeout: Duration,
) -> Result<ExitStatus, Interrupted> {
    loop {
        if captures.iter().any(|capture| capture.lock().oversized) {
            return Err(Interrupted::Oversized);
        }
        if started.elapsed() >= timeout {
            return Err(Interrupted::Failed(diagnostic(
                "probe_timeout",
                format!(
                    "The Python probe exceeded its {}-second deadline.",
                    timeout.as_secs()
                ),
            )));
        }
        if let Some(status) = child.try_wait().map_err(|error| {
            Interrupted::Failed(diagnostic(
                "probe_io_failed",
                format!("Cannot inspect probe process status: {error}"),
            ))
        })? {
            return Ok(status);
        }
        thread::sleep(POLL.min(timeout.saturating_sub(started.elapsed())));
    }
}

/// Kills and reaps the direct probe, recording unconfirmed termination.
fn stop(child: &mut Child, diagnostics: &mut Vec<Diagnostic>) -> Option<ExitStatus> {
    match terminate(child) {
        Ok(status) => Some(status),
        Err(error) => {
            diagnostics.push(diagnostic(
                "probe_cleanup_failed",
                format!("Direct probe termination is unconfirmed: {error}."),
            ));
            None
        }
    }
}

fn decode(bytes: &[u8], modules: &[String]) -> Result<(Response, usize), Diagnostic> {
    let fail = || {
        diagnostic(
            "probe_protocol_failed",
            "The Python probe did not produce one valid, consistent response frame.",
        )
    };
    let mut frames = bytes
        .windows(FRAME.len())
        .enumerate()
        .filter_map(|(index, value)| (value == FRAME).then_some(index));
    let position = frames.next().ok_or_else(fail)?;
    if frames.next().is_some() {
        return Err(fail());
    }
    let response: Response =
        serde_json::from_slice(&bytes[position + FRAME.len()..]).map_err(|_| fail())?;
    if response.runtime.is_some() == response.runtime_error.is_some()
        || response.modules.len() != modules.len()
        || response
            .modules
            .iter()
            .zip(modules)
            .any(|(actual, requested)| {
                actual.name != *requested
                    || !matches!(
                        (actual.status.as_str(), actual.error.is_some()),
                        ("ok", false) | ("error", true)
                    )
            })
    {
        return Err(fail());
    }
    Ok((response, position))
}

fn execute(
    args: &DoctorArgs,
    started: Instant,
    inspection: &mut Inspection,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), Diagnostic> {
    let executable = std::env::current_exe().map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot locate this executable: {error}"),
        )
    })?;
    let mut command = Command::new(executable);
    command
        .args(["doctor", "--__probe-v1"])
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &args.modules {
        command.arg(format!("--module-name={name}"));
    }
    let mut child = command.spawn().map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot start the Python probe: {error}"),
        )
    })?;
    let stdout = child.stdout.take().expect("probe stdout is piped");
    let stderr = child.stderr.take().expect("probe stderr is piped");
    let captures = match Capture::spawn("stdout", stdout)
        .and_then(|stdout| Ok([stdout, Capture::spawn("stderr", stderr)?]))
    {
        Ok(captures) => captures,
        Err(error) => {
            diagnostics.push(diagnostic(
                "probe_start_failed",
                format!("Cannot start a probe output reader: {error}"),
            ));
            stop(&mut child, diagnostics);
            return Ok(());
        }
    };
    let status = match monitor(
        &mut child,
        &captures,
        started,
        Duration::from_secs(args.timeout_seconds),
    ) {
        Ok(status) => Some(status),
        Err(interrupted) => {
            if let Interrupted::Failed(error) = interrupted {
                diagnostics.push(error);
            }
            stop(&mut child, diagnostics)
        }
    };
    inspection.exit_code = status.and_then(|status| status.code());
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    let [stdout, stderr] = captures.map(|capture| {
        let (bytes, failure) = capture.collect(deadline);
        diagnostics.extend(failure);
        bytes
    });
    inspection.stdout = stdout.as_deref().map(EncodedString::from);
    inspection.stderr = stderr.as_deref().map(EncodedString::from);
    if !diagnostics.is_empty() {
        return Ok(());
    }
    let stdout = stdout.expect("a capture without a diagnostic retains its bytes");
    if !status.is_some_and(|status| status.success()) {
        return Err(diagnostic(
            "probe_exit_failed",
            format!("The Python probe exited unsuccessfully: {status:?}."),
        ));
    }
    let (response, frame) = decode(&stdout, &args.modules)?;
    inspection.stdout = Some(EncodedString::from(&stdout[..frame]));
    inspection.runtime = response.runtime;
    inspection.modules = response.modules;
    if let Some(error) = response.output_error {
        diagnostics.push(diagnostic(
            "probe_io_failed",
            format!("Cannot flush the probe's Python output streams: {error}"),
        ));
    }
    if let Some(error) = response.runtime_error {
        diagnostics.push(diagnostic(
            "runtime_inspection_failed",
            format!("Cannot inspect initialized Python metadata: {error}"),
        ));
    }
    for module in &inspection.modules {
        if let Some(error) = &module.error {
            diagnostics.push(diagnostic(
                "module_import_failed",
                format!("Import {:?} failed: {error}", module.name),
            ));
        }
    }
    if diagnostics.is_empty() {
        inspection.status = "completed";
    }
    Ok(())
}

pub(super) fn inspect(args: &DoctorArgs, diagnostics: &mut Vec<Diagnostic>) -> Inspection {
    let started = Instant::now();
    let mut inspection = Inspection {
        status: "failed",
        runtime: None,
        modules: args
            .modules
            .iter()
            .map(|name| Module {
                name: name.clone(),
                status: "unavailable".to_owned(),
                error: None,
            })
            .collect(),
        stdout: None,
        stderr: None,
        exit_code: None,
    };
    let mut failures = Vec::new();
    if !pyo3_bindgen::environment::build_info()
        .python()
        .initialization_supported()
    {
        diagnostics.push(Diagnostic {
            severity: "error", code: "runtime_initialization_unsupported",
            message: "This generator build does not support diagnostic interpreter initialization.".to_owned(),
            guidance: "Use a CPython-linked build for trusted startup/import diagnosis; the external-IR generation path does not require initialization.",
        });
        return inspection;
    }
    if let Err(error) = execute(args, started, &mut inspection, &mut failures) {
        failures.push(error);
    }
    if !failures.is_empty() {
        inspection.status = "failed";
    }
    diagnostics.extend(failures);
    inspection
}

#[cfg(test)]
mod tests {
    use super::{Capture, FRAME, MAX_CAPTURE, READ_CHUNK, decode};
    use serde_json::{Value, json};
    use std::io::{self, Read};
    use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
    use std::thread;
    use std::time::{Duration, Instant};

    /// A pipe stand-in whose reads block until the test sends the next result.
    struct Scripted(Receiver<io::Result<Vec<u8>>>);

    impl Read for Scripted {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match self.0.recv() {
                Ok(Ok(chunk)) => {
                    buffer[..chunk.len()].copy_from_slice(&chunk);
                    Ok(chunk.len())
                }
                Ok(Err(error)) => Err(error),
                Err(_) => Ok(0),
            }
        }
    }

    fn scripted() -> (SyncSender<io::Result<Vec<u8>>>, Capture) {
        // A rendezvous channel completes each send only once the reader has taken it.
        let (sender, receiver) = sync_channel(0);
        (
            sender,
            Capture::spawn("stdout", Scripted(receiver))
                .expect("scripted stdout capture reader should start"),
        )
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    #[test]
    fn captures_keep_the_exact_limit_and_close_the_stream_at_the_sentinel() {
        let (sender, capture) = scripted();
        for _ in 0..MAX_CAPTURE / READ_CHUNK {
            sender
                .send(Ok(vec![b'x'; READ_CHUNK]))
                .expect("scripted capture receiver remains connected");
        }
        drop(sender);
        let (bytes, failure) = capture.collect(soon());
        assert_eq!(bytes.map(|bytes| bytes.len()), Some(MAX_CAPTURE));
        assert!(failure.is_none());

        let (sender, capture) = scripted();
        let mut accepted = 0;
        while sender.send(Ok(vec![b'x'; READ_CHUNK])).is_ok() {
            accepted += 1;
        }
        // The chunk carrying the sentinel byte is the last one the reader accepts.
        assert_eq!(accepted, MAX_CAPTURE / READ_CHUNK + 1);
        assert_eq!(capture.lock().bytes.len(), MAX_CAPTURE + 1);
        let (bytes, failure) = capture.collect(soon());
        assert!(bytes.is_none());
        assert_eq!(
            failure.expect("capture reports its output limit").code,
            "probe_output_limit"
        );
    }

    #[test]
    fn interrupted_reads_retry_and_read_errors_keep_partial_bytes() {
        let (sender, capture) = scripted();
        for result in [
            Ok(b"a".to_vec()),
            Err(io::ErrorKind::Interrupted.into()),
            Ok(b"b".to_vec()),
            Err(io::Error::other("broken stream")),
        ] {
            sender
                .send(result)
                .expect("scripted capture receiver remains connected");
        }
        let (bytes, failure) = capture.collect(soon());
        assert_eq!(bytes.as_deref(), Some(&b"ab"[..]));
        let failure = failure.expect("capture reports the scripted I/O failure");
        assert_eq!(failure.code, "probe_io_failed");
        assert!(
            failure.message.contains("broken stream"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn streams_left_open_report_partial_bytes_once_the_drain_deadline_passes() {
        let (sender, capture) = scripted();
        sender
            .send(Ok(b"partial".to_vec()))
            .expect("scripted capture receiver remains connected");
        while capture.lock().bytes.is_empty() {
            thread::yield_now();
        }
        let started = Instant::now();
        let (bytes, failure) = capture.collect(started + Duration::from_millis(50));
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert_eq!(bytes.as_deref(), Some(&b"partial"[..]));
        let failure = failure.expect("open descendant keeps the capture incomplete");
        assert_eq!(failure.code, "probe_io_failed");
        assert!(
            failure.message.contains("descendant"),
            "{}",
            failure.message
        );
        drop(sender);
    }

    fn frame(response: &Value) -> Vec<u8> {
        let mut bytes = b"captured output".to_vec();
        bytes.extend(FRAME);
        bytes.extend(serde_json::to_vec(response).expect("scripted probe response serializes"));
        bytes.push(b'\n');
        bytes
    }

    #[test]
    fn protocol_validation_requires_one_consistent_response_for_exact_requests() {
        let response = json!({
            "runtime": null, "runtime_error": "metadata failed",
            "modules": [{"name": "sys", "status": "ok", "error": null}], "output_error": null,
        });
        let modules = ["sys".to_owned()];
        let (decoded, position) =
            decode(&frame(&response), &modules).expect("scripted probe response decodes");
        assert_eq!(position, b"captured output".len());
        assert_eq!(decoded.runtime_error.as_deref(), Some("metadata failed"));
        for (pointer, value) in [
            ("/runtime_error", Value::Null),
            ("/modules/0/name", json!("other")),
            ("/modules/0/status", json!("error")),
            ("/modules/0/error", json!("unexpected error")),
            ("/modules", json!([])),
        ] {
            let mut invalid = response.clone();
            *invalid
                .pointer_mut(pointer)
                .expect("invalid response fixture contains the targeted field") = value;
            assert_eq!(
                decode(&frame(&invalid), &modules).unwrap_err().code,
                "probe_protocol_failed"
            );
        }
        let valid = frame(&response);
        for invalid in [
            b"no frame".to_vec(),
            [valid.as_slice(), valid.as_slice()].concat(),
            [valid.as_slice(), b"trailing text"].concat(),
            [FRAME, b"{malformed"].concat(),
        ] {
            assert!(decode(&invalid, &modules).is_err());
        }
    }
}
