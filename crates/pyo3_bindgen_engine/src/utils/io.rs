use crate::Result;
use pyo3::prelude::*;
use std::{
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

/// Upper bound on how long `acquire` waits for a lock held by a *different*
/// thread before giving up. This is a last-resort safety net against a
/// genuine deadlock, not a mechanism for detecting reentrant cycles: legitimate
/// concurrent introspection of independent, realistically large modules on
/// separate threads (e.g. multiple `import_python!` expansions, or a build
/// script parallelizing codegen across target modules) must be able to wait
/// this long without spuriously failing. Same-thread reentrancy never waits
/// at all (see `acquire`), so it is unaffected by this timeout.
const PYTHON_OUTPUT_CROSS_THREAD_TIMEOUT: Duration = Duration::from_secs(300);

static PYTHON_OUTPUT_LOCK: PythonOutputLock = PythonOutputLock {
    state: Mutex::new(PythonOutputLockState {
        owner: None,
        depth: 0,
    }),
    available: Condvar::new(),
};

struct PythonOutputLock {
    state: Mutex<PythonOutputLockState>,
    available: Condvar,
}

struct PythonOutputLockState {
    owner: Option<std::thread::ThreadId>,
    depth: usize,
}

impl PythonOutputLock {
    fn acquire(&self) -> Result<PythonOutputPermit> {
        let owner = std::thread::current().id();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A free lock or same-thread reentrancy proceeds immediately: there is
        // nothing to wait for, and a thread re-entering a lock it already
        // holds could never resolve by waiting anyway. This is the genuine
        // reentrant-cycle fast path and must stay instantaneous.
        if state
            .owner
            .as_ref()
            .is_some_and(|current| current != &owner)
        {
            // Held by a genuinely different thread: ordinary cross-thread
            // contention, not a cycle. Wait generously (bounded only by a
            // last-resort safety-net timeout) rather than failing quickly,
            // since the other thread may simply be making slow-but-legitimate
            // progress on an unrelated, realistically large module.
            let deadline = Instant::now() + PYTHON_OUTPUT_CROSS_THREAD_TIMEOUT;
            while state
                .owner
                .as_ref()
                .is_some_and(|current| current != &owner)
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(crate::PyBindgenError::CodegenError(
                        "Python output coordination is already active on another thread".to_owned(),
                    ));
                }
                (state, _) = self
                    .available
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
        state.owner = Some(owner);
        state.depth += 1;
        Ok(PythonOutputPermit { owner })
    }

    fn release(&self, owner: &std::thread::ThreadId) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        debug_assert_eq!(state.owner.as_ref(), Some(owner));
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.available.notify_one();
        }
    }
}

pub(crate) struct PythonOutputPermit {
    owner: std::thread::ThreadId,
}

impl Drop for PythonOutputPermit {
    fn drop(&mut self) {
        PYTHON_OUTPUT_LOCK.release(&self.owner);
    }
}

/// Acquire the process-wide live-Python coordination lock for stdlib snapshot access.
///
/// Runtime sentinel readers use the same lock as output redirection so snapshot capture,
/// temporary stdlib restoration, and process-global stream replacement cannot overlap on
/// different threads. The lock is reentrant on the current thread.
pub(crate) fn acquire_python_runtime(py: pyo3::Python<'_>) -> PyResult<PythonOutputPermit> {
    py.detach(|| PYTHON_OUTPUT_LOCK.acquire())
        .map_err(|error| pyo3::exceptions::PyRuntimeError::new_err(error.to_string()))
}

pub fn with_suppressed_python_output<T>(
    py: pyo3::Python,
    suppress_stdout: bool,
    suppress_stderr: bool,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    // Every call must participate because an unsuppressed callback would otherwise
    // run while another thread has redirected the process-global streams.
    // Same-thread nesting is reentrant and returns immediately. Calls from a
    // different thread wait for the lock to free up -- bounded only by a
    // generous last-resort timeout, not a short one -- since legitimate
    // concurrent introspection of independent modules can take a while;
    // only a thread re-entering its own held lock is a genuine cycle.
    let _output_permit = py.detach(|| PYTHON_OUTPUT_LOCK.acquire())?;

    if !suppress_stdout && !suppress_stderr {
        return f();
    }

    let sys = py.import(pyo3::intern!(py, "sys"))?;
    let stdout_ident = pyo3::intern!(py, "stdout");
    let stderr_ident = pyo3::intern!(py, "stderr");

    // Prepare the dummy object that silently discards all output
    let suppressed_output = py.eval(
        pyo3::ffi::c_str!(
            r"type('SuppressedOutput', (), {'write': lambda self, x: None, 'flush': lambda self: None})()"
        ),
        None,
        None,
    )?;

    // Record the original streams and suppress the requested output. The guard
    // restores the original streams on drop, so restoration ALWAYS happens
    // regardless of whether `f` returns `Ok`, returns `Err`, or panics.
    let mut guard = StreamRestoreGuard {
        sys,
        stdout: None,
        stderr: None,
    };
    if suppress_stdout {
        let original = guard.sys.getattr(stdout_ident)?;
        guard.sys.setattr(stdout_ident, &suppressed_output)?;
        guard.stdout = Some((stdout_ident, original));
    }
    if suppress_stderr {
        let original = guard.sys.getattr(stderr_ident)?;
        guard.sys.setattr(stderr_ident, &suppressed_output)?;
        guard.stderr = Some((stderr_ident, original));
    }

    // Run the function, then explicitly drop the guard to restore the streams
    // before returning the result.
    let result = f();
    drop(guard);
    result
}

/// RAII guard that restores `sys.stdout`/`sys.stderr` to their original objects
/// when dropped, ensuring Python's streams are never left silenced even if the
/// wrapped function returns an error or panics.
struct StreamRestoreGuard<'py> {
    sys: pyo3::Bound<'py, pyo3::types::PyModule>,
    stdout: Option<(
        &'py pyo3::Bound<'py, pyo3::types::PyString>,
        pyo3::Bound<'py, pyo3::types::PyAny>,
    )>,
    stderr: Option<(
        &'py pyo3::Bound<'py, pyo3::types::PyString>,
        pyo3::Bound<'py, pyo3::types::PyAny>,
    )>,
}

impl Drop for StreamRestoreGuard<'_> {
    fn drop(&mut self) {
        // Restoration is best-effort: `Drop` cannot surface errors, so any
        // failure to restore is silently ignored rather than panicking.
        if let Some((ident, original)) = &self.stdout {
            let _ = self.sys.setattr(*ident, original);
        }
        if let Some((ident, original)) = &self.stderr {
            let _ = self.sys.setattr(*ident, original);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::PyAnyMethods;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc, Mutex,
        },
        time::Duration,
    };

    static PYTHON_OUTPUT_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn embedded_source_execution_honors_stdout_suppression() {
        let _test_guard = PYTHON_OUTPUT_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pyo3::Python::initialize();
        pyo3::Python::attach(|py| {
            // Keep the global ordering invariant used by production callers: never
            // wait for the runtime lock while retaining the interpreter lock, or a
            // current owner that detached before acquiring could be unable to reattach
            // and release it.
            let _permit = py.detach(|| PYTHON_OUTPUT_LOCK.acquire()).unwrap();
            let sys = py.import("sys").unwrap();
            let original_stdout = sys.getattr("stdout").unwrap();

            let suppressed_capture = py.import("io").unwrap().call_method0("StringIO").unwrap();
            sys.setattr("stdout", &suppressed_capture).unwrap();
            crate::Codegen::default()
                .module_from_str(
                    "print('embedded source output')\nvalue = 1",
                    "suppressed_source_output",
                )
                .unwrap();
            let suppressed = suppressed_capture
                .call_method0("getvalue")
                .unwrap()
                .extract::<String>()
                .unwrap();

            let visible_capture = py.import("io").unwrap().call_method0("StringIO").unwrap();
            sys.setattr("stdout", &visible_capture).unwrap();
            crate::Codegen::new(crate::Config {
                suppress_python_stdout: false,
                suppress_python_stderr: false,
                ..crate::Config::default()
            })
            .module_from_str(
                "print('embedded source output')\nvalue = 1",
                "visible_source_output",
            )
            .unwrap();
            let visible = visible_capture
                .call_method0("getvalue")
                .unwrap()
                .extract::<String>()
                .unwrap();

            sys.setattr("stdout", original_stdout).unwrap();
            assert_eq!(suppressed, "");
            assert_eq!(visible, "embedded source output\n");
        });
    }

    #[test]
    fn concurrent_call_on_different_thread_waits_instead_of_failing() {
        // Cross-thread contention on the lock is ordinary concurrent usage
        // (e.g. two independent modules being introspected in parallel), not
        // a reentrant cycle, so a contending call from a different thread
        // must wait for the lock rather than failing quickly.
        let _test_guard = PYTHON_OUTPUT_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pyo3::Python::initialize();

        let (redirected_tx, redirected_rx) = mpsc::channel();
        let (restore_tx, restore_rx) = mpsc::channel();
        let suppressing_thread = std::thread::spawn(move || {
            pyo3::Python::attach(|py| {
                with_suppressed_python_output(py, true, false, || {
                    let stdout_type = py
                        .import("sys")?
                        .getattr("stdout")?
                        .get_type()
                        .name()?
                        .to_string();
                    py.detach(move || {
                        redirected_tx.send(stdout_type).unwrap();
                        restore_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    });
                    Ok(())
                })
                .unwrap();
            });
        });

        assert_eq!(
            redirected_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "SuppressedOutput"
        );

        let ran = Arc::new(AtomicBool::new(false));
        let contender_ran = Arc::clone(&ran);
        let (result_tx, result_rx) = mpsc::channel();
        let contending_thread = std::thread::spawn(move || {
            let result = pyo3::Python::attach(|py| {
                with_suppressed_python_output(py, false, false, || {
                    contender_ran.store(true, Ordering::SeqCst);
                    Ok(())
                })
            });
            result_tx
                .send(result.map_err(|error| error.to_string()))
                .unwrap();
        });

        // While the other thread still holds the lock, the contending call
        // must still be waiting, not have already failed.
        assert!(
            result_rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "contending call on a different thread returned before the lock was released; \
             it should wait, not fail promptly"
        );
        assert!(!ran.load(Ordering::SeqCst));

        // Release the lock and let the previously-waiting contender proceed.
        restore_tx.send(()).unwrap();
        suppressing_thread.join().unwrap();

        let result = result_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("contending call did not complete after the lock was released");
        contending_thread.join().unwrap();

        result.expect("contending call should succeed once the lock becomes free");
        assert!(ran.load(Ordering::SeqCst));
    }
}
