//! Test-only adapter for the engine-owned lock-owner counter, which keeps CLI test
//! directories unique within one test process.

#[cfg(test)]
pub(crate) use pyo3_bindgen::LOCK_OWNER_COUNTER;
