//! Bounded comparison of observed semantic APIs, independent of Python execution.
//!
//! This compares declared Rust surfaces and Python calling requirements. It cannot
//! establish equivalent runtime behavior or authenticate producer completeness.

mod diff;
mod engine;
mod reader;
mod types;
mod writer;

pub use engine::compare;
pub use types::{
    Change, Comparison, ComparisonError, ComparisonOptions, FailurePolicy, Impact, MAX_BYTES,
    Manifest,
};
