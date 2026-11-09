//! CLI tool for automatic generation of Rust FFI bindings to Python modules.

#![warn(clippy::panic, clippy::unreachable)]

mod analysis_outcome;
mod analysis_run;
mod args;
mod capture;
mod compare;
mod diagnostic;
mod doctor;
mod generation;
mod input;
mod locking;
mod name_plan;
mod observability;
mod outcome;
mod reports;
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../pyo3_bindgen_engine/tests/schema_support/mod.rs"]
mod schema_support;
#[cfg(feature = "stubs")]
mod stub;

pub use analysis_outcome::{CliOperationCode, CliOperationFailure, CliOutcome, CliRunFailure};
pub use args::{Args, CliArgs};
#[doc(hidden)]
pub use capture::run_capture;
pub use compare::run_compare;
#[doc(hidden)]
pub use doctor::run_doctor;
#[doc(hidden)]
pub use name_plan::{run_name_plan, run_name_plan_detailed};
pub use observability::init_observability;

/// Renders a rejected command line as plain text that cannot forge diagnostic lines.
///
/// Clap's report spans several lines and may quote argument values, so each line has its
/// control characters escaped, and a line that would start with `ERROR[` is indented.
#[doc(hidden)]
pub use diagnostic::render_argument_error;

/// Escapes control and bidirectional formatting characters so one diagnostic stays on one
/// line in its written order; other text, including quotes and non-ASCII characters, is
/// kept as written.
#[doc(hidden)]
pub use diagnostic::escape_diagnostic;
/// Prints clap's help or version text and returns the exit class of that output.
#[doc(hidden)]
pub use diagnostic::print_help_or_version;
#[doc(hidden)]
pub use outcome::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, ExitClass, OperationCode,
    OperationFailure, RunFailure, RunOutcome, RunState,
};
#[cfg(feature = "stubs")]
#[doc(hidden)]
pub use stub::run_stub;

/// Runs the CLI with process level defaults.
///
/// # Errors
///
/// Returns an error when argument processing, generation, or output publication fails.
pub use generation::run;

#[doc(hidden)]
pub fn run_cli(args: CliArgs) -> Result<(), String> {
    run_cli_detailed(args).into_legacy_result()
}

#[doc(hidden)]
pub fn run_cli_detailed(args: CliArgs) -> RunOutcome {
    run_cli_outcome(args).into_legacy_outcome()
}

/// Run parsed process arguments, retaining analysis receipts and precision failure codes.
pub fn run_cli_outcome(args: CliArgs) -> CliOutcome {
    let parts = args.into_parts();
    if parts.analysis.enabled() {
        analysis_run::run(
            parts.args,
            parts.max_ir_bytes,
            parts.strict_completeness,
            parts.write_if_changed,
            parts.analysis,
            parts.generation_options,
            parts.selection,
        )
    } else {
        generation::run_with_process_policy(
            parts.args,
            parts.max_ir_bytes,
            parts.strict_completeness,
            parts.write_if_changed,
            parts.generation_options,
            parts.selection,
        )
        .into()
    }
}
