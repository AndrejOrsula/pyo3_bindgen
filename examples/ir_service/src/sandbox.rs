use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MAX_STDOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 128 * 1024;
const JOB_TIMEOUT: Duration = Duration::from_secs(10);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const MEMORY_MAX: u64 = 512 * 1024 * 1024;
const SWAP_MAX: u64 = 0;
const TASKS_MAX: u64 = 16;
const TMPFS_BYTES: u64 = 64 * 1024 * 1024;
const WORKER_GUEST_PATH: &str = "/worker";
const PROBE_MAX_BYTES: usize = 4096;

static NEXT_UNIT: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
static LAST_TEST_UNIT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn last_test_unit() -> Option<String> {
    LAST_TEST_UNIT.lock().ok().and_then(|unit| unit.clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackendError {
    Unavailable,
    InputTooLarge,
    TimedOut,
    Cancelled,
    OutputTooLarge,
    Failed,
    CleanupFailed,
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "The isolated worker is unavailable.",
            Self::InputTooLarge => "The worker input exceeds its limit.",
            Self::TimedOut => "The isolated worker exceeded its deadline.",
            Self::Cancelled => "The isolated worker was cancelled.",
            Self::OutputTooLarge => "The isolated worker output exceeds its limit.",
            Self::Failed => "The isolated worker failed.",
            Self::CleanupFailed => "The isolated worker could not be confirmed stopped.",
        })
    }
}

impl std::error::Error for BackendError {}

#[derive(Debug)]
pub(crate) struct WorkerOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeEvidence {
    memory_max: String,
    memory_swap_max: String,
    pids_max: String,
    tmpfs_bytes: u64,
    tmpfs_nosuid: bool,
    tmpfs_nodev: bool,
    tmpfs_noexec: bool,
    cap_eff: String,
    cap_bnd: String,
    network_namespace: bool,
    namespace_creation_denied: bool,
    mount_denied: bool,
    seccomp_filter_installed: bool,
    no_new_privs: bool,
    single_threaded_before_filter: bool,
    root_readonly: bool,
    dev_readonly: bool,
    proc_readonly: bool,
    other_mounts_readonly: bool,
    tmpfs_overflow_denied: bool,
}

#[derive(Debug)]
struct RuntimeFile {
    source: PathBuf,
    guest: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Backend {
    systemd_run: PathBuf,
    systemctl: PathBuf,
    bwrap: PathBuf,
    runtime_files: Vec<RuntimeFile>,
    runtime_dirs: Vec<PathBuf>,
    poisoned: CancellationToken,
}

impl Backend {
    /// Build a curated runtime and prove that this user manager enforces the service limits.
    pub(crate) async fn preflight(worker_path: &Path) -> Result<Self, BackendError> {
        let backend = Self::from_worker(worker_path)?;
        backend.probe().await?;
        Ok(backend)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn for_test_worker(worker_path: &Path) -> Result<Self, BackendError> {
        Self::from_worker(worker_path)
    }

    fn from_worker(worker_path: &Path) -> Result<Self, BackendError> {
        // The standard library has no effective-UID query; root cannot use this
        // user-namespace sandbox.
        // SAFETY: `geteuid` takes no pointers and has no preconditions.
        if !cfg!(target_os = "linux") || unsafe { libc::geteuid() } == 0 {
            return Err(BackendError::Unavailable);
        }

        let worker_path = executable_file(worker_path)?;
        let launcher_path =
            executable_file(&Path::new(env!("CARGO_MANIFEST_DIR")).join("sandbox-worker.sh"))?;
        let systemd_run = executable_file(Path::new("/usr/bin/systemd-run"))?;
        let systemctl = executable_file(Path::new("/usr/bin/systemctl"))?;
        let bwrap = executable_file(Path::new("/usr/bin/bwrap"))?;
        let helper_paths = [
            PathBuf::from("/bin/sh"),
            PathBuf::from("/usr/bin/unshare"),
            PathBuf::from("/usr/bin/mount"),
            PathBuf::from("/usr/sbin/chroot"),
            PathBuf::from("/usr/sbin/capsh"),
        ];
        let helper_paths = helper_paths
            .iter()
            .map(|path| executable_file(path))
            .collect::<Result<Vec<_>, _>>()?;

        let mut files = BTreeMap::<PathBuf, PathBuf>::new();
        let shell = helper_paths
            .first()
            .cloned()
            .ok_or(BackendError::Unavailable)?;
        let staged_files = [
            (worker_path.clone(), PathBuf::from(WORKER_GUEST_PATH)),
            (launcher_path.clone(), PathBuf::from("/sandbox-worker.sh")),
        ]
        .into_iter()
        .chain(helper_paths.iter().map(|path| (path.clone(), path.clone())))
        .chain(std::iter::once((shell, PathBuf::from("/bin/sh"))))
        .chain(runtime_dependencies(
            std::iter::once(&worker_path)
                .chain(std::iter::once(&launcher_path))
                .chain(helper_paths.iter()),
        )?);

        for (source, guest) in staged_files {
            insert_runtime_file(&mut files, source, guest)?;
        }

        let runtime_files: Vec<_> = files
            .into_iter()
            .map(|(guest, source)| RuntimeFile { source, guest })
            .collect();
        let runtime_dirs = runtime_directories(&runtime_files);
        let backend = Self {
            systemd_run,
            systemctl,
            bwrap,
            runtime_files,
            runtime_dirs,
            poisoned: CancellationToken::new(),
        };

        Ok(backend)
    }

    /// Run the fixed worker. Every unsuccessful path stops the exact unit and proves it gone.
    pub(crate) async fn run(
        &self,
        input: Vec<u8>,
        cancellation: CancellationToken,
    ) -> Result<WorkerOutput, BackendError> {
        self.run_mode(input, cancellation, &["--worker"]).await
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) async fn run_test_worker(
        &self,
        input: Vec<u8>,
        cancellation: CancellationToken,
    ) -> Result<WorkerOutput, BackendError> {
        self.run_mode(
            input,
            cancellation,
            &["--exact", "backend_worker_helper", "--nocapture"],
        )
        .await
    }

    async fn run_mode(
        &self,
        input: Vec<u8>,
        cancellation: CancellationToken,
        mode_args: &[&str],
    ) -> Result<WorkerOutput, BackendError> {
        if cancellation.is_cancelled() {
            return Err(BackendError::Cancelled);
        }
        if self.poisoned.is_cancelled() {
            return Err(BackendError::Unavailable);
        }
        if input.len() > crate::limits::MAX_REQUEST_BYTES {
            return Err(BackendError::InputTooLarge);
        }

        let unit = next_unit_name();
        let mut child = self.spawn_unit(&unit, mode_args, None).await?;
        let cgroup = match self.control_group_path(&unit).await {
            Ok(cgroup) => cgroup,
            Err(error) => {
                self.cleanup_or_poison(&unit, None, &mut child).await?;
                return Err(error);
            }
        };
        let Some(stdin) = child.stdin.take() else {
            self.cleanup_or_poison(&unit, cgroup.as_deref(), &mut child)
                .await?;
            return Err(BackendError::Failed);
        };
        let Some(stdout) = child.stdout.take() else {
            self.cleanup_or_poison(&unit, cgroup.as_deref(), &mut child)
                .await?;
            return Err(BackendError::Failed);
        };
        let Some(stderr) = child.stderr.take() else {
            self.cleanup_or_poison(&unit, cgroup.as_deref(), &mut child)
                .await?;
            return Err(BackendError::Failed);
        };

        let writer: JoinHandle<Result<(), BackendError>> = tokio::spawn(async move {
            let mut stdin = stdin;
            stdin
                .write_all(&input)
                .await
                .map_err(|_| BackendError::Failed)?;
            stdin.shutdown().await.map_err(|_| BackendError::Failed)
        });
        let stdout_reader = tokio::spawn(read_bounded(stdout, MAX_STDOUT_BYTES));
        let stderr_reader = tokio::spawn(read_bounded(stderr, MAX_STDERR_BYTES));
        let job = async {
            let (status, _, stdout, stderr) = tokio::try_join!(
                async { child.wait().await.map_err(|_| BackendError::Failed) },
                async { writer.await.map_err(|_| BackendError::Failed)? },
                async { stdout_reader.await.map_err(|_| BackendError::Failed)? },
                async { stderr_reader.await.map_err(|_| BackendError::Failed)? },
            )?;
            Ok::<_, BackendError>((status, stdout, stderr))
        };

        let outcome = tokio::select! {
            biased;
            _ = self.poisoned.cancelled() => Err(BackendError::CleanupFailed),
            _ = cancellation.cancelled() => Err(BackendError::Cancelled),
            result = tokio::time::timeout(JOB_TIMEOUT, job) => match result {
                Ok(result) => result,
                Err(_) => Err(BackendError::TimedOut),
            },
        };

        match outcome {
            Ok((status, stdout, stderr)) if status.success() => {
                if let Err(error) = self
                    .ensure_unit_gone(&unit, cgroup.as_deref(), &mut child)
                    .await
                {
                    self.poisoned.cancel();
                    return Err(error);
                }
                Ok(WorkerOutput { stdout, stderr })
            }
            Ok(_) => {
                if let Err(error) = self
                    .stop_and_reap(&unit, cgroup.as_deref(), &mut child)
                    .await
                {
                    self.poisoned.cancel();
                    return Err(error);
                }
                Err(BackendError::Failed)
            }
            Err(error) => {
                if let Err(cleanup_error) = self
                    .stop_and_reap(&unit, cgroup.as_deref(), &mut child)
                    .await
                {
                    self.poisoned.cancel();
                    return Err(cleanup_error);
                }
                Err(error)
            }
        }
    }

    async fn probe(&self) -> Result<(), BackendError> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|_| BackendError::Unavailable)?;
        let probe_address = listener
            .local_addr()
            .map_err(|_| BackendError::Unavailable)?
            .to_string();
        let unit = next_unit_name();
        let mut child = self
            .spawn_unit(&unit, &["--sandbox-probe"], Some(&probe_address))
            .await?;
        let Some(stdout) = child.stdout.take() else {
            self.stop_and_reap(&unit, None, &mut child).await?;
            return Err(BackendError::Unavailable);
        };
        let Some(stderr) = child.stderr.take() else {
            self.stop_and_reap(&unit, None, &mut child).await?;
            return Err(BackendError::Unavailable);
        };
        let Some(stdin) = child.stdin.take() else {
            self.stop_and_reap(&unit, None, &mut child).await?;
            return Err(BackendError::Unavailable);
        };
        let stderr_reader = tokio::spawn(read_bounded(stderr, MAX_STDERR_BYTES));

        let probe_result = tokio::time::timeout(JOB_TIMEOUT, async {
            let stdout = BufReader::new(stdout);
            let mut evidence_bytes = Vec::with_capacity(PROBE_MAX_BYTES.min(1024));
            let read = stdout
                .take((PROBE_MAX_BYTES + 1) as u64)
                .read_until(b'\n', &mut evidence_bytes)
                .await
                .map_err(|_| BackendError::Unavailable)?;
            if read == 0 || evidence_bytes.len() > PROBE_MAX_BYTES {
                return Err(BackendError::Unavailable);
            }
            let evidence: ProbeEvidence =
                serde_json::from_slice(&evidence_bytes).map_err(|_| BackendError::Unavailable)?;
            verify_probe_evidence(&evidence)?;
            let cgroup = self.verify_unit_limits(&unit).await?;

            drop(stdin);
            let status = child.wait().await.map_err(|_| BackendError::Unavailable)?;
            if !status.success() {
                return Err(BackendError::Unavailable);
            }
            let stderr = stderr_reader
                .await
                .map_err(|_| BackendError::Unavailable)?
                .map_err(|_| BackendError::Unavailable)?;
            if !stderr.is_empty() {
                return Err(BackendError::Unavailable);
            }
            Ok(cgroup)
        })
        .await
        .map_err(|_| BackendError::Unavailable)
        .and_then(|result| result);

        drop(listener);
        match probe_result {
            Ok(cgroup) => {
                self.ensure_unit_gone(&unit, Some(&cgroup), &mut child)
                    .await
            }
            Err(error) => {
                self.stop_and_reap(&unit, None, &mut child).await?;
                Err(error)
            }
        }
    }

    async fn spawn_unit(
        &self,
        unit: &str,
        mode_args: &[&str],
        network_probe_address: Option<&str>,
    ) -> Result<Child, BackendError> {
        #[cfg(test)]
        if mode_args.first() == Some(&"--exact") {
            if let Ok(mut current) = LAST_TEST_UNIT.lock() {
                *current = Some(unit.to_owned());
            }
        }
        let mut command = Command::new(&self.systemd_run);
        command
            .args([
                "--user",
                "--quiet",
                "--unit",
                unit,
                "--collect",
                "--pipe",
                "--wait",
                "--service-type=exec",
                "--property=MemoryMax=536870912",
                "--property=MemorySwapMax=0",
                "--property=TasksMax=16",
                "--property=RuntimeMaxSec=10s",
                "--property=KillMode=control-group",
                "--property=OOMPolicy=kill",
                "--property=UMask=0077",
                "--",
            ])
            .arg(&self.bwrap);
        command
            .args([
                "--unshare-user",
                "--unshare-pid",
                "--unshare-net",
                "--unshare-ipc",
                "--unshare-uts",
                "--die-with-parent",
                "--new-session",
                "--clearenv",
            ])
            .args(["--dir", "/tmp", "--dir", "/sandbox-root"])
            .args(["--dir", "/proc", "--proc", "/proc"])
            .arg("--dir")
            .arg("/dev")
            .args(["--dir", "/sys", "--dir", "/sys/fs"])
            .args([
                "--dir",
                "/sys/fs/cgroup",
                "--ro-bind",
                "/sys/fs/cgroup",
                "/sys/fs/cgroup",
            ])
            .args(["--setenv", "PATH", "/usr/bin:/bin:/usr/sbin:/sbin"]);
        if let Some(address) = network_probe_address {
            command.args(["--setenv", "IR_SERVICE_NETWORK_PROBE_ADDR", address]);
        }
        #[cfg(test)]
        if mode_args.first() == Some(&"--exact") {
            command.args(["--setenv", "IR_BACKEND_TEST_HELPER", "1"]);
        }
        for directory in &self.runtime_dirs {
            command.arg("--dir").arg(directory);
        }
        for file in &self.runtime_files {
            command.arg("--ro-bind").arg(&file.source).arg(&file.guest);
        }
        command
            .arg("--chdir")
            .arg("/")
            .arg("--")
            .arg("/bin/sh")
            .arg("/sandbox-worker.sh")
            .arg(WORKER_GUEST_PATH);
        command
            .args(mode_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.spawn().map_err(|_| BackendError::Unavailable)
    }

    async fn verify_unit_limits(&self, unit: &str) -> Result<PathBuf, BackendError> {
        let expected = [
            ("MemoryMax", "536870912"),
            ("MemorySwapMax", "0"),
            ("TasksMax", "16"),
            ("RuntimeMaxUSec", "10s"),
            ("KillMode", "control-group"),
            ("OOMPolicy", "kill"),
        ];
        for (property, expected_value) in expected {
            let value = self.show_property(unit, property).await?;
            if value.trim() != expected_value {
                return Err(BackendError::Unavailable);
            }
        }

        let control_group = self.show_property(unit, "ControlGroup").await?;
        let relative = control_group.trim().trim_start_matches('/');
        if relative.is_empty() || relative.split('/').any(|part| part == "." || part == "..") {
            return Err(BackendError::Unavailable);
        }
        let cgroup = Path::new("/sys/fs/cgroup").join(relative);
        for (file, expected_value) in [
            ("memory.max", "536870912"),
            ("memory.swap.max", "0"),
            ("pids.max", "16"),
        ] {
            let value = std::fs::read_to_string(cgroup.join(file))
                .map_err(|_| BackendError::Unavailable)?;
            if value.trim() != expected_value {
                return Err(BackendError::Unavailable);
            }
        }
        Ok(cgroup)
    }

    async fn control_group_path(&self, unit: &str) -> Result<Option<PathBuf>, BackendError> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(control_group) = self.show_property(unit, "ControlGroup").await {
                let relative = control_group.trim().trim_start_matches('/');
                if !relative.is_empty()
                    && !relative.split('/').any(|part| part == "." || part == "..")
                {
                    return Ok(Some(Path::new("/sys/fs/cgroup").join(relative)));
                }
                if matches!(self.unit_is_gone(unit).await, Ok(true)) {
                    return Ok(None);
                }
            } else if matches!(self.unit_is_gone(unit).await, Ok(true)) {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Err(BackendError::Unavailable);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn show_property(&self, unit: &str, property: &str) -> Result<String, BackendError> {
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            Command::new(&self.systemctl)
                .args(["--user", "show", "--property", property, "--value", unit])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| BackendError::Unavailable)?
        .map_err(|_| BackendError::Unavailable)?;
        if !output.status.success() || output.stdout.len() > 4096 {
            return Err(BackendError::Unavailable);
        }
        String::from_utf8(output.stdout).map_err(|_| BackendError::Unavailable)
    }

    async fn ensure_unit_gone(
        &self,
        unit: &str,
        cgroup: Option<&Path>,
        child: &mut Child,
    ) -> Result<(), BackendError> {
        if matches!(self.unit_is_gone(unit).await, Ok(true))
            && matches!(cgroup_is_empty(cgroup), Ok(true))
        {
            return Ok(());
        }
        self.stop_and_reap(unit, cgroup, child).await?;
        if matches!(self.unit_is_gone(unit).await, Ok(true))
            && matches!(cgroup_is_empty(cgroup), Ok(true))
        {
            Ok(())
        } else {
            Err(BackendError::CleanupFailed)
        }
    }

    async fn stop_and_reap(
        &self,
        unit: &str,
        cgroup: Option<&Path>,
        child: &mut Child,
    ) -> Result<(), BackendError> {
        let stop = tokio::time::timeout(
            CLEANUP_TIMEOUT,
            Command::new(&self.systemctl)
                .args(["--user", "stop", unit])
                .kill_on_drop(true)
                .output(),
        )
        .await;
        if !matches!(stop, Ok(Ok(ref output)) if output.status.success()) {
            let _ = tokio::time::timeout(
                CLEANUP_TIMEOUT,
                Command::new(&self.systemctl)
                    .args(["--user", "kill", "--kill-whom=all", "--signal=KILL", unit])
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
            let _ = tokio::time::timeout(
                CLEANUP_TIMEOUT,
                Command::new(&self.systemctl)
                    .args(["--user", "stop", unit])
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
        }

        let waited = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
        if matches!(&waited, Err(_) | Ok(Err(_))) {
            let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.kill()).await;
            let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;
        }

        if self.wait_until_gone(unit, cgroup, CLEANUP_TIMEOUT).await {
            return Ok(());
        }

        // Retry with an explicit group kill if stop did not prove that the unit and
        // its descendants have left the cgroup.
        let _ = tokio::time::timeout(
            CLEANUP_TIMEOUT,
            Command::new(&self.systemctl)
                .args(["--user", "kill", "--kill-whom=all", "--signal=KILL", unit])
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let _ = tokio::time::timeout(
            CLEANUP_TIMEOUT,
            Command::new(&self.systemctl)
                .args(["--user", "stop", unit])
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let _ = tokio::time::timeout(CLEANUP_TIMEOUT, child.wait()).await;

        if self.wait_until_gone(unit, cgroup, CLEANUP_TIMEOUT).await {
            return Ok(());
        }
        Err(BackendError::CleanupFailed)
    }

    async fn wait_until_gone(&self, unit: &str, cgroup: Option<&Path>, duration: Duration) -> bool {
        let deadline = Instant::now() + duration;
        loop {
            match self.unit_is_gone(unit).await {
                Ok(true) if matches!(cgroup_is_empty(cgroup), Ok(true)) => return true,
                _ if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                _ => return false,
            }
        }
    }

    async fn cleanup_or_poison(
        &self,
        unit: &str,
        cgroup: Option<&Path>,
        child: &mut Child,
    ) -> Result<(), BackendError> {
        if let Err(error) = self.stop_and_reap(unit, cgroup, child).await {
            self.poisoned.cancel();
            Err(error)
        } else {
            Ok(())
        }
    }

    async fn unit_is_gone(&self, unit: &str) -> Result<bool, BackendError> {
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            Command::new(&self.systemctl)
                .args(["--user", "show", "--property=LoadState", "--value", unit])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| BackendError::CleanupFailed)?
        .map_err(|_| BackendError::CleanupFailed)?;
        if output.status.success() {
            Ok(output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout) == b"not-found")
        } else {
            Err(BackendError::CleanupFailed)
        }
    }
}

fn verify_probe_evidence(evidence: &ProbeEvidence) -> Result<(), BackendError> {
    if evidence.memory_max != MEMORY_MAX.to_string()
        || evidence.memory_swap_max != SWAP_MAX.to_string()
        || evidence.pids_max != TASKS_MAX.to_string()
        || evidence.tmpfs_bytes != TMPFS_BYTES
        || !evidence.tmpfs_nosuid
        || !evidence.tmpfs_nodev
        || !evidence.tmpfs_noexec
        || !is_zero_capability_set(&evidence.cap_eff)
        || !is_zero_capability_set(&evidence.cap_bnd)
        || !evidence.network_namespace
        || !evidence.namespace_creation_denied
        || !evidence.mount_denied
        || !evidence.seccomp_filter_installed
        || !evidence.no_new_privs
        || !evidence.single_threaded_before_filter
        || !evidence.root_readonly
        || !evidence.dev_readonly
        || !evidence.proc_readonly
        || !evidence.other_mounts_readonly
        || !evidence.tmpfs_overflow_denied
    {
        return Err(BackendError::Unavailable);
    }
    Ok(())
}

fn is_zero_capability_set(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 16
        && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        && u64::from_str_radix(value, 16).is_ok_and(|bits| bits == 0)
}

fn cgroup_is_empty(cgroup: Option<&Path>) -> Result<bool, BackendError> {
    let Some(cgroup) = cgroup else {
        return Ok(true);
    };
    match std::fs::metadata(cgroup) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(_) => return Err(BackendError::CleanupFailed),
    }
    let processes = std::fs::read_to_string(cgroup.join("cgroup.procs"))
        .map_err(|_| BackendError::CleanupFailed)?;
    let events = std::fs::read_to_string(cgroup.join("cgroup.events"))
        .map_err(|_| BackendError::CleanupFailed)?;
    let populated = events
        .lines()
        .find_map(|line| line.strip_prefix("populated "))
        .ok_or(BackendError::CleanupFailed)?;
    Ok(processes.trim().is_empty() && populated == "0")
}

fn executable_file(path: &Path) -> Result<PathBuf, BackendError> {
    let canonical = path.canonicalize().map_err(|_| BackendError::Unavailable)?;
    let metadata = std::fs::metadata(&canonical).map_err(|_| BackendError::Unavailable)?;
    if !metadata.is_file() {
        return Err(BackendError::Unavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(BackendError::Unavailable);
        }
    }
    Ok(canonical)
}

fn runtime_dependencies<'a>(
    executables: impl Iterator<Item = &'a PathBuf>,
) -> Result<Vec<(PathBuf, PathBuf)>, BackendError> {
    let mut dependencies = BTreeMap::<PathBuf, PathBuf>::new();
    for executable in executables {
        let output = std::process::Command::new("/usr/bin/ldd")
            .arg(executable)
            .env_clear()
            .env("LC_ALL", "C")
            .output()
            .map_err(|_| BackendError::Unavailable)?;
        let stdout = String::from_utf8(output.stdout).map_err(|_| BackendError::Unavailable)?;
        let stderr = String::from_utf8(output.stderr).map_err(|_| BackendError::Unavailable)?;
        if !output.status.success()
            && !stdout.contains("not a dynamic executable")
            && !stderr.contains("not a dynamic executable")
            && !stdout.contains("statically linked")
            && !stderr.contains("statically linked")
        {
            return Err(BackendError::Unavailable);
        }
        if stdout.contains("not found") || stderr.contains("not found") {
            return Err(BackendError::Unavailable);
        }
        for line in stdout.lines() {
            let words: Vec<_> = line.split_whitespace().collect();
            let path = match words.as_slice() {
                [_, "=>", path, ..] if path.starts_with('/') => Some(*path),
                [path, ..] if path.starts_with('/') => Some(*path),
                _ => None,
            };
            let Some(path) = path else { continue };
            let source = Path::new(path)
                .canonicalize()
                .map_err(|_| BackendError::Unavailable)?;
            if !is_curated_library_path(&source) {
                return Err(BackendError::Unavailable);
            }
            dependencies.insert(PathBuf::from(path), source);
        }
    }
    Ok(dependencies
        .into_iter()
        .map(|(guest, source)| (source, guest))
        .collect())
}

fn is_curated_library_path(path: &Path) -> bool {
    ["/lib", "/lib64", "/usr/lib", "/usr/lib64", "/usr/local/lib"]
        .iter()
        .any(|root| path.starts_with(root))
}

fn insert_runtime_file(
    files: &mut BTreeMap<PathBuf, PathBuf>,
    source: PathBuf,
    guest: PathBuf,
) -> Result<(), BackendError> {
    let source = source
        .canonicalize()
        .map_err(|_| BackendError::Unavailable)?;
    match files.get(&guest) {
        Some(existing) if existing != &source => Err(BackendError::Unavailable),
        Some(_) => Ok(()),
        None => {
            files.insert(guest, source);
            Ok(())
        }
    }
}

fn runtime_directories(files: &[RuntimeFile]) -> Vec<PathBuf> {
    let mut directories = BTreeSet::from([
        PathBuf::from("/bin"),
        PathBuf::from("/dev"),
        PathBuf::from("/proc"),
        PathBuf::from("/sys"),
        PathBuf::from("/sys/fs"),
        PathBuf::from("/sys/fs/cgroup"),
        PathBuf::from("/tmp"),
    ]);
    for file in files {
        let mut parent = file.guest.parent();
        while let Some(path) = parent {
            if path == Path::new("/") {
                break;
            }
            directories.insert(path.to_path_buf());
            parent = path.parent();
        }
    }
    for path in ["/tmp", "/proc", "/dev", "/sys/fs/cgroup"] {
        directories.remove(Path::new(path));
    }
    let mut result: Vec<_> = directories.into_iter().collect();
    result.sort_by_key(|path| (path.components().count(), path.clone()));
    result
}

fn next_unit_name() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_UNIT.fetch_add(1, Ordering::Relaxed);
    format!(
        "pyo3-ir-{}-{timestamp:x}-{sequence:x}.service",
        std::process::id()
    )
}

async fn read_bounded<R>(mut reader: R, limit: usize) -> Result<Vec<u8>, BackendError>
where
    R: AsyncRead + Unpin,
{
    let mut output = Vec::with_capacity(limit.min(64 * 1024));
    let mut buffer = [0_u8; 8192];
    loop {
        let count = reader
            .read(&mut buffer)
            .await
            .map_err(|_| BackendError::Failed)?;
        if count == 0 {
            return Ok(output);
        }
        let remaining = limit.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..count.min(remaining + 1)]);
        if output.len() > limit {
            return Err(BackendError::OutputTooLarge);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendError, ProbeEvidence, verify_probe_evidence};
    use serde_json::{Value, json};

    fn valid_probe_evidence() -> Value {
        json!({
            "memory_max": "536870912",
            "memory_swap_max": "0",
            "pids_max": "16",
            "tmpfs_bytes": 67108864_u64,
            "tmpfs_nosuid": true,
            "tmpfs_nodev": true,
            "tmpfs_noexec": true,
            "cap_eff": "0000000000000000",
            "cap_bnd": "0000000000000000",
            "network_namespace": true,
            "namespace_creation_denied": true,
            "mount_denied": true,
            "seccomp_filter_installed": true,
            "no_new_privs": true,
            "single_threaded_before_filter": true,
            "root_readonly": true,
            "dev_readonly": true,
            "proc_readonly": true,
            "other_mounts_readonly": true,
            "tmpfs_overflow_denied": true
        })
    }

    #[test]
    fn probe_requires_single_threaded_seccomp_install_evidence() {
        let mut missing = valid_probe_evidence();
        missing
            .as_object_mut()
            .expect("probe evidence object")
            .remove("single_threaded_before_filter");
        assert!(serde_json::from_value::<ProbeEvidence>(missing).is_err());

        let mut false_evidence = valid_probe_evidence();
        false_evidence["single_threaded_before_filter"] = Value::Bool(false);
        let parsed: ProbeEvidence = serde_json::from_value(false_evidence).unwrap();
        assert_eq!(
            verify_probe_evidence(&parsed),
            Err(BackendError::Unavailable)
        );

        let parsed: ProbeEvidence = serde_json::from_value(valid_probe_evidence()).unwrap();
        assert_eq!(verify_probe_evidence(&parsed), Ok(()));
    }
}
