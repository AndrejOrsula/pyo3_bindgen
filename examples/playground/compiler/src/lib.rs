#![no_std]

extern crate pyo3;

use pyo3::Python;

/// Keeps the pinned PyO3 runtime crate in this isolated build's dependency graph.
#[allow(deprecated)]
pub fn python_version(py: Python<'_>) -> &'static str {
    py.version()
}
