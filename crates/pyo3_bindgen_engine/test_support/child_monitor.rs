//! Bounded ownership of a test's child process: kill, reap within a deadline, then hand a
//! slow wait to a hard reaper so a live `Child` never reaches `Drop` or is forgotten.
#![allow(dead_code)]

use std::io::{self, Write};
use std::process::{Child, ExitStatus};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const REAP_TIMEOUT: Duration = Duration::from_secs(3);

/// What cleanup observed: the reaped status and any kill or reap errors.
#[derive(Default)]
pub struct ChildCleanup {
    pub status: Option<ExitStatus>,
    pub kill_error: Option<String>,
    pub reap_error: Option<String>,
}

/// Records a child-cleanup error, joining repeats with `; `.
pub fn record_child_error(slot: &mut Option<String>, error: impl Into<String>) {
    let error: String = error.into();
    if let Some(existing) = slot {
        existing.push_str("; ");
        existing.push_str(&error);
    } else {
        *slot = Some(error);
    }
}

/// Owns a spawned child until it is reaped or handed to the hard reaper.
pub struct ChildMonitor {
    child: Option<Child>,
}

impl ChildMonitor {
    pub fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child ownership was already released",
            )),
        }
    }

    pub fn release_reaped(&mut self) {
        let _ = self.child.take();
    }

    pub fn force_kill_and_reap(&mut self) -> ChildCleanup {
        let mut cleanup = ChildCleanup::default();
        if self.child.is_none() {
            record_child_error(
                &mut cleanup.reap_error,
                "child ownership was already released before cleanup",
            );
            return cleanup;
        }

        if let Some(error) = self.child.as_mut().and_then(|child| child.kill().err()) {
            record_child_error(&mut cleanup.kill_error, error.to_string());
        }

        let reap_deadline = Instant::now() + REAP_TIMEOUT;
        cleanup.status = loop {
            let wait_result = if let Some(child) = self.child.as_mut() {
                child.try_wait()
            } else {
                record_child_error(
                    &mut cleanup.reap_error,
                    "child ownership disappeared during cleanup",
                );
                break None;
            };

            match wait_result {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < reap_deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    record_child_error(
                        &mut cleanup.reap_error,
                        format!(
                            "child was not reaped within {} seconds after kill",
                            REAP_TIMEOUT.as_secs()
                        ),
                    );
                    break None;
                }
                Err(error) => {
                    record_child_error(
                        &mut cleanup.reap_error,
                        format!("child status check failed while reaping: {error}"),
                    );
                    if let Some(kill_error) =
                        self.child.as_mut().and_then(|child| child.kill().err())
                    {
                        record_child_error(&mut cleanup.kill_error, kill_error.to_string());
                    }
                    if Instant::now() < reap_deadline {
                        thread::sleep(Duration::from_millis(10));
                    } else {
                        record_child_error(
                            &mut cleanup.reap_error,
                            format!(
                                "child was not reaped within {} seconds after kill",
                                REAP_TIMEOUT.as_secs()
                            ),
                        );
                        break None;
                    }
                }
            }
        };

        if cleanup.status.is_some() {
            let _ = self.child.take();
        } else if let Some(mut child) = self.child.take() {
            // Transfer ownership to a hard reaper. The monitor remains bounded,
            // while a slow OS wait cannot make a live Child reach Drop or be forgotten.
            let (sender, receiver) = mpsc::sync_channel(1);
            let reaper = thread::spawn(move || {
                let result = child.wait().map_err(|error| error.to_string());
                let _ = sender.send(result);
            });
            match receiver.recv_timeout(REAP_TIMEOUT) {
                Ok(Ok(status)) => {
                    cleanup.status = Some(status);
                    let _ = reaper.join();
                }
                Ok(Err(error)) => {
                    record_child_error(
                        &mut cleanup.reap_error,
                        format!("child hard wait failed after kill: {error}"),
                    );
                    let _ = reaper.join();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    record_child_error(
                        &mut cleanup.reap_error,
                        format!(
                            "child hard reaper did not finish within {} seconds",
                            REAP_TIMEOUT.as_secs()
                        ),
                    );
                    drop(reaper);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    record_child_error(&mut cleanup.reap_error, "child hard reaper disconnected");
                    let _ = reaper.join();
                }
            }
        }
        cleanup
    }
}

impl Drop for ChildMonitor {
    fn drop(&mut self) {
        if self.child.is_none() {
            return;
        }

        let cleanup = self.force_kill_and_reap();
        if cleanup.status.is_none() || cleanup.kill_error.is_some() || cleanup.reap_error.is_some()
        {
            let _ = writeln!(
                io::stderr(),
                "child cleanup during unwinding: status={:?}; kill_error={:?}; reap_error={:?}",
                cleanup.status,
                cleanup.kill_error,
                cleanup.reap_error
            );
        }
    }
}
