#![allow(clippy::unwrap_used)]
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{io, thread};

const PACKAGES: &[&str] = &[
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
];

const INTERFACE_PACKAGES: &[&str] = &[
    "pyo3_bindgen_engine",
    "pyo3_bindgen",
    "pyo3_bindgen_macros",
    "pyo3_bindgen_cli",
];
const FACADE_PACKAGE_PATCHES: &[&str] = &["pyo3_bindgen_engine", "pyo3_bindgen_macros"];
const MACRO_PACKAGE_PATCHES: &[&str] = &["pyo3_bindgen_engine"];
const CLI_PACKAGE_PATCHES: &[&str] =
    &["pyo3_bindgen", "pyo3_bindgen_engine", "pyo3_bindgen_macros"];
// These bounds exist to catch a hung child, not to assert build performance. Each nested `cargo`
// call compiles PyO3 and the packaged crate from scratch, so a busy machine or a fresh toolchain
// can legitimately take many minutes: a tight bound turns that into a spurious failure, which is
// exactly what a 180-second version did three times on a loaded machine while passing when
// run alone. A 900-second version then failed the same way: the packaged `feature_bindings` run
// passed all 24 tests in 1,369 s at a load average of 30 to 60 on 32 cores. Keep them generous
// enough that only a real hang trips them, and below the 60-minute CI job limit.
// `PYO3_BINDGEN_CONSUMER_TIMEOUT_SECS` replaces both for every nested Cargo build, as it
// replaces the engine and facade consumer bounds; see `nested_cargo_timeout`.
const CARGO_TIMEOUT: Duration = Duration::from_secs(2_700);
const CONSUMER_TIMEOUT: Duration = Duration::from_secs(2_700);
const NESTED_CARGO_TIMEOUT_ENV: &str = "PYO3_BINDGEN_CONSUMER_TIMEOUT_SECS";
const MAX_NESTED_CARGO_TIMEOUT_SECS: u64 = 86_400;
const CLI_PROCESS_TIMEOUT: Duration = Duration::from_secs(120);
const DIRECT_CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TIMEOUT_CHILD_ENV: &str = "PYO3_BINDGEN_PACKAGE_ARCHIVES_TIMEOUT_CHILD";
const TIMEOUT_CHILD_ROLE: &str = "pyo3-bindgen-package-archives-timeout-child-v1";
const DESCENDANT_PID_ENV: &str = "PYO3_BINDGEN_PACKAGE_ARCHIVES_DESCENDANT_PID";
#[cfg(unix)]
const DESCENDANT_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const CHILD_START_MARKER_ENV: &str = "PYO3_BINDGEN_PACKAGE_ARCHIVES_CHILD_START_MARKER";
const CHILD_START_MARKER: &[u8] = b"pyo3-bindgen-package-archives-child-started-v1\n";
const CLI_LONG_FLAGS: &[&str] = &[
    "--analysis",
    "--async-adapters",
    "--blocklist-name",
    "--call-builders",
    "--check",
    "--deny-warnings",
    "--enum-class-fallback",
    "--enum-alias-identity",
    "--enum-string-backed",
    "--explicit-none",
    "--flag-enum-values",
    "--help",
    "--include-private",
    "--ir",
    "--lenient-ir",
    "--literal-unions",
    "--max-analysis-bytes",
    "--max-ir-bytes",
    "--module-name",
    "--no-deduplicate-inherited-members",
    "--no-inherent-forwarders",
    "--no-traverse-submodules",
    "--nested-classes",
    "--open-enum-values",
    "--output",
    "--output-dir",
    "--overloads",
    "--precision-budget",
    "--precision-reason",
    "--precision-symbol",
    "--referenced-types",
    "--report",
    "--root",
    "--semantic-manifest",
    "--strict-completeness",
    "--typed-numpy",
    "--version",
    "--warning-budget",
    "--write-if-changed",
];
// Keep these fixtures inside the CLI package: this integration test is shipped in the CLI
// archive and must not reach back into a sibling source package when that archive is unpacked.
const MACRO_PASS_SOURCE: &str = r#"
use pyo3_bindgen::import_python;

import_python!("math");

pub fn python_pi(py: ::pyo3::Python<'_>) -> ::pyo3::PyResult<f64> {
    math::pi(py)
}
"#;
const MACRO_COMPILE_FAIL_SOURCE: &str = "
use pyo3_bindgen::import_python;

import_python!(42);
";

struct PackagedArchive {
    name: &'static str,
    root: PathBuf,
}

fn workspace_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .map(Path::to_path_buf)
}

fn source_workspace() -> Option<(PathBuf, String)> {
    let root = workspace_root()?;
    let manifest = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    manifest.contains("[workspace]").then_some((root, manifest))
}

/// Returns `default`, or the override in `PYO3_BINDGEN_CONSUMER_TIMEOUT_SECS` for a host too
/// loaded to finish the nested builds in time. A malformed or out-of-range value fails the test
/// instead of falling back.
fn nested_cargo_timeout(default: Duration) -> Duration {
    nested_cargo_timeout_from(
        std::env::var_os(NESTED_CARGO_TIMEOUT_ENV).as_deref(),
        default,
    )
}

fn nested_cargo_timeout_from(value: Option<&std::ffi::OsStr>, default: Duration) -> Duration {
    let Some(value) = value else {
        return default;
    };
    match value.to_str().map(str::parse::<u64>) {
        Some(Ok(seconds)) if (1..=MAX_NESTED_CARGO_TIMEOUT_SECS).contains(&seconds) => {
            Duration::from_secs(seconds)
        }
        _ => panic!(
            "{NESTED_CARGO_TIMEOUT_ENV} must be a whole number of seconds from 1 to \
             {MAX_NESTED_CARGO_TIMEOUT_SECS}, got {value:?}"
        ),
    }
}

#[test]
fn nested_cargo_timeout_override_accepts_only_whole_seconds_in_range() {
    assert_eq!(
        nested_cargo_timeout_from(None, CARGO_TIMEOUT),
        CARGO_TIMEOUT
    );
    for (value, seconds) in [("1", 1), ("2700", 2_700), ("86400", 86_400)] {
        assert_eq!(
            nested_cargo_timeout_from(Some(std::ffi::OsStr::new(value)), CARGO_TIMEOUT),
            Duration::from_secs(seconds),
        );
    }
    for value in [
        "",
        "0",
        "-5",
        "1.5",
        "15m",
        " 900",
        "86401",
        "18446744073709551616",
    ] {
        let payload = match std::panic::catch_unwind(|| {
            nested_cargo_timeout_from(Some(std::ffi::OsStr::new(value)), CARGO_TIMEOUT)
        }) {
            Ok(timeout) => panic!("{value:?} must be rejected, got {timeout:?}"),
            Err(payload) => payload,
        };
        let message = payload
            .downcast_ref::<String>()
            .expect("the rejection must carry a formatted message");
        assert!(message.contains(NESTED_CARGO_TIMEOUT_ENV), "{message}");
    }
}

#[test]
fn documented_capture_replay_workflow_runs_in_both_consumer_editions() {
    let Some((root, _)) = source_workspace() else {
        eprintln!("SKIP capture tutorial: source workspace unavailable in package archive");
        return;
    };
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    let section = readme
        .split_once("### Capturing and replaying Python interfaces\n")
        .expect("README capture tutorial must exist")
        .1
        .split("\n### ")
        .next()
        .unwrap();
    let snippet = |language: &str, index: usize| {
        section
            .split(&format!("```{language}\n"))
            .nth(index + 1)
            .unwrap_or_else(|| panic!("missing capture tutorial {language} block {index}"))
            .split_once("\n```")
            .unwrap()
            .0
    };
    // Execute the documented argument vectors directly, without a shell.
    let command = |text: &str, directory: &TempDir| {
        let words: Vec<_> = text.split_whitespace().collect();
        let mut words = words.as_slice();
        let python_path = words.first() == Some(&"env");
        if python_path {
            assert_eq!(words[1], "PYTHONPATH=.");
            words = &words[2..];
        }
        let mut command = match words[0] {
            "pyo3_bindgen" => Command::new(env!("CARGO_BIN_EXE_pyo3_bindgen")),
            "cargo" => Command::new("cargo"),
            other => panic!("unexpected tutorial executable {other}"),
        };
        command
            .args(&words[1..])
            .current_dir(directory.path())
            .env_remove("RUST_LOG")
            .env_remove("PYTHONHOME");
        if python_path {
            command.env("PYTHONPATH", ".");
        }
        if words[0] == "cargo" {
            command.arg("--offline").env_remove("CARGO_TARGET_DIR");
        }
        command
    };
    for edition in ["2021", "2024"] {
        let mut directory = TempDir::create(&format!("capture_tutorial_{edition}"));
        fs::create_dir(directory.path().join("src")).unwrap();
        fs::write(
            directory.path().join("captured_tutorial.py"),
            snippet("py", 0),
        )
        .unwrap();
        fs::write(directory.path().join("src/main.rs"), snippet("rs", 0)).unwrap();
        fs::write(directory.path().join("Cargo.toml"), format!(
            "[package]\nname = \"capture_tutorial\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n{}\n",
            snippet("toml", 0)
        )).unwrap();
        for (index, label) in [(0, "documented capture"), (1, "documented replay")] {
            let mut command = command(snippet("sh", index), &directory);
            if index == 1 {
                command.env("PYTHONHOME", directory.path().join("unavailable-python"));
            }
            let output = run_or_panic(label, &mut command, CLI_PROCESS_TIMEOUT, &mut directory);
            assert_eq!(
                output.status.code(),
                Some(if cfg!(unix) { 0 } else { 3 }),
                "{label}: {}",
                diagnostics(&output)
            );
            assert!(
                output.stdout.is_empty(),
                "{label} should not write to stdout: {}",
                diagnostics(&output)
            );
        }
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.path().join("replay-report.json")).unwrap())
                .unwrap();
        assert_eq!(
            report["complete"], true,
            "documented replay should report complete output"
        );
        assert!(
            report["python"].is_null(),
            "documented replay should not require a Python runtime: {report}"
        );
        assert!(
            report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["code"] == "capture_manifest")
        );
        let mut runtime = command(snippet("sh", 2), &directory);
        let output = run_or_panic(
            "documented capture consumer",
            &mut runtime,
            nested_cargo_timeout(CONSUMER_TIMEOUT),
            &mut directory,
        );
        assert_command_succeeds("documented capture consumer", output);
    }
}

struct TempDir {
    path: PathBuf,
    remove_on_drop: bool,
}

impl TempDir {
    fn create(name: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();

        for attempt in 0..128_u32 {
            let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "pyo3_bindgen_{name}_{}_{}_{}_{}",
                std::process::id(),
                timestamp,
                sequence,
                attempt
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        remove_on_drop: true,
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!(
                    "temporary package directory {} should be created: {error}",
                    path.display()
                ),
            }
        }

        panic!("could not allocate an exclusive temporary package directory for `{name}`");
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn retain(&mut self) {
        self.remove_on_drop = false;
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.remove_on_drop {
            if let Err(error) = fs::remove_dir_all(&self.path) {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!(
                        "failed to remove owned temporary package directory {}: {error}",
                        self.path.display()
                    );
                }
            }
        } else {
            eprintln!(
                "retaining owned temporary package directory after child timeout or uncertain termination: {}",
                self.path.display()
            );
        }
    }
}

#[derive(Debug)]
enum BoundedCommandErrorKind {
    OutputFile {
        stream: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    OutputRead {
        stream: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Spawn {
        source: io::Error,
    },
    StatusCheck {
        source: io::Error,
        kill: io::Result<()>,
        reap: io::Result<ExitStatus>,
    },
    Timeout {
        timeout: Duration,
        kill: io::Result<()>,
        reap: io::Result<ExitStatus>,
    },
}

#[derive(Debug)]
struct BoundedCommandError {
    kind: BoundedCommandErrorKind,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    working_directory: PathBuf,
}

impl std::fmt::Display for BoundedCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            BoundedCommandErrorKind::OutputFile {
                stream,
                path,
                source,
            } => write!(
                formatter,
                "could not open {stream} log {}: {source}",
                path.display()
            )?,
            BoundedCommandErrorKind::OutputRead {
                stream,
                path,
                source,
            } => write!(
                formatter,
                "could not read {stream} log {}: {source}",
                path.display()
            )?,
            BoundedCommandErrorKind::Spawn { source } => {
                write!(formatter, "could not spawn direct child: {source}")?;
            }
            BoundedCommandErrorKind::StatusCheck { source, kill, reap } => {
                write!(formatter, "direct child status check failed: {source}; ")?;
                write_termination_results(formatter, kill, reap)?;
            }
            BoundedCommandErrorKind::Timeout {
                timeout,
                kill,
                reap,
            } => {
                write!(formatter, "direct child timed out after {timeout:?}; ")?;
                write_termination_results(formatter, kill, reap)?;
            }
        }
        write!(
            formatter,
            "; stdout log: {}; stderr log: {}; working directory: {}; owned processes: {OWNED_PROCESSES}",
            self.stdout_path.display(),
            self.stderr_path.display(),
            self.working_directory.display(),
        )
    }
}

fn write_termination_results(
    formatter: &mut std::fmt::Formatter<'_>,
    kill: &io::Result<()>,
    reap: &io::Result<ExitStatus>,
) -> std::fmt::Result {
    write!(
        formatter,
        "owned-process kill={kill:?}; direct-child reap={reap:?}"
    )
}

fn bounded_command_error(
    kind: BoundedCommandErrorKind,
    stdout_path: &Path,
    stderr_path: &Path,
    working_directory: &TempDir,
) -> BoundedCommandError {
    BoundedCommandError {
        kind,
        stdout_path: stdout_path.to_owned(),
        stderr_path: stderr_path.to_owned(),
        working_directory: working_directory.path().to_owned(),
    }
}

/// What a timeout kills: on Unix the process group the child leads, so nested Cargo builds die
/// with it; elsewhere only the direct child.
const OWNED_PROCESSES: &str = if cfg!(unix) {
    "process group"
} else {
    "direct child"
};

/// Starts the child as the leader of a new process group on Unix, which makes the group the
/// child and every descendant that does not leave it. A process that starts its own session,
/// such as a shared sccache server, leaves the group and is not owned.
fn own_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// Kills the owned processes: the child's process group on Unix, else the direct child. The
/// child is not reaped yet, so its PID still names the group and cannot be reused.
fn kill_owned_processes(child: &mut Child) -> io::Result<()> {
    #[cfg(unix)]
    {
        let group = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
        // SAFETY: `kill` has no memory-safety preconditions; a negative PID addresses the
        // process group created at spawn.
        if unsafe { libc::kill(-group, libc::SIGKILL) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // ESRCH: every member has already exited; the reap below collects the child.
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(());
        }
        Err(error)
    }
    #[cfg(not(unix))]
    {
        child.kill()
    }
}

/// Kill the owned processes and reap the direct child, with a finite reap window. Processes
/// that left the group, such as a shared sccache server's compiler, are not owned and may still
/// hold the log handles.
fn terminate_owned_processes(child: &mut Child) -> (io::Result<()>, io::Result<ExitStatus>) {
    let kill = kill_owned_processes(child);
    let deadline = Instant::now() + DIRECT_CHILD_REAP_TIMEOUT;
    let reap = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
            Ok(None) => {
                break Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "direct child did not exit during the bounded reap window",
                ));
            }
            Err(error) => break Err(error),
        }
    };
    (kill, reap)
}

/// Run a direct child with file-backed, complete stdout/stderr and a finite deadline. On
/// timeout or status error its process group is killed (Unix); the group does not receive the
/// terminal's interrupt.
///
/// The returned `Output` reads the complete logs because cargo/package protocol output is part of
/// these assertions. Only timeout and status-check paths retain the caller-owned directory.
fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    working_directory: &mut TempDir,
) -> Result<Output, Box<BoundedCommandError>> {
    static NEXT_LOG_ID: AtomicU64 = AtomicU64::new(0);
    let log_id = NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed);
    let stdout_path = working_directory
        .path()
        .join(format!("bounded-command-{log_id}.stdout"));
    let stderr_path = working_directory
        .path()
        .join(format!("bounded-command-{log_id}.stderr"));
    let stdout = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stdout_path)
        .map_err(|source| {
            Box::new(bounded_command_error(
                BoundedCommandErrorKind::OutputFile {
                    stream: "stdout",
                    path: stdout_path.clone(),
                    source,
                },
                &stdout_path,
                &stderr_path,
                working_directory,
            ))
        })?;
    let stderr = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)
        .map_err(|source| {
            Box::new(bounded_command_error(
                BoundedCommandErrorKind::OutputFile {
                    stream: "stderr",
                    path: stderr_path.clone(),
                    source,
                },
                &stdout_path,
                &stderr_path,
                working_directory,
            ))
        })?;
    own_process_group(command);
    // A background process group that reads the terminal would stop on SIGTTIN.
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .map_err(|source| {
            Box::new(bounded_command_error(
                BoundedCommandErrorKind::Spawn { source },
                &stdout_path,
                &stderr_path,
                working_directory,
            ))
        })?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                thread::sleep(remaining.min(CHILD_POLL_INTERVAL));
            }
            Ok(None) => {
                working_directory.retain();
                let (kill, reap) = terminate_owned_processes(&mut child);
                return Err(Box::new(bounded_command_error(
                    BoundedCommandErrorKind::Timeout {
                        timeout,
                        kill,
                        reap,
                    },
                    &stdout_path,
                    &stderr_path,
                    working_directory,
                )));
            }
            Err(error) => {
                working_directory.retain();
                let (kill, reap) = terminate_owned_processes(&mut child);
                return Err(Box::new(bounded_command_error(
                    BoundedCommandErrorKind::StatusCheck {
                        source: error,
                        kill,
                        reap,
                    },
                    &stdout_path,
                    &stderr_path,
                    working_directory,
                )));
            }
        }
    };

    let stdout = fs::read(&stdout_path).map_err(|source| {
        Box::new(bounded_command_error(
            BoundedCommandErrorKind::OutputRead {
                stream: "stdout",
                path: stdout_path.clone(),
                source,
            },
            &stdout_path,
            &stderr_path,
            working_directory,
        ))
    })?;
    let stderr = fs::read(&stderr_path).map_err(|source| {
        Box::new(bounded_command_error(
            BoundedCommandErrorKind::OutputRead {
                stream: "stderr",
                path: stderr_path.clone(),
                source,
            },
            &stdout_path,
            &stderr_path,
            working_directory,
        ))
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn assert_command_succeeds(name: &str, output: Output) {
    assert!(
        output.status.success(),
        "{name} failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// A successful cargo status does not prove that a libtest filter matched anything. The
// per-test result line is the positive execution marker; avoid timing and locale-sensitive
// summary parsing while requiring the expected test exactly once.
fn parse_libtest_passed_tests(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("test ")?.strip_suffix(" ... ok"))
        .collect()
}

fn validate_libtest_execution(output: &str, expected_test_name: &str) -> Result<(), String> {
    let passed_tests = parse_libtest_passed_tests(output);
    let expected_count = passed_tests
        .iter()
        .filter(|&&test_name| test_name == expected_test_name)
        .count();
    if expected_count != 1 {
        return Err(format!(
            "expected exactly one passing `{expected_test_name}` test, found {expected_count}; passing tests: {passed_tests:?}"
        ));
    }
    Ok(())
}

fn assert_libtest_execution(name: &str, output: &Output, expected_test_name: &str) {
    let text = diagnostics(output);
    if let Err(error) = validate_libtest_execution(&text, expected_test_name) {
        panic!(
            "{name} did not prove execution of `{expected_test_name}`: {error}\noutput:\n{text}"
        );
    }
}

#[cfg(test)]
mod libtest_execution_tests {
    use super::validate_libtest_execution;

    const PASSING_TEST: &str = "expected_test";

    #[test]
    fn accepts_one_named_passing_test() {
        let output = format!("running 1 test\ntest {PASSING_TEST} ... ok");
        assert!(
            validate_libtest_execution(&output, PASSING_TEST).is_ok(),
            "the expected passing test line should be accepted"
        );
    }

    #[test]
    fn rejects_successful_zero_test_child() {
        let output = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed";
        let error = validate_libtest_execution(output, PASSING_TEST).unwrap_err();
        assert!(
            error.contains("found 0"),
            "unexpected zero-test error: {error}"
        );
    }

    #[test]
    fn rejects_missing_or_duplicate_expected_test_line() {
        let missing = "running 1 test\ntest other_test ... ok";
        let missing_error = validate_libtest_execution(missing, PASSING_TEST).unwrap_err();
        assert!(
            missing_error.contains("found 0"),
            "unexpected missing-test error: {missing_error}"
        );

        let duplicate =
            format!("running 2 tests\ntest {PASSING_TEST} ... ok\ntest {PASSING_TEST} ... ok");
        let duplicate_error = validate_libtest_execution(&duplicate, PASSING_TEST).unwrap_err();
        assert!(
            duplicate_error.contains("found 2"),
            "unexpected duplicate-test error: {duplicate_error}"
        );
    }
}

#[test]
fn bounded_consumer_timeout_kills_descendants_and_retains_directory() {
    if std::env::var(TIMEOUT_CHILD_ENV).as_deref() == Ok(TIMEOUT_CHILD_ROLE) {
        let marker_path = std::env::var_os(CHILD_START_MARKER_ENV)
            .expect("timeout child must receive its start-marker path");
        // A nested Cargo build owns descendants; this stand-in must die with the child. Its PID
        // is recorded before the start marker.
        #[cfg(unix)]
        {
            #[expect(
                clippy::zombie_processes,
                reason = "the descendant must outlive this child until the runner kills both"
            )]
            let descendant = Command::new("sleep")
                .arg("60")
                .stdin(Stdio::null())
                .spawn()
                .expect("timeout child descendant must spawn");
            fs::write(
                std::env::var_os(DESCENDANT_PID_ENV)
                    .expect("timeout child must receive its descendant PID path"),
                descendant.id().to_string(),
            )
            .expect("timeout child must record its descendant PID");
        }
        fs::write(marker_path, CHILD_START_MARKER).expect("timeout child must write start marker");
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }
    assert!(
        std::env::var_os(TIMEOUT_CHILD_ENV).is_none(),
        "timeout regression child role must be exact"
    );

    let mut directory = TempDir::create("package_archives_timeout");
    let root = directory.path().to_owned();
    let marker_path = root.join("child.started");
    let descendant_pid_path = root.join("child.descendant-pid");
    let mut command = Command::new(std::env::current_exe().expect("test executable must exist"));
    command
        .args([
            "--exact",
            "bounded_consumer_timeout_kills_descendants_and_retains_directory",
            "--nocapture",
        ])
        .current_dir(&root)
        .env(TIMEOUT_CHILD_ENV, TIMEOUT_CHILD_ROLE)
        .env(CHILD_START_MARKER_ENV, &marker_path)
        .env(DESCENDANT_PID_ENV, &descendant_pid_path);

    let error = run_bounded(&mut command, Duration::from_secs(5), &mut directory)
        .expect_err("the deliberately sleeping direct child must hit the deadline");
    assert_eq!(
        fs::read(&marker_path).expect("timeout evidence requires a started child"),
        CHILD_START_MARKER,
        "the exact child-start marker proves that the child test executed"
    );
    match &error.kind {
        BoundedCommandErrorKind::Timeout { kill, reap, .. } => {
            assert!(kill.is_ok(), "owned-process kill error was lost: {kill:?}");
            assert!(reap.is_ok(), "direct-child reap error was lost: {reap:?}");
        }
        other => panic!("expected a bounded timeout, got {other:?}"),
    }
    #[cfg(unix)]
    assert_descendant_exits(&descendant_pid_path);
    let stdout_path = error.stdout_path.clone();
    let stderr_path = error.stderr_path.clone();
    assert!(stdout_path.is_file(), "timeout stdout log must be retained");
    assert!(stderr_path.is_file(), "timeout stderr log must be retained");

    // The direct child was reaped and, on Unix, its descendant is gone, so cleanup of this exact
    // test-owned directory is safe after proving that Drop retains it on timeout.
    drop(directory);
    assert!(
        root.is_dir(),
        "timeout must retain the owned directory and file-backed logs"
    );
    assert!(
        stdout_path.is_file(),
        "retained timeout stdout log disappeared"
    );
    assert!(
        stderr_path.is_file(),
        "retained timeout stderr log disappeared"
    );
    fs::remove_dir_all(&root).expect("test-owned retained directory must be removable");
}

/// Asserts that the descendant recorded by the timeout child is gone shortly after the timeout,
/// and kills a survivor so a failing run leaves nothing behind.
#[cfg(unix)]
fn assert_descendant_exits(pid_path: &Path) {
    let pid: libc::pid_t = fs::read_to_string(pid_path)
        .expect("timeout child descendant PID must be recorded")
        .trim()
        .parse()
        .expect("timeout child descendant PID must be an integer");
    assert!(pid > 0, "timeout child descendant PID must be positive");
    let deadline = Instant::now() + DESCENDANT_EXIT_TIMEOUT;
    // SAFETY: `kill` has no memory-safety preconditions; signal 0 only probes existence.
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() >= deadline {
            // SAFETY: as above; the PID was recorded by this test's own child moments ago.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!(
                "descendant {pid} of the timed-out child survived for {DESCENDANT_EXIT_TIMEOUT:?}"
            );
        }
        thread::sleep(CHILD_POLL_INTERVAL);
    }
}

fn run_or_panic(
    name: &str,
    command: &mut Command,
    timeout: Duration,
    working_directory: &mut TempDir,
) -> Output {
    run_bounded(command, timeout, working_directory)
        .unwrap_or_else(|error| panic!("{name} should run within {timeout:?}: {error}"))
}

fn host_target(working_directory: &mut TempDir) -> String {
    let rustc = std::env::var_os("RUSTC").map_or_else(
        || {
            Path::new(env!("CARGO"))
                .parent()
                .expect("Cargo executable should have a parent directory")
                .join(if cfg!(windows) { "rustc.exe" } else { "rustc" })
        },
        PathBuf::from,
    );
    let mut command = Command::new(rustc);
    command.arg("-vV");
    let output = run_or_panic(
        "matching rustc host target query",
        &mut command,
        CARGO_TIMEOUT,
        working_directory,
    );
    assert!(
        output.status.success(),
        "matching rustc host target query failed with {}\n{}",
        output.status,
        diagnostics(&output)
    );
    String::from_utf8(output.stdout)
        .expect("matching rustc host target query should return UTF-8")
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_owned))
        .filter(|target| !target.is_empty())
        .expect("matching rustc host target query should report a non-empty host target")
}

fn package_and_extract(
    root: &Path,
    version: &str,
    temp: &mut TempDir,
    name: &'static str,
) -> PackagedArchive {
    let package_target = temp.path().join(format!("{name}-package-target"));
    let mut package = Command::new(env!("CARGO"));
    package
        .args([
            "package",
            "--offline",
            "--locked",
            "--allow-dirty",
            "--no-verify",
            "-p",
            name,
            "--target-dir",
        ])
        .arg(&package_target)
        .current_dir(root);
    for &dependency in package_patch_names(name) {
        let dependency_path = root.join("crates").join(dependency);
        // Release versions may not exist in the local index yet. Cargo still normalizes the
        // archived manifest to registry dependencies; this patch only lets the source workspace
        // prepare that archive without publishing sibling packages first.
        append_patch_config(&mut package, dependency, &dependency_path);
    }
    let package = run_or_panic(
        "cargo package",
        &mut package,
        nested_cargo_timeout(CARGO_TIMEOUT),
        temp,
    );
    assert_command_succeeds(&format!("cargo package for {name}"), package);

    let archive = package_target
        .join("package")
        .join(format!("{name}-{version}.crate"));
    assert!(
        archive.is_file(),
        "cargo package should create {}",
        archive.display()
    );
    let extracted_root = temp.path().join("archives");
    fs::create_dir_all(&extracted_root).expect("archive extraction directory should be created");
    let mut extract = Command::new("tar");
    extract
        .args(["-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&extracted_root);
    let extract = run_or_panic(
        &format!("extract packaged {name}"),
        &mut extract,
        CARGO_TIMEOUT,
        temp,
    );
    assert_command_succeeds(&format!("extract packaged {name}"), extract);

    let extracted_package = extracted_root.join(format!("{name}-{version}"));
    assert!(
        extracted_package.join("Cargo.toml").is_file(),
        "extracted {name} archive should contain Cargo.toml"
    );
    PackagedArchive {
        name,
        root: extracted_package,
    }
}

fn package_patch_names(name: &str) -> &'static [&'static str] {
    match name {
        "pyo3_bindgen_engine" => &[],
        "pyo3_bindgen" => FACADE_PACKAGE_PATCHES,
        "pyo3_bindgen_macros" => MACRO_PACKAGE_PATCHES,
        "pyo3_bindgen_cli" => CLI_PACKAGE_PATCHES,
        other => panic!("unsupported package archive {other}"),
    }
}

fn package_interfaces(root: &Path, manifest: &str, temp: &mut TempDir) -> Vec<PackagedArchive> {
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let archives = INTERFACE_PACKAGES
        .iter()
        .map(|&name| package_and_extract(root, version, temp, name))
        .collect::<Vec<_>>();
    assert_eq!(
        archives.len(),
        INTERFACE_PACKAGES.len(),
        "every public package interface must be extracted"
    );
    archives
}

fn cargo_patch_section(archives: &[PackagedArchive]) -> String {
    use std::fmt::Write as _;

    let mut section = String::from("[patch.crates-io]\n");
    for archive in archives {
        writeln!(
            section,
            "{} = {{ path = {:?} }}",
            archive.name,
            archive.root.to_string_lossy()
        )
        .unwrap();
    }
    section
}

fn append_patch_config(command: &mut Command, name: &str, path: &Path) {
    command.arg("--config").arg(format!(
        "patch.crates-io.{name}.path={:?}",
        path.to_string_lossy().to_string()
    ));
}

fn feature_list(features: &[&str]) -> String {
    features
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn dependency_spec(archive: &PackagedArchive, features: &[&str]) -> String {
    format!(
        "{} = {{ path = {:?}, features = [{}] }}",
        archive.name,
        archive.root.to_string_lossy().to_string(),
        feature_list(features)
    )
}

fn write_consumer(
    temp: &TempDir,
    name: &str,
    dependency: &PackagedArchive,
    dependency_features: &[&str],
    extra_dependencies: &str,
    source: &str,
    archives: &[PackagedArchive],
) {
    fs::create_dir_all(temp.path().join("src")).expect("consumer source directory writable");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\n{}\n{}\n{}",
        dependency_spec(dependency, dependency_features),
        extra_dependencies,
        cargo_patch_section(archives),
    );
    fs::write(temp.path().join("Cargo.toml"), manifest)
        .expect("isolated consumer manifest should be writable");
    fs::write(temp.path().join("src/lib.rs"), source)
        .expect("isolated consumer source should be writable");
}

fn cargo_consumer_check(name: &str, temp: &mut TempDir) -> Output {
    let target = temp.path().join("target");
    let mut lockfile = Command::new(env!("CARGO"));
    lockfile
        .args(["generate-lockfile", "--offline"])
        .current_dir(temp.path())
        .env("CARGO_TARGET_DIR", &target);
    let lockfile = run_or_panic(
        "cargo generate-lockfile",
        &mut lockfile,
        nested_cargo_timeout(CONSUMER_TIMEOUT),
        temp,
    );
    assert_command_succeeds(&format!("{name} consumer lockfile"), lockfile);

    let mut check = Command::new(env!("CARGO"));
    check
        .args([
            "check",
            "--offline",
            "--locked",
            "--all-features",
            "--quiet",
        ])
        .current_dir(temp.path())
        .env("CARGO_TARGET_DIR", target);
    run_or_panic(
        "cargo check",
        &mut check,
        nested_cargo_timeout(CONSUMER_TIMEOUT),
        temp,
    )
}

fn assert_library_consumer(archives: &[PackagedArchive], package: &str, source: &str) {
    let archive = archives
        .iter()
        .find(|archive| archive.name == package)
        .unwrap_or_else(|| panic!("packaged {package} archive must be available"));
    let mut consumer = TempDir::create(&format!("{package}_consumer"));
    let extra_dependencies = if matches!(package, "pyo3_bindgen" | "pyo3_bindgen_macros") {
        "pyo3 = { version = \"=0.30.1\", default-features = false, features = [\"py-clone\", \"num-complex\"] }\n"
    } else {
        ""
    };
    let features = match package {
        "pyo3_bindgen_engine" | "pyo3_bindgen_macros" => ["numpy", "num-complex"].as_slice(),
        "pyo3_bindgen" => ["macros", "numpy", "num-complex"].as_slice(),
        other => panic!("unsupported library consumer {other}"),
    };
    write_consumer(
        &consumer,
        &format!("{package}_archive_consumer"),
        archive,
        features,
        extra_dependencies,
        source,
        archives,
    );
    let output = cargo_consumer_check(&format!("packaged {package} consumer"), &mut consumer);
    assert_command_succeeds(&format!("packaged {package} isolated consumer"), output);
}

fn engine_consumer_source() -> &'static str {
    "
use pyo3_bindgen_engine::{Codegen, Config, SchemaIr};
use pyo3_bindgen_engine::selection::{ReferencedTypes, SelectedArtifact, SelectionOptions};

pub fn public_probe() {
    let _ = Codegen::default();
    let _ = Config::default();
    let _ = SchemaIr { modules: Vec::new() };
    let build = pyo3_bindgen_engine::environment::build_info();
    let _: &pyo3_bindgen_engine::environment::PythonBuildInfo = build.python();
}

pub fn selection_probe(schema: SchemaIr, roots: &[&str]) -> Result<SelectedArtifact, pyo3_bindgen_engine::PyBindgenError> {
    Codegen::default()
        .with_selection(SelectionOptions::new(roots.iter().copied())
            .with_referenced_types(ReferencedTypes::Dynamic))?
        .modules_from_ir(schema)?
        .generate_artifact_with_selection()
}

pub fn delivery_probe(codegen: Codegen) -> Result<pyo3_bindgen_engine::selection::SelectionOutput, pyo3_bindgen_engine::selection::SelectionOutputFailure> {
    codegen.generate_artifact_with_selection_output(
        pyo3_bindgen_engine::selection::SelectionOutputOptions::default()
            .with_analysis(pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default())
            .with_producer(pyo3_bindgen_engine::selection::ProducerAssessment::absent())
    )
}

pub fn comparison_probe(old: &[u8], new: &[u8]) -> Result<pyo3_bindgen_engine::comparison::Comparison, pyo3_bindgen_engine::comparison::ComparisonError> {
    use pyo3_bindgen_engine::comparison::{compare, Manifest, ComparisonOptions};
    let options = ComparisonOptions::default();
    compare(&Manifest::from_slice(old, &options)?, &Manifest::from_slice(new, &options)?, &options)
}
"
}

fn facade_consumer_source() -> &'static str {
    r#"
use pyo3_bindgen::{import_python, Codegen, Config, SchemaIr};
use pyo3_bindgen::publication::{ExitClass, OperationCode, OperationFailure, Request};
use pyo3_bindgen::selection::{SelectedArtifact, SelectionOptions};

import_python!("math");

pub fn public_probe(py: ::pyo3::Python<'_>) -> ::pyo3::PyResult<f64> {
    let _ = Codegen::default();
    let _ = Config::default();
    let _ = SchemaIr { modules: Vec::new() };
    let build: pyo3_bindgen::environment::BuildInfo = pyo3_bindgen::environment::build_info();
    let _ = build.effective_features();
    let outcome = Request::new(None, None, None, false).reject(
        OperationFailure::new(OperationCode::InvalidArguments, "consumer probe")
    );
    assert_eq!(outcome.exit_class(), ExitClass::Failure);
    math::pi(py)
}

pub fn selection_probe(schema: SchemaIr, roots: &[&str]) -> Result<SelectedArtifact, pyo3_bindgen::PyBindgenError> {
    Codegen::default()
        .with_selection(SelectionOptions::new(roots.iter().copied()))?
        .modules_from_ir(schema)?
        .generate_artifact_with_selection_detailed()
        .map_err(|failure| failure.into_parts().0)
}

pub fn delivery_probe(output: &pyo3_bindgen::selection::SelectionOutput, root: &std::path::Path) {
    let request = Request::new(None, Some(root.join("bindings.rs")), None, true)
        .with_semantic_manifest(root.join("semantic.json"))
        .with_analysis(root.join("analysis.json"));
    if let Ok(mut session) = request.start() {
        let _ = session.check_output(output, true);
        let outcome = session.finish();
        let _ = outcome.semantic_delivery();
        let _ = outcome.analysis_delivery();
        let _ = outcome.into_legacy_outcome();
    }
}

pub fn comparison_probe(bytes: &[u8]) -> Result<pyo3_bindgen::TextArtifact, pyo3_bindgen::comparison::ComparisonError> {
    use pyo3_bindgen::comparison::{compare, Manifest, ComparisonOptions, FailurePolicy};
    let options = ComparisonOptions::default();
    let manifest = Manifest::from_slice(bytes, &options)?;
    compare(&manifest, &manifest, &options)?.json(FailurePolicy::Any)
}
"#
}

fn macro_consumer_source(fixture: &str) -> String {
    fixture.replace(
        "use pyo3_bindgen::import_python;",
        "use pyo3_bindgen_macros::import_python;",
    )
}

fn assert_packaged_macro_contract(archives: &[PackagedArchive]) {
    let macro_archive = archives
        .iter()
        .find(|archive| archive.name == "pyo3_bindgen_macros")
        .expect("packaged macro archive must be available");
    let extra_dependencies = "pyo3 = { version = \"=0.30.1\", default-features = false, features = [\"py-clone\", \"num-complex\"] }\n";
    let mut pass = TempDir::create("packaged_macro_pass");
    write_consumer(
        &pass,
        "packaged_macro_pass_consumer",
        macro_archive,
        &["numpy", "num-complex"],
        extra_dependencies,
        &macro_consumer_source(MACRO_PASS_SOURCE),
        archives,
    );
    let pass_output = cargo_consumer_check("packaged macro pass consumer", &mut pass);
    assert_command_succeeds("packaged macro pass consumer", pass_output);

    let mut compile_fail = TempDir::create("packaged_macro_compile_fail");
    write_consumer(
        &compile_fail,
        "packaged_macro_compile_fail_consumer",
        macro_archive,
        &["numpy", "num-complex"],
        extra_dependencies,
        &macro_consumer_source(MACRO_COMPILE_FAIL_SOURCE),
        archives,
    );
    let fail_output =
        cargo_consumer_check("packaged macro compile-fail consumer", &mut compile_fail);
    assert!(
        !fail_output.status.success(),
        "packaged macro compile-fail consumer should fail\n{}",
        diagnostics(&fail_output)
    );
    assert!(
        diagnostics(&fail_output).contains("expected string literal"),
        "packaged macro compile-fail diagnostic changed:\n{}",
        diagnostics(&fail_output)
    );
}

fn cli_executable_name() -> &'static str {
    if cfg!(windows) {
        "pyo3_bindgen.exe"
    } else {
        "pyo3_bindgen"
    }
}

fn assert_packaged_cli_contract(root: &mut TempDir, archives: &[PackagedArchive]) {
    let cli_archive = archives
        .iter()
        .find(|archive| archive.name == "pyo3_bindgen_cli")
        .expect("packaged CLI archive must be available");

    let build_target = root.path().join("packaged-cli-target");
    let manifest = cli_archive.root.join("Cargo.toml");
    let mut lockfile = Command::new(env!("CARGO"));
    lockfile
        .args(["generate-lockfile", "--offline", "--manifest-path"])
        .arg(&manifest)
        .current_dir(root.path())
        .env("CARGO_TARGET_DIR", &build_target);
    for archive in archives {
        append_patch_config(&mut lockfile, archive.name, &archive.root);
    }
    let lockfile = run_or_panic(
        "packaged CLI lockfile generation",
        &mut lockfile,
        nested_cargo_timeout(CONSUMER_TIMEOUT),
        root,
    );
    assert_command_succeeds("packaged CLI lockfile", lockfile);

    let mut build = Command::new(env!("CARGO"));
    build
        .args([
            "build",
            "--offline",
            "--locked",
            "--all-features",
            "--quiet",
            "--manifest-path",
        ])
        .arg(&manifest)
        .arg("--bin")
        .arg("pyo3_bindgen")
        .current_dir(root.path())
        .env("CARGO_TARGET_DIR", &build_target);
    for archive in archives {
        append_patch_config(&mut build, archive.name, &archive.root);
    }
    let build = run_or_panic(
        "packaged CLI build",
        &mut build,
        nested_cargo_timeout(CONSUMER_TIMEOUT),
        root,
    );
    assert_command_succeeds("packaged CLI build", build);

    let executable = build_target.join("debug").join(cli_executable_name());
    assert!(
        executable.is_file(),
        "packaged CLI build should create {}",
        executable.display()
    );
    let mut help = Command::new(&executable);
    help.arg("--help").current_dir(root.path());
    let help = run_or_panic("packaged CLI --help", &mut help, CLI_PROCESS_TIMEOUT, root);
    let help_text = String::from_utf8_lossy(&help.stdout).into_owned();
    assert_command_succeeds("packaged CLI --help", help);
    assert!(help_text.contains("Usage: pyo3_bindgen"));
    let actual_long_flags = help_text
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .flat_map(|line| line.split_whitespace())
        .map(|token| token.trim_end_matches(','))
        .filter(|token| token.starts_with("--"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        actual_long_flags,
        CLI_LONG_FLAGS.iter().copied().collect(),
        "packaged CLI help must expose the complete public long-flag contract"
    );

    let mut version = Command::new(&executable);
    version.arg("--version").current_dir(root.path());
    let version = run_or_panic(
        "packaged CLI --version",
        &mut version,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    let version_text = String::from_utf8_lossy(&version.stdout).into_owned();
    assert_command_succeeds("packaged CLI --version", version);
    assert!(
        version_text.contains(env!("CARGO_PKG_VERSION")),
        "packaged CLI --version should print the package version: {version_text}"
    );

    let mut doctor = Command::new(&executable);
    doctor
        .args(["doctor", "--json"])
        .current_dir(root.path())
        .env("PYTHONHOME", root.path().join("unavailable-python-home"));
    let doctor = run_or_panic(
        "packaged CLI doctor",
        &mut doctor,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    let snapshot: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_command_succeeds("packaged CLI doctor", doctor);
    assert_eq!(snapshot["kind"], "pyo3_bindgen.doctor");
    assert_eq!(
        snapshot["build"]["generator_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(snapshot["build"]["pyo3_version"], "0.30.1");
    assert!(
        snapshot["build"]["rustc_version"]
            .as_str()
            .unwrap()
            .starts_with("rustc ")
    );
    assert_eq!(snapshot["linked_runtime"]["initialized"], false);
    assert_eq!(snapshot["inspection"]["status"], "not_requested");

    let mut capture_help = Command::new(&executable);
    capture_help
        .args(["capture", "--help"])
        .current_dir(root.path());
    let capture_help = run_or_panic(
        "packaged capture help",
        &mut capture_help,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    let capture_help_text = String::from_utf8_lossy(&capture_help.stdout).into_owned();
    assert_command_succeeds("packaged capture help", capture_help);
    assert!(capture_help_text.contains("Usage: pyo3_bindgen capture"));
    assert!(capture_help_text.contains("--allow-partial"));
    assert!(capture_help_text.contains("--max-capture-bytes"));
    fs::write(
        root.path().join("packaged_capture.py"),
        "def answer(value: int = 4) -> int:\n    return value + 1\n\ndef omit() -> int:\n    return 99\n",
    )
    .unwrap();
    let mut capture = Command::new(&executable);
    capture
        .args([
            "capture",
            "-m",
            "packaged_capture",
            "--allow-partial",
            "--no-traverse-submodules",
        ])
        .current_dir(root.path())
        .env("PYTHONPATH", root.path())
        .env_remove("PYTHONHOME");
    let capture = run_or_panic("packaged capture", &mut capture, CLI_PROCESS_TIMEOUT, root);
    let captured: serde_json::Value = serde_json::from_slice(&capture.stdout).unwrap();
    let capture_path = root.path().join("capture.json");
    fs::write(&capture_path, &capture.stdout).unwrap();
    assert_command_succeeds("packaged capture", capture);
    assert!(
        captured["extensions"]["pyo3_bindgen.capture"].is_object(),
        "packaged capture should include the capture manifest"
    );
    assert_eq!(
        captured["schema"]["modules"][0]["functions"][0]["name"],
        "packaged_capture.answer"
    );
    let mut replay = Command::new(&executable);
    replay
        .arg("--ir")
        .arg(&capture_path)
        .arg("--call-builders")
        .current_dir(root.path())
        .env("PYTHONHOME", root.path().join("unavailable-python-home"));
    let replay = run_or_panic(
        "packaged capture replay",
        &mut replay,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    assert!(String::from_utf8_lossy(&replay.stdout).contains("answer_builder"));
    assert_command_succeeds("packaged capture replay", replay);

    let mut selected = Command::new(&executable);
    selected
        .arg("--ir")
        .arg(&capture_path)
        .args([
            "--root",
            "packaged_capture.answer",
            "--referenced-types",
            "dynamic",
            "--call-builders",
        ])
        .current_dir(root.path())
        .env("PYTHONHOME", root.path().join("unavailable-python-home"));
    let selected = run_or_panic(
        "packaged selected replay",
        &mut selected,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    let selected_text = String::from_utf8_lossy(&selected.stdout);
    assert!(selected_text.contains("pub fn answer"));
    assert!(selected_text.contains("answer_builder"));
    assert!(!selected_text.contains("pub fn omit"));
    assert_command_succeeds("packaged selected replay", selected);

    let ir = root.path().join("minimal_ir.json");
    fs::write(&ir, include_str!("fixtures/minimal_ir.json").as_bytes())
        .expect("packaged CLI IR fixture should be writable");

    #[cfg(unix)]
    {
        let semantic = root.path().join("semantic.json");
        let analysis = root.path().join("selected-analysis.json");
        let mut delivery = Command::new(&executable);
        delivery
            .arg("--ir")
            .arg(&capture_path)
            .args(["--root", "packaged_capture.answer", "--semantic-manifest"])
            .arg(&semantic)
            .arg("--analysis")
            .arg(&analysis)
            .current_dir(root.path())
            .env("PYTHONHOME", root.path().join("unavailable-python-home"));
        let delivered = run_or_panic(
            "packaged semantic delivery",
            &mut delivery,
            CLI_PROCESS_TIMEOUT,
            root,
        );
        assert_command_succeeds("packaged semantic delivery", delivered);
        let mut compare = Command::new(&executable);
        compare
            .arg("compare")
            .arg(&semantic)
            .arg(&semantic)
            .args(["--format", "json", "--fail-on", "any"])
            .current_dir(root.path())
            .env("PYTHONHOME", root.path().join("unavailable-python-home"));
        let compared = run_or_panic(
            "packaged semantic comparison",
            &mut compare,
            CLI_PROCESS_TIMEOUT,
            root,
        );
        let document: serde_json::Value = serde_json::from_slice(&compared.stdout).unwrap();
        // Older Python profiles cannot observe overload metadata. A successful
        // partial capture remains incomplete even when compared with itself.
        let capture_complete =
            captured["extensions"]["pyo3_bindgen.capture"]["assessment"]["complete"]
                .as_bool()
                .expect("capture must report its assessment");
        if capture_complete {
            assert_eq!(document["changes"], serde_json::json!([]));
            assert_command_succeeds("packaged captured semantic comparison", compared);
        } else {
            assert_eq!(compared.status.code(), Some(2), "{compared:?}");
            assert_eq!(document["status"], "invalid");
            assert_eq!(document["code"], "comparison_incomplete");
        }

        // Independently authored IR supplies a complete observed graph on every
        // interpreter profile; do not discard a capture's partial assessment.
        let mut delivery = Command::new(&executable);
        delivery
            .arg("--ir")
            .arg(&ir)
            .args(["--root", "mymod.greet", "--semantic-manifest"])
            .arg(&semantic)
            .current_dir(root.path())
            .env("PYTHONHOME", root.path().join("unavailable-python-home"));
        let delivered = run_or_panic(
            "packaged independent IR semantic delivery",
            &mut delivery,
            CLI_PROCESS_TIMEOUT,
            root,
        );
        assert_command_succeeds("packaged independent IR semantic delivery", delivered);
        let compared = run_or_panic(
            "packaged independent IR semantic comparison",
            &mut compare,
            CLI_PROCESS_TIMEOUT,
            root,
        );
        let document: serde_json::Value = serde_json::from_slice(&compared.stdout).unwrap();
        assert_eq!(document["changes"], serde_json::json!([]));
        assert_command_succeeds("packaged semantic comparison", compared);
    }

    let output_path = root.path().join("generated.rs");
    let report_path = root.path().join("generation-report.json");
    let mut generate = Command::new(&executable);
    generate
        .args(["--ir"])
        .arg(&ir)
        .args(["--output"])
        .arg(&output_path)
        .args(["--report"])
        .arg(&report_path)
        .current_dir(root.path());
    let generate = run_or_panic(
        "packaged CLI external-IR generation",
        &mut generate,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    assert_command_succeeds("packaged CLI external-IR generation", generate);
    assert!(
        fs::metadata(&output_path)
            .expect("packaged CLI should publish generated output")
            .len()
            > 0
    );
    assert!(
        fs::metadata(&report_path).is_ok(),
        "packaged CLI should publish a generation report"
    );

    let expected_bytes = fs::read(&output_path).unwrap();
    fs::File::options()
        .write(true)
        .open(&output_path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(946_684_800)))
        .unwrap();
    let before = fs::metadata(&output_path).unwrap();
    let conditional_report = root.path().join("conditional-report.json");
    let mut conditional = Command::new(&executable);
    conditional
        .arg("--ir")
        .arg(&ir)
        .arg("--output")
        .arg(&output_path)
        .arg("--write-if-changed")
        .arg("--report")
        .arg(&conditional_report)
        .current_dir(root.path());
    let conditional = run_or_panic(
        "packaged CLI unchanged output",
        &mut conditional,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    assert_command_succeeds("packaged CLI unchanged output", conditional);
    let after = fs::metadata(&output_path).unwrap();
    assert_eq!(fs::read(&output_path).unwrap(), expected_bytes);
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
    }
    assert!(conditional_report.is_file());

    let check_report_path = root.path().join("check-report.json");
    let mut check = Command::new(&executable);
    check
        .args(["--ir"])
        .arg(&ir)
        .args(["--output"])
        .arg(&output_path)
        .arg("--check")
        .args(["--report"])
        .arg(&check_report_path)
        .current_dir(root.path());
    let check = run_or_panic(
        "packaged CLI external-IR check",
        &mut check,
        CLI_PROCESS_TIMEOUT,
        root,
    );
    assert_command_succeeds("packaged CLI external-IR check", check);
}

fn assert_packaged_engine_test(
    manifest: &Path,
    target_dir: &Path,
    name: &str,
    expected_test_name: &str,
    test_args: &[&str],
    working_directory: &mut TempDir,
) {
    let mut command = Command::new(env!("CARGO"));
    command
        .arg("test")
        .arg("--manifest-path")
        .arg(manifest)
        .args(["--all-features", "--locked"])
        .args(test_args)
        .env("CARGO_TARGET_DIR", target_dir);
    let output = run_or_panic(
        name,
        &mut command,
        nested_cargo_timeout(CARGO_TIMEOUT),
        working_directory,
    );
    if output.status.success() {
        assert_libtest_execution(name, &output, expected_test_name);
    } else {
        assert_command_succeeds(name, output);
    }
}

#[test]
fn publishable_archives_contain_canonical_licenses_and_portable_readme() {
    // `cargo package` verifies the CLI from an isolated single-crate workspace.
    // Avoid recursively packaging from that extracted archive; this regression
    // belongs to the source workspace release gate.
    let Some((root, _manifest)) = source_workspace() else {
        return;
    };

    let canonical_mit =
        fs::read(root.join("LICENSE-MIT")).expect("workspace MIT license should be readable");
    let canonical_apache =
        fs::read(root.join("LICENSE-APACHE")).expect("workspace Apache license should be readable");
    let readme =
        fs::read_to_string(root.join("README.md")).expect("workspace README should be readable");
    let mut command_logs = TempDir::create("package_list_command_logs");

    for package in PACKAGES {
        let package_dir = root.join("crates").join(package);
        assert_eq!(
            fs::read(package_dir.join("LICENSE-MIT"))
                .expect("package MIT license should be readable"),
            canonical_mit,
            "{package} must ship the canonical MIT license"
        );
        assert_eq!(
            fs::read(package_dir.join("LICENSE-APACHE"))
                .expect("package Apache license should be readable"),
            canonical_apache,
            "{package} must ship the canonical Apache license"
        );

        let mut command = Command::new(env!("CARGO"));
        command
            .args([
                "package",
                "--list",
                "--locked",
                "--allow-dirty",
                "-p",
                package,
            ])
            .current_dir(&root);
        let output = run_or_panic(
            "cargo package --list",
            &mut command,
            nested_cargo_timeout(CARGO_TIMEOUT),
            &mut command_logs,
        );
        assert!(
            output.status.success(),
            "cargo package --list failed for {package}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let files =
            String::from_utf8(output.stdout).expect("cargo package --list output should be UTF-8");
        for required in ["LICENSE-MIT", "LICENSE-APACHE", "README.md"] {
            assert!(
                files.lines().any(|file| file == required),
                "{package} archive is missing {required}:\n{files}"
            );
        }
        if *package == "pyo3_bindgen_engine" {
            for fixture in [
                "compile_sweep_consumer",
                "num_complex_consumer",
                "numpy_consumer",
            ] {
                for template in ["Cargo.toml.fixture", "Cargo.lock.fixture"] {
                    let required = format!("tests/fixtures/{fixture}/{template}");
                    assert!(
                        files.lines().any(|file| file == required.as_str()),
                        "{package} archive is missing {required}:\n{files}"
                    );
                }
            }
        }
    }

    // crates.io renders this README outside the packaged archive, so license
    // links must resolve independently of both archive-relative paths and a
    // release tag that may not exist yet.
    assert!(readme.contains("[MIT](https://opensource.org/license/mit/)"));
    assert!(readme.contains("[Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0)"));
    assert!(!readme.contains("](LICENSE-MIT)"));
    assert!(!readme.contains("](LICENSE-APACHE)"));
    assert!(!readme.contains("](./crates/pyo3_bindgen_engine/"));
}

#[test]
fn packaged_engine_feature_consumers_are_self_contained() {
    let Some((root, manifest)) = source_workspace() else {
        return;
    };
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let mut temp = TempDir::create("packaged_engine_test");
    let package_target = temp.path().join("package-target");

    let mut package_command = Command::new(env!("CARGO"));
    package_command
        .args([
            "package",
            "--locked",
            "--allow-dirty",
            "--no-verify",
            "-p",
            "pyo3_bindgen_engine",
            "--target-dir",
        ])
        .arg(&package_target)
        .current_dir(&root);
    let package = run_or_panic(
        "cargo package for extracted engine test",
        &mut package_command,
        nested_cargo_timeout(CARGO_TIMEOUT),
        &mut temp,
    );
    assert_command_succeeds("cargo package for extracted engine test", package);

    let archive = package_target
        .join("package")
        .join(format!("pyo3_bindgen_engine-{version}.crate"));
    let extracted_root = temp.path().join("extracted");
    fs::create_dir_all(&extracted_root).expect("archive extraction directory should exist");
    let mut extract_command = Command::new("tar");
    extract_command
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&extracted_root);
    let extract = run_or_panic(
        "extract packaged engine",
        &mut extract_command,
        CARGO_TIMEOUT,
        &mut temp,
    );
    assert_command_succeeds("extract packaged engine", extract);

    let extracted_package = extracted_root.join(format!("pyo3_bindgen_engine-{version}"));
    let extracted_manifest = extracted_package.join("Cargo.toml");
    let extracted_lock = extracted_package.join("Cargo.lock");
    if !extracted_lock.exists() {
        // Older Cargo versions may omit a lockfile in library crate archives. Seed
        // the standalone graph from the checked-in workspace lock, then let the
        // same Cargo prune unrelated workspace packages before the locked test. The standalone
        // package has no workspace resolver metadata, so this preparatory pass necessarily
        // rewrites the seed. Restrict it to the actual host target; otherwise Cargo loads unused
        // target-only manifests that may require a newer Cargo than the MSRV.
        fs::copy(root.join("Cargo.lock"), &extracted_lock)
            .expect("workspace lockfile should seed legacy Cargo package tests");
        let target = host_target(&mut temp);
        let mut prepare_lock = Command::new(env!("CARGO"));
        prepare_lock
            .args(["metadata", "--manifest-path"])
            .arg(&extracted_manifest)
            .args([
                "--format-version",
                "1",
                "--all-features",
                "--filter-platform",
            ])
            .arg(target)
            .env("CARGO_TARGET_DIR", temp.path().join("metadata-target"));
        let prepare_lock = run_or_panic(
            "prepare standalone engine lockfile",
            &mut prepare_lock,
            nested_cargo_timeout(CARGO_TIMEOUT),
            &mut temp,
        );
        assert_command_succeeds("prepare standalone engine lockfile", prepare_lock);
    }
    let test_target = temp.path().join("test-target");
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine build metadata test",
        "build_script_resolves_manifest_directory_at_execution_time",
        &["--test", "build_metadata"],
        &mut temp,
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine report provenance test",
        "bindgen_report_tracks_modules_outputs_and_warnings",
        &[
            "--test",
            "bindgen",
            "bindgen_report_tracks_modules_outputs_and_warnings",
            "--",
            "--exact",
        ],
        &mut temp,
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine feature test",
        "exact_import_alias_type_references_compile_for_consumers",
        &["--test", "feature_bindings"],
        &mut temp,
    );
}

#[test]
fn packaged_public_interfaces_are_exercised_without_recursive_packaging() {
    let Some((root, manifest)) = source_workspace() else {
        eprintln!("SKIP packaged public interfaces: workspace root is unavailable");
        return;
    };
    let mut archive_temp = TempDir::create("public_interface_archives");
    let archives = package_interfaces(&root, &manifest, &mut archive_temp);

    // These consumers are separate workspaces and depend only on extracted archive roots.
    // No cargo package/test command is ever run from an extracted archive, so this test cannot
    // recursively package itself through the archived test sources.
    assert_library_consumer(&archives, "pyo3_bindgen_engine", engine_consumer_source());
    assert_library_consumer(&archives, "pyo3_bindgen", facade_consumer_source());
    assert_packaged_macro_contract(&archives);
    assert_packaged_cli_contract(&mut archive_temp, &archives);
}
