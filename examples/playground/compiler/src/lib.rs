#![no_std]

extern crate pyo3;

/// Keeps the pinned PyO3 runtime crate in this isolated build's dependency graph.
#[allow(deprecated)]
pub fn python_version(py: pyo3::Python<'_>) -> &'static str {
    py.version()
}
