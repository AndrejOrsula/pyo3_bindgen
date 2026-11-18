//! Exclusive ownership of test scratch directories; existing paths are never reclaimed.
use std::cell::Cell;
use std::ffi::OsStr;
use std::ops::Deref;
#[cfg(unix)]
use std::panic;
#[cfg(unix)]
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, io, process, thread};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

pub struct TempDir {
    path: PathBuf,
    retain_directory: Cell<bool>,
}

impl TempDir {
    // Some test crates call this only on Unix or with optional features enabled.
    #[allow(dead_code)]
    pub fn create(tag: &str) -> Self {
        Self::create_at(
            tag,
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        )
    }

    fn create_at(tag: &str, timestamp: u128) -> Self {
        for attempt in 0..128 {
            let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!(
                "pyo3_bindgen_cli_{tag}_{}_{timestamp}_{sequence}_{attempt}",
                process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        retain_directory: Cell::new(true),
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("cannot allocate {}: {error}", path.display()),
            }
        }
        panic!("cannot allocate exclusive test directory for {tag}");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        self.path()
    }
}
impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}
impl AsRef<OsStr> for TempDir {
    fn as_ref(&self) -> &OsStr {
        self.path().as_os_str()
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        if self.retain_directory.get() {
            let _ = fs::remove_dir_all(&self.path);
        } else {
            eprintln!(
                "retaining uncertain child workspace: {}",
                self.path.display()
            );
        }
    }
}

#[allow(dead_code)]
pub trait SpawnOwned {
    fn spawn_owned<'a>(&mut self, directory: &'a TempDir) -> io::Result<OwnedChild<'a>>;
}

impl SpawnOwned for Command {
    fn spawn_owned<'a>(&mut self, directory: &'a TempDir) -> io::Result<OwnedChild<'a>> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let stdout = directory.join(format!("child-{id}.stdout"));
        let stderr = directory.join(format!("child-{id}.stderr"));
        let output_file = |path: &Path| {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
        };
        let child = self
            .stdout(output_file(&stdout)?)
            .stderr(output_file(&stderr)?)
            .spawn()?;
        Ok(OwnedChild {
            child,
            directory,
            stdout,
            stderr,
            reaped: false,
        })
    }
}

/// File-backed diagnostics avoid pipe backpressure; only the direct child is controlled.
#[allow(dead_code)]
pub struct OwnedChild<'a> {
    child: Child,
    directory: &'a TempDir,
    stdout: PathBuf,
    stderr: PathBuf,
    reaped: bool,
}

#[allow(dead_code)]
impl OwnedChild<'_> {
    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    fn wait_until(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "test child deadline exceeded",
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait_until(Duration::from_secs(30))
    }

    pub fn wait_with_output(mut self) -> io::Result<Output> {
        let status = self.wait()?;
        let read = |path: &Path| {
            use std::io::Read;
            let mut bytes = Vec::new();
            fs::File::open(path)?
                .take(128 * 1024)
                .read_to_end(&mut bytes)?;
            Ok::<_, io::Error>(bytes)
        };
        Ok(Output {
            status,
            stdout: read(&self.stdout)?,
            stderr: read(&self.stderr)?,
        })
    }
}

impl Drop for OwnedChild<'_> {
    fn drop(&mut self) {
        if !self.reaped {
            // A failure/timeout may leave descendants: retain their working directory.
            self.directory.retain_directory.set(false);
            let _ = self.child.kill();
            if let Err(error) = self.wait_until(Duration::from_secs(5)) {
                eprintln!("could not reap test child {}: {error}", self.child.id());
            }
        }
    }
}

#[test]
fn identical_clock_samples_have_independent_directory_ownership() {
    let first = TempDir::create_at("same_clock", 0);
    let second = TempDir::create_at("same_clock", 0);
    assert_ne!(first.path(), second.path());
    let marker = second.join("marker");
    fs::write(&marker, b"owned by second").expect("second directory marker should be writable");
    drop(first);
    assert_eq!(
        fs::read(marker).expect("second directory marker should be readable"),
        b"owned by second"
    );
}

#[cfg(unix)]
#[test]
fn bounded_child_cleanup_reaps_on_timeout_and_panic() {
    const ROLE: &str = "PYO3_BINDGEN_OWNED_CHILD_ROLE";
    const MARKER: &str = "PYO3_BINDGEN_OWNED_CHILD_MARKER";
    if env::var(ROLE).as_deref() == Ok("cleanup-child") {
        fs::write(
            env::var_os(MARKER).expect("child marker path should be supplied"),
            b"started",
        )
        .expect("child marker file should be writable");
        thread::sleep(Duration::from_secs(60));
        panic!("child outlived cleanup deadline");
    }
    for panic_parent in [false, true] {
        let directory = TempDir::create("child_cleanup");
        let marker = directory.join("started");
        let mut command =
            Command::new(env::current_exe().expect("test executable path should be available"));
        command
            .args([
                "--exact",
                "owned_temp::bounded_child_cleanup_reaps_on_timeout_and_panic",
                "--nocapture",
            ])
            .env(ROLE, "cleanup-child")
            .env(MARKER, &marker);
        let mut child = command
            .spawn_owned(&directory)
            .expect("child cleanup subprocess should start");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            marker.exists(),
            "exact child must start before cleanup is tested"
        );
        let pid = i32::try_from(child.child.id()).expect("child process ID should fit in i32");
        if panic_parent {
            let result = panic::catch_unwind(AssertUnwindSafe(move || {
                let _child = child;
                panic!("injected parent failure");
            }));
            assert!(result.is_err());
        } else {
            assert_eq!(
                child
                    .wait_until(Duration::from_millis(25))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::TimedOut
            );
            drop(child);
        }
        let mut status = 0;
        // The direct child must already be reaped, not merely signalled.
        // SAFETY: `pid` is the direct child's ID from the still-owned `Child`; `status` is a
        // valid writable integer. The child was reaped by `OwnedChild::drop` before this check.
        assert_eq!(
            unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(
            !directory.retain_directory.get(),
            "uncertain workspace must be retained"
        );
        assert!(marker.exists());
        // This exact fixture never spawns descendants and its child was proved reaped.
        directory.retain_directory.set(true);
    }
}
