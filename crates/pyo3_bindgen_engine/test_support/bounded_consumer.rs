#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::fmt::{Display, Formatter};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fmt, io, process, thread};

/// Names the environment variable that replaces [`DEFAULT_CARGO_COMMAND_TIMEOUT`] with a whole
/// number of seconds from 1 to [`MAX_CARGO_COMMAND_TIMEOUT_SECS`].
pub const CARGO_COMMAND_TIMEOUT_ENV: &str = "PYO3_BINDGEN_CONSUMER_TIMEOUT_SECS";
/// Bounds one generated-consumer Cargo command. The bound catches a hung child; it does not
/// measure build performance.
pub const DEFAULT_CARGO_COMMAND_TIMEOUT: Duration = Duration::from_secs(900);
/// Caps the override at one day, which keeps every deadline computation in range.
pub const MAX_CARGO_COMMAND_TIMEOUT_SECS: u64 = 86_400;
const DIRECT_CHILD_REAP_TIMEOUT: Duration = Duration::from_secs(30);
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_DIAGNOSTIC_BYTES: usize = 128 * 1024;
const TIMEOUT_CHILD_ROLE_ENV: &str = "PYO3_BINDGEN_BOUNDED_CONSUMER_TIMEOUT_CHILD";
const TIMEOUT_CHILD_ROLE: &str = "pyo3-bindgen-bounded-consumer-timeout-child-v1";
const TIMEOUT_CHILD_MARKER_ENV: &str = "PYO3_BINDGEN_BOUNDED_CONSUMER_START_MARKER";
const TIMEOUT_CHILD_START_MARKER: &[u8] = b"pyo3-bindgen-bounded-consumer-child-started-v1\n";
const TIMEOUT_CHILD_SLEEP: Duration = Duration::from_secs(60);
const TIMEOUT_CHILD_DEADLINE: Duration = Duration::from_secs(5);
const TIMEOUT_DESCENDANT_PID_ENV: &str = "PYO3_BINDGEN_BOUNDED_CONSUMER_DESCENDANT_PID";
#[cfg(unix)]
const DESCENDANT_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);
static NEXT_LOG_FILE: AtomicU64 = AtomicU64::new(0);

/// Returns the bound for one generated-consumer Cargo command: the default, or the override in
/// [`CARGO_COMMAND_TIMEOUT_ENV`] for a host too loaded to finish a cold `PyO3` build in time.
pub fn cargo_command_timeout() -> Duration {
    cargo_command_timeout_from(env::var_os(CARGO_COMMAND_TIMEOUT_ENV).as_deref())
}

/// Parses an override value; a malformed or out-of-range value fails the test instead of
/// falling back to the default.
pub fn cargo_command_timeout_from(value: Option<&OsStr>) -> Duration {
    let Some(value) = value else {
        return DEFAULT_CARGO_COMMAND_TIMEOUT;
    };
    match value.to_str().map(str::parse::<u64>) {
        Some(Ok(seconds)) if (1..=MAX_CARGO_COMMAND_TIMEOUT_SECS).contains(&seconds) => {
            Duration::from_secs(seconds)
        }
        _ => panic!(
            "{CARGO_COMMAND_TIMEOUT_ENV} must be a whole number of seconds from 1 to \
             {MAX_CARGO_COMMAND_TIMEOUT_SECS}, got {value:?}"
        ),
    }
}

#[allow(dead_code)]
pub enum ConsumerManifest<'a> {
    Fixture(&'a str),
    Inline(&'a str),
}

/// A directory allocated by this test task with an atomic create operation.
///
/// On timeout or uncertain status the runner kills the child's process group (Unix) or the
/// direct child (elsewhere), and retains this directory and its file-backed reports: a process
/// outside the group, such as a shared sccache server's compiler, may still be writing.
pub struct OwnedTempDir {
    path: PathBuf,
    cleanup_on_drop: bool,
    retained: bool,
}

impl OwnedTempDir {
    pub fn allocate(tag: &str) -> io::Result<Self> {
        let tag = sanitize_component(tag);
        let process_id = process::id();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();

        for attempt in 0..128_u32 {
            let sequence = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "pyo3_bindgen_bounded_consumer_{tag}_{process_id}_{timestamp}_{sequence}_{attempt}"
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        cleanup_on_drop: true,
                        retained: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("could not allocate an exclusive consumer directory for `{tag}`"),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn retain(&mut self) {
        self.cleanup_on_drop = false;
        self.retained = true;
    }

    pub fn cleanup_now(&mut self) -> io::Result<()> {
        match fs::remove_dir_all(&self.path) {
            Ok(()) => {
                self.cleanup_on_drop = false;
                self.retained = false;
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.cleanup_on_drop = false;
                self.retained = false;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Run one direct child with file-backed stdout/stderr and a finite deadline.
    ///
    /// The caller controls the command's current directory and environment, including any
    /// `CARGO_TARGET_DIR`. The directory's target is never inferred or removed by this method;
    /// only this exact owned directory is cleaned on an ordinary drop.
    pub fn run(
        &mut self,
        command: &mut Command,
        timeout: Duration,
    ) -> Result<BoundedCommandOutput, Box<BoundedCommandError>> {
        let log_id = NEXT_LOG_FILE.fetch_add(1, Ordering::Relaxed);
        let stdout_path = self.path.join(format!("bounded-command-{log_id}.stdout"));
        let stderr_path = self.path.join(format!("bounded-command-{log_id}.stderr"));
        let label = format!(
            "bounded command `{}`",
            command.get_program().to_string_lossy()
        );
        run_bounded_command(label, command, timeout, self, &stdout_path, &stderr_path)
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        if self.cleanup_on_drop {
            if let Err(error) = fs::remove_dir_all(&self.path) {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!(
                        "failed to remove owned consumer directory {}: {error}",
                        self.path.display()
                    );
                }
            }
        } else if self.retained {
            eprintln!(
                "retaining owned consumer directory after uncertain child termination: {}",
                self.path.display()
            );
        }
    }
}

fn sanitize_component(value: &str) -> String {
    let component: String = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    if component.is_empty() {
        "consumer".to_owned()
    } else {
        component
    }
}

#[derive(Debug)]
pub struct BoundedCommandOutput {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub stdout_path: PathBuf,
    pub stderr_path: PathBuf,
}

#[derive(Debug)]
enum BoundedCommandErrorKind {
    OutputFile {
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
pub struct BoundedCommandError {
    label: String,
    kind: BoundedCommandErrorKind,
    stdout: String,
    stderr: String,
    stdout_path: PathBuf,
    stderr_path: PathBuf,
    working_directory: PathBuf,
    retained_working_directory: bool,
}

impl BoundedCommandError {
    pub fn is_timeout(&self) -> bool {
        matches!(&self.kind, BoundedCommandErrorKind::Timeout { .. })
    }

    pub fn termination_succeeded(&self) -> bool {
        match &self.kind {
            BoundedCommandErrorKind::StatusCheck { kill, reap, .. }
            | BoundedCommandErrorKind::Timeout { kill, reap, .. } => kill.is_ok() && reap.is_ok(),
            BoundedCommandErrorKind::OutputFile { .. } | BoundedCommandErrorKind::Spawn { .. } => {
                false
            }
        }
    }

    pub fn retained_working_directory(&self) -> bool {
        self.retained_working_directory
    }

    pub fn stdout(&self) -> &str {
        &self.stdout
    }

    pub fn stderr(&self) -> &str {
        &self.stderr
    }

    pub fn stdout_path(&self) -> &Path {
        &self.stdout_path
    }

    pub fn stderr_path(&self) -> &Path {
        &self.stderr_path
    }

    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }
}

impl Display for BoundedCommandError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: ", self.label)?;
        match &self.kind {
            BoundedCommandErrorKind::OutputFile {
                stream,
                path,
                source,
            } => write!(
                formatter,
                "could not open {stream} report {}: {source}",
                path.display()
            )?,
            BoundedCommandErrorKind::Spawn { source } => {
                write!(formatter, "could not spawn direct child: {source}")?;
            }
            BoundedCommandErrorKind::StatusCheck { source, kill, reap } => {
                write!(formatter, "could not read direct child status: {source}; ")?;
                write_termination_results(formatter, kill, reap)?;
            }
            BoundedCommandErrorKind::Timeout {
                timeout,
                kill,
                reap,
            } => {
                write!(formatter, "timed out after {timeout:?}; ")?;
                write_termination_results(formatter, kill, reap)?;
            }
        }

        write!(
            formatter,
            "; stdout report: {}; stderr report: {}",
            self.stdout_path.display(),
            self.stderr_path.display()
        )?;
        if self.retained_working_directory {
            write!(
                formatter,
                "; working directory retained at {}",
                self.working_directory.display()
            )?;
        }
        Ok(())
    }
}

fn write_termination_results(
    formatter: &mut Formatter<'_>,
    kill: &io::Result<()>,
    reap: &io::Result<ExitStatus>,
) -> fmt::Result {
    match kill {
        Ok(()) => write!(formatter, "{OWNED_PROCESSES} kill succeeded; ")?,
        Err(error) => write!(formatter, "{OWNED_PROCESSES} kill failed: {error}; ")?,
    }
    match reap {
        Ok(status) => write!(
            formatter,
            "direct child reap succeeded with status {status}"
        ),
        Err(error) => write!(formatter, "direct child reap failed: {error}"),
    }
}

fn read_report(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::io::Read as _;

    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return format!("<could not read {}: {error}>", path.display()),
    };
    let mut bytes = Vec::with_capacity(MAX_DIAGNOSTIC_BYTES + 1);
    if let Err(error) = file
        .take((MAX_DIAGNOSTIC_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
    {
        return format!("<could not read {}: {error}>", path.display());
    }
    let truncated = bytes.len() > MAX_DIAGNOSTIC_BYTES;
    if truncated {
        bytes.truncate(MAX_DIAGNOSTIC_BYTES);
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        write!(
            &mut text,
            "\n[diagnostic truncated to {MAX_DIAGNOSTIC_BYTES} bytes; full log: {}]",
            path.display()
        )
        .expect("writing into a String cannot fail");
    }
    text
}

fn make_error(
    label: String,
    kind: BoundedCommandErrorKind,
    stdout_path: &Path,
    stderr_path: &Path,
    working_directory: &OwnedTempDir,
    retained_working_directory: bool,
) -> BoundedCommandError {
    BoundedCommandError {
        label,
        kind,
        stdout: read_report(stdout_path),
        stderr: read_report(stderr_path),
        stdout_path: stdout_path.to_owned(),
        stderr_path: stderr_path.to_owned(),
        working_directory: working_directory.path().to_owned(),
        retained_working_directory,
    }
}

/// What a timeout kills: on Unix the process group the child leads, so Cargo's descendants die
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

/// Kill the owned processes and reap the direct child. A failed kill is followed by a
/// non-blocking reap check; a direct child that does not exit after a successful kill is also
/// reported as uncertain.
fn terminate_owned_processes(mut child: Child) -> (io::Result<()>, io::Result<ExitStatus>) {
    let kill = kill_owned_processes(&mut child);
    let reap = if kill.is_err() {
        match child.try_wait() {
            Ok(Some(status)) => Ok(status),
            Ok(None) => Err(io::Error::other(
                "direct child remained running after kill failed",
            )),
            Err(error) => Err(error),
        }
    } else {
        let deadline = Instant::now() + DIRECT_CHILD_REAP_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(CHILD_POLL_INTERVAL);
                }
                Ok(None) => {
                    break Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("direct child did not reap within {DIRECT_CHILD_REAP_TIMEOUT:?}"),
                    ));
                }
                Err(error) => break Err(error),
            }
        }
    };
    (kill, reap)
}

/// Run one command with file-backed stdout/stderr and a finite deadline.
///
/// On timeout or status error the child's process group is killed (Unix) and the direct child
/// reaped; elsewhere only the direct child is killed. Processes that leave the group are not
/// owned, and the group does not receive the terminal's interrupt.
fn run_bounded_command(
    label: String,
    command: &mut Command,
    timeout: Duration,
    working_directory: &mut OwnedTempDir,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Result<BoundedCommandOutput, Box<BoundedCommandError>> {
    let stdout = File::create(stdout_path).map_err(|source| {
        Box::new(make_error(
            label.clone(),
            BoundedCommandErrorKind::OutputFile {
                stream: "stdout",
                path: stdout_path.to_owned(),
                source,
            },
            stdout_path,
            stderr_path,
            working_directory,
            false,
        ))
    })?;
    let stderr = File::create(stderr_path).map_err(|source| {
        Box::new(make_error(
            label.clone(),
            BoundedCommandErrorKind::OutputFile {
                stream: "stderr",
                path: stderr_path.to_owned(),
                source,
            },
            stdout_path,
            stderr_path,
            working_directory,
            false,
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
            Box::new(make_error(
                label.clone(),
                BoundedCommandErrorKind::Spawn { source },
                stdout_path,
                stderr_path,
                working_directory,
                false,
            ))
        })?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(BoundedCommandOutput {
                    status,
                    stdout: read_report(stdout_path),
                    stderr: read_report(stderr_path),
                    stdout_path: stdout_path.to_owned(),
                    stderr_path: stderr_path.to_owned(),
                });
            }
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(CHILD_POLL_INTERVAL);
            }
            Ok(None) => {
                working_directory.retain();
                let (kill, reap) = terminate_owned_processes(child);
                return Err(Box::new(make_error(
                    label,
                    BoundedCommandErrorKind::Timeout {
                        timeout,
                        kill,
                        reap,
                    },
                    stdout_path,
                    stderr_path,
                    working_directory,
                    true,
                )));
            }
            Err(source) => {
                working_directory.retain();
                let (kill, reap) = terminate_owned_processes(child);
                return Err(Box::new(make_error(
                    label,
                    BoundedCommandErrorKind::StatusCheck { source, kill, reap },
                    stdout_path,
                    stderr_path,
                    working_directory,
                    true,
                )));
            }
        }
    }
}

fn write_manifest(crate_dir: &Path, manifest: ConsumerManifest<'_>) -> io::Result<()> {
    match manifest {
        ConsumerManifest::Inline(contents) => fs::write(crate_dir.join("Cargo.toml"), contents),
        ConsumerManifest::Fixture(fixture) => {
            let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(fixture);
            for (template, output) in [
                ("Cargo.toml.fixture", "Cargo.toml"),
                ("Cargo.lock.fixture", "Cargo.lock"),
            ] {
                fs::copy(fixture_dir.join(template), crate_dir.join(output))?;
            }
            Ok(())
        }
    }
}

/// Write a generated consumer crate and run its `cargo check` with a private target directory.
pub fn assert_consumer_compiles(
    source: &str,
    tag: &str,
    manifest: ConsumerManifest<'_>,
    cargo_args: &[&str],
) {
    assert_consumer_libraries_compile(source, None, tag, manifest, cargo_args);
}

/// Write the library sources and check the targets selected by `cargo_args`.
pub fn assert_consumer_libraries_compile(
    source: &str,
    second_source: Option<&str>,
    tag: &str,
    manifest: ConsumerManifest<'_>,
    cargo_args: &[&str],
) {
    let mut working_directory = OwnedTempDir::allocate(tag).unwrap_or_else(|error| {
        panic!("failed to allocate consumer directory for `{tag}`: {error}")
    });
    let crate_dir = working_directory.path().to_owned();
    fs::create_dir(crate_dir.join("src")).unwrap_or_else(|error| {
        panic!(
            "failed to create consumer source directory {}: {error}",
            crate_dir.display()
        )
    });
    write_manifest(&crate_dir, manifest).unwrap_or_else(|error| {
        panic!(
            "failed to write consumer manifest in {}: {error}",
            crate_dir.display()
        )
    });
    fs::write(crate_dir.join("src/lib.rs"), source).unwrap_or_else(|error| {
        panic!(
            "failed to write generated consumer source in {}: {error}",
            crate_dir.display()
        )
    });

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .arg("check")
        .args(cargo_args)
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", crate_dir.join("target"));

    if let Some(second) = second_source {
        use std::io::Write as _;
        fs::write(crate_dir.join("src/second.rs"), second).expect("write second library");
        let mut manifest = OpenOptions::new()
            .append(true)
            .open(crate_dir.join("Cargo.toml"))
            .expect("open consumer manifest");
        writeln!(
            manifest,
            "\n[[example]]\nname = \"second\"\npath = \"src/second.rs\"\ncrate-type = [\"rlib\"]"
        )
        .expect("declare second library");
    }
    let source_report = || {
        let mut report = format!("--- generated lib.rs ---\n{source}");
        if let Some(second) = second_source {
            report.push_str("\n--- generated second.rs ---\n");
            report.push_str(second);
        }
        report
    };

    match working_directory.run(&mut command, cargo_command_timeout()) {
        Ok(output) => assert!(
            output.status.success(),
            "generated consumer failed to compile\nstatus: {}\nstdout log: {}\nstderr log: {}\nstdout:\n{}\nstderr:\n{}\n\n{}",
            output.status,
            output.stdout_path.display(),
            output.stderr_path.display(),
            output.stdout,
            output.stderr,
            source_report(),
        ),
        Err(error) => panic!(
            "bounded generated consumer check failed: {error}\nworking directory: {}\nstdout:\n{}\nstderr:\n{}\n\n{}",
            error.working_directory().display(),
            error.stdout(),
            error.stderr(),
            source_report(),
        ),
    }
}

fn run_timeout_child() -> ! {
    use std::io::Write as _;

    let role = env::var_os(TIMEOUT_CHILD_ROLE_ENV)
        .expect("timeout child role is required for the exact child invocation");
    assert_eq!(
        role,
        OsString::from(TIMEOUT_CHILD_ROLE),
        "timeout child role must be exact"
    );
    let marker_path = PathBuf::from(
        env::var_os(TIMEOUT_CHILD_MARKER_ENV).expect("timeout child start-marker path is required"),
    );
    // A Cargo build owns descendants (rustc, linkers, build scripts). This stand-in descendant
    // must die with the child; its PID is recorded before the start marker.
    #[cfg(unix)]
    {
        let pid_path = PathBuf::from(
            env::var_os(TIMEOUT_DESCENDANT_PID_ENV)
                .expect("timeout child descendant PID path is required"),
        );
        #[expect(
            clippy::zombie_processes,
            reason = "the descendant must outlive this child until the runner kills both"
        )]
        let descendant = Command::new("sleep")
            .arg(TIMEOUT_CHILD_SLEEP.as_secs().to_string())
            .stdin(Stdio::null())
            .spawn()
            .expect("timeout child descendant must spawn");
        fs::write(&pid_path, descendant.id().to_string())
            .expect("timeout child descendant PID write failed");
    }
    let mut marker = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)
        .unwrap_or_else(|error| {
            panic!(
                "failed to create exact timeout child start marker {}: {error}",
                marker_path.display()
            )
        });
    marker
        .write_all(TIMEOUT_CHILD_START_MARKER)
        .expect("timeout child start marker write failed");
    marker
        .sync_all()
        .expect("timeout child start marker sync failed");
    drop(marker);
    eprintln!("bounded consumer timeout child started");
    thread::sleep(TIMEOUT_CHILD_SLEEP);
    panic!("bounded consumer timeout child escaped its deadline");
}

/// Prove the bounded runner selects an exact test-binary child, observes its start marker, and
/// reports a timeout that kills the child's descendants (Unix) and retains diagnostics.
pub fn assert_timeout_regression(test_name: &str) {
    if env::var_os(TIMEOUT_CHILD_ROLE_ENV).is_some() {
        run_timeout_child();
    }

    let mut working_directory = OwnedTempDir::allocate("timeout")
        .expect("timeout regression workdir must be allocated exclusively");
    let crate_dir = working_directory.path().to_owned();
    let marker_path = crate_dir.join("timeout-child.started");
    let descendant_pid_path = crate_dir.join("timeout-child.descendant-pid");
    assert!(
        !marker_path.exists(),
        "timeout child marker must start absent"
    );

    let current_exe = env::current_exe().expect("test executable must resolve");
    let mut command = Command::new(current_exe);
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(TIMEOUT_CHILD_ROLE_ENV, TIMEOUT_CHILD_ROLE)
        .env(TIMEOUT_CHILD_MARKER_ENV, &marker_path)
        .env(TIMEOUT_DESCENDANT_PID_ENV, &descendant_pid_path);

    let error = match working_directory.run(&mut command, TIMEOUT_CHILD_DEADLINE) {
        Ok(output) => panic!(
            "exact timeout child exited before its deadline with status {}\nstdout log: {}\nstderr log: {}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.stdout_path.display(),
            output.stderr_path.display(),
            output.stdout,
            output.stderr,
        ),
        Err(error) => error,
    };

    assert!(
        error.is_timeout(),
        "exact child must hit the timeout: {error}"
    );
    assert!(
        error.termination_succeeded(),
        "owned-process kill and direct-child reap must succeed: {error}"
    );
    assert!(
        error.retained_working_directory(),
        "timeout must retain the workdir and file-backed reports: {error}"
    );
    assert_eq!(
        error.working_directory(),
        working_directory.path(),
        "timeout error must retain the owned workdir path"
    );
    assert_eq!(
        fs::read(&marker_path).expect("exact timeout child start marker must exist"),
        TIMEOUT_CHILD_START_MARKER,
        "the marker proves the exact child branch executed"
    );
    #[cfg(unix)]
    assert_descendant_exits(&descendant_pid_path);
    assert!(
        working_directory.path().is_dir(),
        "timed-out child workdir must remain available for diagnostics"
    );
    assert!(
        error.stdout_path().is_file(),
        "timed-out child stdout log must be retained"
    );
    assert!(
        error.stderr_path().is_file(),
        "timed-out child stderr log must be retained"
    );

    // The child was reaped and, on Unix, its descendant is gone, so nothing writes here now.
    working_directory
        .cleanup_now()
        .expect("owned timeout regression directory must clean up after termination");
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
