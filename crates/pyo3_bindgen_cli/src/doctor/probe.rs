//! Private, bounded same-executable protocol for explicitly requested trusted Python work.

use super::{Diagnostic, DoctorArgs, EncodedString, Inspection};
use crate::ExitClass;
use pyo3_bindgen::pyo3::{prelude::*, types::PyString};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_CAPTURE: u64 = 1024 * 1024;
const POLL: Duration = Duration::from_millis(20);
const REAP_TIMEOUT: Duration = Duration::from_secs(5);
const FRAME: &[u8] = b"\n\x1ePYO3_BINDGEN_DOCTOR ";
static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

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

struct Workspace {
    path: PathBuf,
    cleanup: bool,
}

impl Workspace {
    fn create() -> io::Result<Self> {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for _ in 0..128 {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "pyo3_bindgen_doctor_{}_{timestamp}_{sequence}",
                std::process::id()
            ));
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            match builder.create(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        cleanup: true,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate an exclusive doctor directory",
        ))
    }

    fn capture(&self, name: &str) -> io::Result<(File, File)> {
        let path = self.path.join(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let writer = options.open(&path)?;
        // Opening separately gives the reader its own cursor, including when a descendant
        // retains the child's writer. A cloned handle would share the writer's cursor.
        let reader = File::open(&path)?;
        Ok((writer, reader))
    }

    fn remove(&mut self) -> io::Result<()> {
        fs::remove_dir_all(&self.path)?;
        self.cleanup = false;
        Ok(())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = fs::remove_dir_all(&self.path);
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

fn monitor(
    child: &mut Child,
    stdout: &File,
    stderr: &File,
    started: Instant,
    timeout: Duration,
) -> Result<ExitStatus, Diagnostic> {
    loop {
        for (name, file) in [("stdout", stdout), ("stderr", stderr)] {
            let size = file
                .metadata()
                .map_err(|error| {
                    diagnostic(
                        "probe_io_failed",
                        format!("Cannot inspect probe {name}: {error}"),
                    )
                })?
                .len();
            if size > MAX_CAPTURE {
                return Err(diagnostic(
                    "probe_output_limit",
                    format!("Probe {name} exceeded the observed 1 MiB capture threshold."),
                ));
            }
        }
        if started.elapsed() >= timeout {
            return Err(diagnostic(
                "probe_timeout",
                format!(
                    "The Python probe exceeded its {}-second deadline.",
                    timeout.as_secs()
                ),
            ));
        }
        if let Some(status) = child.try_wait().map_err(|error| {
            diagnostic(
                "probe_io_failed",
                format!("Cannot inspect probe process status: {error}"),
            )
        })? {
            return Ok(status);
        }
        thread::sleep(POLL.min(timeout.saturating_sub(started.elapsed())));
    }
}

fn read_capture(file: File, name: &str) -> Result<Vec<u8>, Diagnostic> {
    let mut bytes = Vec::new();
    file.take(MAX_CAPTURE + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            diagnostic(
                "probe_io_failed",
                format!("Cannot read probe {name}: {error}"),
            )
        })?;
    if bytes.len() as u64 > MAX_CAPTURE {
        return Err(diagnostic(
            "probe_output_limit",
            format!("Probe {name} exceeded the 1 MiB retained capture limit."),
        ));
    }
    Ok(bytes)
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
    workspace: &mut Workspace,
    started: Instant,
    inspection: &mut Inspection,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<(), Diagnostic> {
    let (stdout_writer, stdout) = workspace.capture("stdout").map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot create probe stdout: {error}"),
        )
    })?;
    let (stderr_writer, stderr) = workspace.capture("stderr").map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot create probe stderr: {error}"),
        )
    })?;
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
        .stdout(stdout_writer)
        .stderr(stderr_writer);
    for name in &args.modules {
        command.arg(format!("--module-name={name}"));
    }
    let mut child = command.spawn().map_err(|error| {
        diagnostic(
            "probe_start_failed",
            format!("Cannot start the Python probe: {error}"),
        )
    })?;
    let result = monitor(
        &mut child,
        &stdout,
        &stderr,
        started,
        Duration::from_secs(args.timeout_seconds),
    );
    let status = match result {
        Ok(status) => Some(status),
        Err(error) => {
            diagnostics.push(error);
            match terminate(&mut child) {
                Ok(status) => Some(status),
                Err(error) => {
                    workspace.cleanup = false;
                    diagnostics.push(diagnostic("probe_cleanup_failed", format!("Direct probe termination is unconfirmed: {error}; captures retained at {:?}.", workspace.path.as_os_str())));
                    None
                }
            }
        }
    };
    inspection.exit_code = status.and_then(|status| status.code());
    let stdout = read_capture(stdout, "stdout");
    let stderr = read_capture(stderr, "stderr");
    inspection.stderr = match stderr {
        Ok(bytes) => Some(EncodedString::from(bytes.as_slice())),
        Err(error) => {
            diagnostics.push(error);
            None
        }
    };
    let stdout = stdout?;
    inspection.stdout = Some(EncodedString::from(stdout.as_slice()));
    if !diagnostics.is_empty() {
        return Ok(());
    }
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
    match Workspace::create() {
        Ok(mut workspace) => {
            if let Err(error) = execute(
                args,
                &mut workspace,
                started,
                &mut inspection,
                &mut failures,
            ) {
                failures.push(error);
            }
            if workspace.cleanup {
                if let Err(error) = workspace.remove() {
                    failures.push(diagnostic(
                        "probe_cleanup_failed",
                        format!(
                            "Cannot remove owned probe directory {:?}: {error}",
                            workspace.path.as_os_str()
                        ),
                    ));
                }
            }
        }
        Err(error) => failures.push(diagnostic(
            "probe_start_failed",
            format!("Cannot create the private probe directory: {error}"),
        )),
    }
    if !failures.is_empty() {
        inspection.status = "failed";
    }
    diagnostics.extend(failures);
    inspection
}

#[cfg(test)]
mod tests {
    use super::{FRAME, decode};
    use serde_json::{Value, json};

    fn frame(response: &Value) -> Vec<u8> {
        let mut bytes = b"captured output".to_vec();
        bytes.extend(FRAME);
        bytes.extend(serde_json::to_vec(response).unwrap());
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
        let (decoded, position) = decode(&frame(&response), &modules).unwrap();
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
            *invalid.pointer_mut(pointer).unwrap() = value;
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
