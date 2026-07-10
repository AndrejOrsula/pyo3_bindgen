use crate::Result;
use pyo3::prelude::*;

pub fn with_suppressed_python_output<T>(
    py: pyo3::Python,
    suppress_stdout: bool,
    suppress_stderr: bool,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    // If neither stdout nor stderr is suppressed, there's no need to do anything
    if !suppress_stdout && !suppress_stderr {
        return f();
    }

    let sys = py.import(pyo3::intern!(py, "sys"))?;
    let stdout_ident = pyo3::intern!(py, "stdout");
    let stderr_ident = pyo3::intern!(py, "stderr");

    // Prepare the dummy object that silently discards all output
    let supressed_output = py.eval(pyo3::ffi::c_str!(r"lambda: type('SupressedOutput', (), {'write': lambda self, x: None, 'flush': lambda self: None})"), None, None)?;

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
        guard.sys.setattr(stdout_ident, &supressed_output)?;
        guard.stdout = Some((stdout_ident, original));
    }
    if suppress_stderr {
        let original = guard.sys.getattr(stderr_ident)?;
        guard.sys.setattr(stderr_ident, &supressed_output)?;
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
