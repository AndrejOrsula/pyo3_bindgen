//! Use build-script-generated bindings for Python's `os`, `posixpath`, and `sys` modules.
//!
//! Python equivalent:
//!
//! ```py
//! import os
//! import posixpath
//! import sys
//!
//! python_exe_path = sys.executable
//! current_dir = os.getcwd()
//! relpath_to_python_exe = posixpath.relpath(python_exe_path, current_dir)
//!
//! print(f"Relative path to Python executable: '{relpath_to_python_exe}'")
//! ```

use pyo3::{PyResult, Python};

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

fn main() -> PyResult<()> {
    Python::attach(|py| {
        let python_exe_path = sys::executable(py)?;
        let current_dir = os::getcwd(py)?;
        let relpath_to_python_exe = posixpath::relpath(py, python_exe_path, current_dir)?;

        println!("Relative path to Python executable: '{relpath_to_python_exe}'");
        Ok(())
    })
}
