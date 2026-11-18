//! Private, bounded same-executable protocol for explicitly requested trusted Python work.

use super::dispatch::DoctorArgs;
use super::document::{Diagnostic, EncodedString, Inspection};
use crate::ExitClass;
use pyo3_bindgen::environment;
use pyo3_bindgen::pyo3::prelude::*;
use pyo3_bindgen::pyo3::types::PyString;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(not(unix))]
use std::process;
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{env, mem, thread};

const MAX_CAPTURE: usize = 1024 * 1024;
const READ_CHUNK: usize = 8 * 1024;
const POLL: Duration = Duration::from_millis(20);
const REAP_TIMEOUT: Duration = Duration::from_secs(5);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const SELF_DEADLINE_GRACE: Duration = Duration::from_secs(1);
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

/// Stops the probe one `SELF_DEADLINE_GRACE` after `timeout` passes, whoever started it.
///
/// The parent forwards its own deadline and measures it from before the spawn, so it reaches
/// the deadline, kills and reports `probe_timeout` first; the grace keeps a briefly
/// descheduled parent from seeing this exit instead. This bound only takes effect when no
/// parent does, such as a probe started by hand or one whose parent died.
fn arm_deadline(timeout: Duration) -> io::Result<()> {
    thread::Builder::new()
        .name("doctor-probe-deadline".to_owned())
        .spawn(move || {
            // `sleep` never returns early.
            thread::sleep(timeout + SELF_DEADLINE_GRACE);
            expire();
        })
        .map(drop)
}

#[cfg(unix)]
fn expire() -> ! {
    // `_exit` runs no atexit handlers and flushes no stdio, either of which trusted startup
    // or import code may hold locked.
    // SAFETY: `_exit` takes an integer, dereferences nothing and does not return.
    unsafe { libc::_exit(i32::from(ExitClass::Failure.code())) }
}

#[cfg(not(unix))]
fn expire() -> ! {
    process::exit(i32::from(ExitClass::Failure.code()))
}

pub(super) fn run_child(modules: &[String], timeout: Duration) -> ExitClass {
    // Startup and imports can terminate the process or run arbitrary trusted hooks. The
    // parent remains outside Python and owns the deadline; this is not a sandbox.
    if let Err(error) = arm_deadline(timeout) {
        eprintln!(
            "ERROR[probe_start_failed]: cannot arm the probe deadline: {}",
            crate::escape_diagnostic(&error.to_string())
        );
        return ExitClass::Failure;
    }
    if !environment::initialize_probe_python() {
        return ExitClass::Failure;
    }
    let response = Python::attach(|py| respond(py, modules));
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

/// Inspects the runtime and imports `modules`, in order, inside the attached interpreter.
fn respond(py: Python<'_>, modules: &[String]) -> Response {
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
    let output_errors = flush_python_output(py);
    Response {
        runtime,
        runtime_error,
        modules,
        output_error: (!output_errors.is_empty()).then(|| output_errors.join("; ")),
    }
}

/// The embedding API does not finalize Python. Flush ordinary Python buffers before
/// writing the frame; overridden streams remain trusted and inside the deadline.
fn flush_python_output(py: Python<'_>) -> Vec<String> {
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
    output_errors
}

/// Bytes read from one probe stream by its reader thread.
#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    oversized: bool,
    error: Option<io::Error>,
    closed: bool,
    /// Set once the parent stops collecting; the reader then stops at its next wake-up.
    cancelled: bool,
}

/// A probe stream whose reader waits for data in bounded steps.
trait Source: Read + Send + 'static {
    /// Whether every `ready` call returns within its timeout, so a cancelled reader stops.
    const CANCELLABLE: bool;

    /// Waits at most `timeout` for data, end of stream or an error; `false` means none yet.
    fn ready(&mut self, timeout: Duration) -> io::Result<bool>;
}

impl Source for ChildStdout {
    const CANCELLABLE: bool = cfg!(unix);

    fn ready(&mut self, timeout: Duration) -> io::Result<bool> {
        readable(self, timeout)
    }
}

impl Source for ChildStderr {
    const CANCELLABLE: bool = cfg!(unix);

    fn ready(&mut self, timeout: Duration) -> io::Result<bool> {
        readable(self, timeout)
    }
}

#[cfg(unix)]
fn readable(stream: &impl AsFd, timeout: Duration) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    let mut request = libc::pollfd {
        fd: stream.as_fd().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `request` is one initialized `pollfd` that outlives the call, and the borrowed
    // descriptor stays open throughout it.
    match unsafe { libc::poll(&raw mut request, 1, timeout) } {
        0 => Ok(false),
        -1 => {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(error)
            }
        }
        // Data, hang-up or an error: the next read returns it without blocking.
        _ => Ok(true),
    }
}

/// Without a readiness wait here, the reader blocks in `read` until the stream closes.
#[cfg(not(unix))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "matches the fallible Unix readiness wait"
)]
fn readable<T>(_stream: &T, _timeout: Duration) -> io::Result<bool> {
    Ok(true)
}

/// One probe stream drained into memory by a dedicated reader thread.
///
/// The reader keeps at most `MAX_CAPTURE` bytes plus one sentinel byte. On the sentinel it
/// stops and drops its pipe end, so further writes fail rather than grow the capture. A
/// descendant that inherited the write end can keep the stream open indefinitely; the
/// parent therefore only ever waits for a closed stream with a deadline. When that deadline
/// passes, a cancellable reader (Unix pipes) also stops within one poll interval and drops
/// its pipe end; elsewhere the reader stays blocked until the stream closes or the process
/// exits.
struct Capture {
    name: &'static str,
    state: Arc<Mutex<Captured>>,
    reader: Option<JoinHandle<()>>,
    cancellable: bool,
}

impl Capture {
    fn spawn<S: Source>(name: &'static str, stream: S) -> io::Result<Self> {
        let state = Arc::new(Mutex::new(Captured::default()));
        let shared = Arc::clone(&state);
        let reader = thread::Builder::new()
            .name(format!("doctor-probe-{name}"))
            .spawn(move || drain(stream, &shared))?;
        Ok(Self {
            name,
            state,
            reader: Some(reader),
            cancellable: S::CANCELLABLE,
        })
    }

    fn lock(&self) -> Option<MutexGuard<'_, Captured>> {
        lock(&self.state)
    }

    fn limit_diagnostic(&self) -> Diagnostic {
        diagnostic(
            "probe_output_limit",
            format!("Probe {} exceeded the 1 MiB capture limit.", self.name),
        )
    }

    /// Waits until the stream closes or `deadline` passes and returns the retained bytes
    /// with the diagnostic, if any, that makes them untrustworthy. Returns once the reader
    /// has stopped, unless it is blocked on a stream that cannot be cancelled.
    fn collect(mut self, deadline: Instant) -> (Option<Vec<u8>>, Option<Diagnostic>) {
        let outcome = self.wait(deadline);
        // Only an expired drain cancels; every other outcome comes from a reader that has
        // already returned.
        if self.cancellable || self.lock().is_none_or(|captured| !captured.cancelled) {
            if let Some(reader) = self.reader.take() {
                // `drain` does not panic; a panicked reader leaves nothing more to collect.
                let _ = reader.join();
            }
        }
        outcome
    }

    fn wait(&self, deadline: Instant) -> (Option<Vec<u8>>, Option<Diagnostic>) {
        loop {
            {
                let Some(mut captured) = self.lock() else {
                    let failure = diagnostic(
                        "probe_io_failed",
                        format!(
                            "Probe {} reader failed; its capture is unusable.",
                            self.name
                        ),
                    );
                    return (None, Some(failure));
                };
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
                    captured.cancelled = true;
                    return (Some(mem::take(&mut captured.bytes)), Some(failure));
                }
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // A capture abandoned without `collect` stops its reader too. A poisoned capture
        // has no running reader left to stop.
        if let Some(mut captured) = self.lock() {
            captured.cancelled = true;
        }
    }
}

/// Locks a capture; `None` means a thread panicked while holding it.
///
/// Poisoning is terminal: the stored bytes and flags may be half-updated, so no caller
/// reads them, and the capture reports a reader failure instead.
fn lock(state: &Mutex<Captured>) -> Option<MutexGuard<'_, Captured>> {
    state.lock().ok()
}

fn drain(mut stream: impl Source, state: &Mutex<Captured>) {
    let mut buffer = [0; READ_CHUNK];
    loop {
        let result = stream
            .ready(POLL)
            .and_then(|ready| ready.then(|| stream.read(&mut buffer)).transpose());
        let Some(mut captured) = lock(state) else {
            return;
        };
        if captured.cancelled {
            return;
        }
        match result {
            Ok(None) => (),
            Ok(Some(0)) => {
                captured.closed = true;
                return;
            }
            Ok(Some(read)) => {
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
    /// A capture reached its sentinel byte or its reader failed; collecting that capture
    /// reports it.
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
        // Collecting the capture reports the limit or the reader failure.
        if captures
            .iter()
            .any(|capture| capture.lock().is_none_or(|captured| captured.oversized))
        {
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

/// The private same-executable invocation of the probe for `args`.
fn probe_command(executable: impl AsRef<OsStr>, args: &DoctorArgs) -> Command {
    let mut command = Command::new(executable);
    command
        .args(["doctor", "--__probe"])
        .arg(format!("--timeout-seconds={}", args.timeout_seconds))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in &args.modules {
        command.arg(format!("--module-name={name}"));
    }
    command
}

fn execute(
    args: &DoctorArgs,
    started: Instant,
    inspection: &mut Inspection,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), Diagnostic> {
    let executable = env::current_exe().map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot locate this executable: {error}"),
        )
    })?;
    let mut child = probe_command(executable, args).spawn().map_err(|error| {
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
    if !environment::build_info()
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
    use super::{Capture, FRAME, MAX_CAPTURE, READ_CHUNK, Source, decode};
    use serde_json::{Value, json};
    use std::io::{self, Read};
    use std::sync::Arc;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
    use std::thread;
    use std::time::{Duration, Instant};

    /// A pipe stand-in whose data arrives only when the test sends the next result.
    struct Scripted {
        receiver: Receiver<io::Result<Vec<u8>>>,
        next: Option<io::Result<Vec<u8>>>,
    }

    impl Source for Scripted {
        const CANCELLABLE: bool = true;

        fn ready(&mut self, timeout: Duration) -> io::Result<bool> {
            if self.next.is_none() {
                self.next = match self.receiver.recv_timeout(timeout) {
                    Ok(result) => Some(result),
                    Err(RecvTimeoutError::Timeout) => return Ok(false),
                    Err(RecvTimeoutError::Disconnected) => Some(Ok(Vec::new())),
                };
            }
            Ok(true)
        }
    }

    impl Read for Scripted {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let next = match self.next.take() {
                Some(next) => next,
                None => self.receiver.recv().unwrap_or_else(|_| Ok(Vec::new())),
            };
            let chunk = next?;
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn scripted() -> (SyncSender<io::Result<Vec<u8>>>, Capture) {
        // A rendezvous channel completes each send only once the reader has taken it.
        let (sender, receiver) = sync_channel(0);
        let source = Scripted {
            receiver,
            next: None,
        };
        (
            sender,
            Capture::spawn("stdout", source).expect("scripted stdout capture reader should start"),
        )
    }

    /// A stream whose reads block until the test sends data, as a Windows pipe read does:
    /// `ready` cannot wait with a timeout, so a reader blocked in it cannot be cancelled.
    struct Uncancellable(Receiver<Vec<u8>>);

    impl Source for Uncancellable {
        const CANCELLABLE: bool = false;

        fn ready(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(true)
        }
    }

    impl Read for Uncancellable {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let chunk = self.0.recv().unwrap_or_default();
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    #[test]
    fn a_poisoned_capture_reports_a_reader_failure_without_its_bytes() {
        let (sender, capture) = scripted();
        sender
            .send(Ok(b"partial".to_vec()))
            .expect("scripted capture receiver remains connected");
        let state = Arc::clone(&capture.state);
        let poisoner = thread::spawn(move || {
            let _captured = state.lock();
            panic!("poison the capture");
        });
        assert!(
            poisoner.join().is_err(),
            "the poisoning thread should panic while holding the capture"
        );
        drop(sender);
        let (bytes, failure) = capture.collect(soon());
        assert!(
            bytes.is_none(),
            "a poisoned capture's bytes are not trusted"
        );
        let failure = failure.expect("a poisoned capture reports its reader failure");
        assert_eq!(failure.code, "probe_io_failed");
        assert!(
            failure.message.contains("reader failed"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn an_expired_drain_does_not_wait_for_an_uncancellable_reader() {
        let (sender, receiver) = sync_channel(0);
        let capture = Capture::spawn("stdout", Uncancellable(receiver))
            .expect("uncancellable capture reader should start");
        let (done, finished) = sync_channel(1);
        thread::spawn(move || {
            let _ = done.send(capture.collect(Instant::now() + Duration::from_millis(50)));
        });
        let outcome = finished.recv_timeout(Duration::from_secs(10));
        // Releases the blocked reader whether or not `collect` returned.
        drop(sender);
        let (bytes, failure) =
            outcome.expect("collect returns at the deadline instead of joining a blocked reader");
        assert_eq!(bytes.as_deref(), Some(&b""[..]));
        let failure = failure.expect("an open stream keeps the capture incomplete");
        assert_eq!(failure.code, "probe_io_failed");
    }

    #[test]
    fn an_abandoned_capture_stops_its_reader() {
        let (sender, capture) = scripted();
        drop(capture);
        // The reader drops the scripted stream, and with it the receiver, once it stops.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !matches!(
            sender.try_send(Ok(b"x".to_vec())),
            Err(TrySendError::Disconnected(_))
        ) {
            assert!(
                Instant::now() < deadline,
                "the abandoned reader kept running"
            );
            thread::sleep(Duration::from_millis(5));
        }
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
        assert_eq!(
            capture
                .lock()
                .expect("the capture is not poisoned")
                .bytes
                .len(),
            MAX_CAPTURE + 1
        );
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
        while capture
            .lock()
            .expect("the capture is not poisoned")
            .bytes
            .is_empty()
        {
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

    #[cfg(unix)]
    #[test]
    fn readers_release_a_pipe_that_a_descendant_holds_open_once_the_drain_deadline_passes() {
        use std::io::Read as _;
        use std::process::{Command, Stdio};
        // The shell exits at once; its backgrounded `sleep` keeps the inherited stdout pipe
        // open, exactly as a probe's descendant can.
        let mut shell = Command::new("sh")
            .args([
                "-c",
                "sleep 30 2>/dev/null & echo \"$!\" >&2; printf partial",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("shell fixture starts");
        let capture = Capture::spawn(
            "stdout",
            shell.stdout.take().expect("shell stdout is piped"),
        )
        .expect("stdout capture reader should start");
        let state = Arc::clone(&capture.state);
        let mut descendant = String::new();
        shell
            .stderr
            .take()
            .expect("shell stderr is piped")
            .read_to_string(&mut descendant)
            .expect("shell fixture reports its descendant");
        assert!(shell.wait().expect("shell fixture exits").success());
        while capture
            .lock()
            .expect("the capture is not poisoned")
            .bytes
            .is_empty()
        {
            thread::yield_now();
        }
        let (bytes, failure) = capture.collect(Instant::now() + Duration::from_millis(50));
        // Observe the reader before the descendant goes away and closes the pipe itself. The
        // reader thread owns the pipe end and the only other reference to the state.
        let holders = Arc::strong_count(&state);
        let descendant: libc::pid_t = descendant
            .trim()
            .parse()
            .expect("shell fixture reports a numeric PID");
        // SAFETY: The PID is the fixture's own backgrounded `sleep`; `kill` dereferences nothing.
        assert_eq!(unsafe { libc::kill(descendant, libc::SIGKILL) }, 0);
        assert_eq!(bytes.as_deref(), Some(&b"partial"[..]));
        assert_eq!(
            failure
                .expect("open descendant keeps the capture incomplete")
                .code,
            "probe_io_failed"
        );
        assert_eq!(holders, 1, "the reader still holds the descendant's pipe");
    }

    #[test]
    fn probe_command_forwards_requests_and_the_parent_deadline() {
        use super::super::dispatch::DoctorArgs;
        use clap::Parser;
        let args = DoctorArgs::try_parse_from([
            "doctor",
            "--json",
            "--timeout-seconds",
            "7",
            "--module-name",
            "first",
            "--module-name",
            "second",
        ])
        .expect("doctor arguments parse");
        let command = super::probe_command("pyo3_bindgen", &args);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "doctor",
                "--__probe",
                "--timeout-seconds=7",
                "--module-name=first",
                "--module-name=second",
            ]
        );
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
