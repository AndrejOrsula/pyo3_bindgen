//! Bounded, execution-free acquisition from Python interface stubs.
//!
//! The producer deliberately accepts only a documented subset of Python syntax. Parsing is
//! delegated to Tree-sitter; this module interprets declaration nodes and never evaluates a
//! source expression or starts a Python interpreter.

mod acquire;
mod attributes;
mod diagnostics;
mod lower;
mod options;
mod syntax;
mod types;

use diagnostics::StubDiagnostics;
pub use options::{StubLimits, StubOptions, StubTargetProfile};
pub use types::{
    StubDiagnostic, StubFailure, StubOutput, StubOverload, StubOverloadParameter,
    StubOverloadSignature, StubSource,
};

/// Acquire explicit `.pyi` modules, lower supported declarations, and retain diagnostics.
///
/// # Errors
///
/// Returns an error if acquisition fails or the requested input exceeds its configured limits.
pub fn produce_stubs(options: StubOptions) -> Result<StubOutput, StubFailure> {
    acquire::produce(options)
}
