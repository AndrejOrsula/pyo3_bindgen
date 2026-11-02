//! CLI argument parsing and process dispatch for the doctor command.

use super::document;
use crate::ExitClass;
use clap::error::ErrorKind;
use clap::{Parser, ValueEnum};
use std::ffi::OsString;
use std::io::Write;

#[derive(Debug, Parser)]
#[command(
    name = "pyo3_bindgen doctor",
    version,
    about = "Inspect build and linked Python facts; optionally start trusted Python for inspection"
)]
pub(super) struct DoctorArgs {
    /// Write a JSON diagnostic document.
    #[arg(long)]
    pub(super) json: bool,
    /// Require an effective generator feature; repeat for multiple requirements
    #[arg(long = "require-feature", value_enum)]
    pub(super) required_features: Vec<RequiredFeature>,
    /// Start trusted Python in a separate probe and inspect its resolved runtime paths
    #[arg(long)]
    pub(super) initialize: bool,
    /// Import a trusted module in the probe; implies initialization (repeat up to 32 times)
    #[arg(long = "module-name", value_parser = module_name)]
    pub(super) modules: Vec<String>,
    /// Optional probe deadline in seconds (1–300)
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=300))]
    pub(super) timeout_seconds: u64,
    // Private same-executable transport, intentionally absent from public help.
    #[arg(long = "__probe", hide = true)]
    pub(super) probe: bool,
}

fn module_name(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 4096 {
        return Err("a module name must contain 1–4096 UTF-8 bytes".to_owned());
    }
    Ok(value.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum RequiredFeature {
    Numpy,
    NumComplex,
}

impl RequiredFeature {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Numpy => "numpy",
            Self::NumComplex => "num-complex",
        }
    }
}

/// Process-only doctor dispatch; generation argument types remain unchanged.
#[doc(hidden)]
pub fn run_doctor<I, T>(args: I) -> ExitClass
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match parse_arguments(args) {
        Ok(args) => args,
        Err(class) => return class,
    };
    if args.probe {
        return super::probe::run_child(&args.modules);
    }
    let span = tracing::info_span!(
        "pyo3_bindgen.cli.doctor",
        initialization_requested = args.initialize || !args.modules.is_empty(),
        requested_modules = args.modules.len()
    );
    let _entered = span.enter();
    let document = document::inspect(&args);
    let errors = document
        .diagnostics
        .iter()
        .filter(|item| item.severity == "error")
        .count();
    let warnings = document.diagnostics.len() - errors;
    let Some(output) = render_document(&args, &document) else {
        completed(ExitClass::Failure, warnings, errors + 1);
        return ExitClass::Failure;
    };
    for diagnostic in &document.diagnostics {
        eprintln!(
            "{}[{}]: {} {}",
            diagnostic.severity.to_ascii_uppercase(),
            diagnostic.code,
            crate::escape_diagnostic(&diagnostic.message),
            diagnostic.guidance
        );
    }
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
    {
        eprintln!(
            "ERROR[doctor_output_failed]: {}",
            crate::escape_diagnostic(&error.to_string())
        );
        completed(ExitClass::PartialPublication, warnings, errors + 1);
        return ExitClass::PartialPublication;
    }
    let class = if errors == 0 {
        ExitClass::Success
    } else {
        ExitClass::Failure
    };
    completed(class, warnings, errors);
    class
}

/// Parses the doctor's arguments, or returns the exit class after printing help, the
/// version, or the rejection.
fn parse_arguments<I, T>(args: I) -> Result<DoctorArgs, ExitClass>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match DoctorArgs::try_parse_from(args) {
        Ok(args) => args,
        Err(error) => {
            let display = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if display {
                let _ = error.print();
            } else {
                eprintln!("ERROR[invalid_arguments]: doctor arguments were rejected");
                eprint!("{}", crate::render_argument_error(&error));
            }
            return Err(if display {
                ExitClass::Success
            } else {
                ExitClass::Usage
            });
        }
    };
    if args.modules.len() > 32 {
        eprintln!("ERROR[invalid_arguments]: doctor accepts at most 32 module names");
        return Err(ExitClass::Usage);
    }
    Ok(args)
}

/// Renders the report for stdout, ending in a newline, or prints why it could not.
fn render_document(args: &DoctorArgs, document: &document::DoctorDocument) -> Option<String> {
    let mut output = if args.json {
        // This document contains only supported scalar/sequence/struct values.
        match serde_json::to_string_pretty(document) {
            Ok(value) => value,
            Err(error) => {
                eprintln!(
                    "ERROR[doctor_serialization_failed]: {}",
                    crate::escape_diagnostic(&error.to_string())
                );
                return None;
            }
        }
    } else {
        document::human(document)
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Some(output)
}

fn completed(class: ExitClass, warnings: usize, errors: usize) {
    tracing::info!(
        exit_class = class.code(),
        warnings,
        errors,
        "doctor completed"
    );
}
