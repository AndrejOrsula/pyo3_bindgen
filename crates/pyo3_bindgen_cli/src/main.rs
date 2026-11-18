//! Command-line interface of `pyo3_bindgen`: generates Rust bindings for Python modules and
//! provides the `capture`, `compare`, `doctor`, `name-plan` and `stub` subcommands.

#![warn(clippy::panic, clippy::unreachable)]
use clap::error::ErrorKind;
use clap::{Parser, Subcommand};
use pyo3_bindgen_cli::{CliArgs, ExitClass, OperationCode};
use std::ffi::{OsStr, OsString};
use std::process::ExitCode;
use std::{env, io, iter};

const NAME_PLAN_HELP: &str = concat!(
    "Usage: pyo3_bindgen name-plan [--help | -h]\n\n",
    "Read one JSON request from stdin and write one JSON response to stdout.\n",
    "The request has a python_names array of strings.\n",
    "The response has a variants array.\n",
    "Each variant has python_name and rust_name strings.\n",
    "Example request: {\"python_names\":[\"Example\"]}\n",
    "No Python interpreter is started.\n",
);

// Process command line: the generation options, or one subcommand named by the first
// argument. Each subcommand parses, documents, and reports its own arguments, so this
// parser only routes them. Root options before a subcommand name keep their meaning:
// `--check capture` is rejected as an unexpected argument.
#[derive(Debug, Parser)]
#[command(
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    disable_help_subcommand = true
)]
struct RootCommand {
    #[command(flatten)]
    generation: CliArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

// Subcommands listed in root help; each summary matches the command's own help.
#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Compare observed semantic APIs without executing Python")]
    Compare(Forwarded),
    #[command(about = "Capture trusted Python modules as a portable external-IR envelope")]
    Capture(Forwarded),
    #[command(
        about = "Inspect build and linked Python facts; optionally start trusted Python for inspection"
    )]
    Doctor(Forwarded),
    #[cfg_attr(
        feature = "stubs",
        command(
            about = "Produce external IR from Python interface stubs without importing Python"
        )
    )]
    #[cfg_attr(
        not(feature = "stubs"),
        command(
            about = "Produce external IR from Python interface stubs (requires the `stubs` feature)"
        )
    )]
    Stub(Forwarded),
    #[command(about = "Write the canonical enum-variant name plan for a JSON batch on stdin")]
    NamePlan(Forwarded),
}

// Accepts any arguments after a subcommand name, help and version flags included. The
// subcommand receives the raw process arguments instead of these, because clap consumes a
// leading `--` that the subcommand's own parser must see.
#[derive(Debug, clap::Args)]
#[command(disable_help_flag = true)]
struct Forwarded {
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_parser = clap::value_parser!(OsString)
    )]
    _arguments: Vec<OsString>,
}

/// The subcommand's argument vector: `program`, then every process argument after the
/// subcommand name, which `args_conflicts_with_subcommands` keeps in first position.
fn forwarded(program: &str, raw: &[OsString]) -> impl Iterator<Item = OsString> {
    iter::once(OsString::from(program)).chain(raw.iter().skip(2).cloned())
}

fn main() -> ExitCode {
    pyo3_bindgen_cli::init_observability();
    let raw: Vec<OsString> = env::args_os().collect();
    let root = match RootCommand::try_parse_from(&raw) {
        Ok(root) => root,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            return ExitCode::from(pyo3_bindgen_cli::print_help_or_version(&error).code());
        }
        Err(error) => {
            eprintln!(
                "ERROR[{}]: command-line arguments were rejected",
                OperationCode::InvalidArguments.as_str()
            );
            eprint!("{}", pyo3_bindgen_cli::render_argument_error(&error));
            return ExitCode::from(ExitClass::Usage.code());
        }
    };
    let Some(command) = root.command else {
        return run_generation(root.generation);
    };
    ExitCode::from(match command {
        Command::Compare(_) => {
            pyo3_bindgen_cli::run_compare(forwarded("pyo3_bindgen compare", &raw))
        }
        Command::Capture(_) => {
            pyo3_bindgen_cli::run_capture(forwarded("pyo3_bindgen capture", &raw)).code()
        }
        Command::Doctor(_) => {
            pyo3_bindgen_cli::run_doctor(forwarded("pyo3_bindgen doctor", &raw)).code()
        }
        #[cfg(feature = "stubs")]
        Command::Stub(_) => pyo3_bindgen_cli::run_stub(forwarded("pyo3_bindgen stub", &raw)).code(),
        #[cfg(not(feature = "stubs"))]
        Command::Stub(_) => {
            eprintln!(
                "ERROR[{}]: the stub command is unavailable because this pyo3_bindgen was built \
                 without the `stubs` feature; reinstall with `--features stubs`",
                OperationCode::InvalidArguments.as_str()
            );
            ExitClass::Usage.code()
        }
        Command::NamePlan(_) => run_name_plan(&raw[2..]),
    })
}

/// Runs `name-plan`, which accepts only a sole help flag on its command line.
fn run_name_plan(args: &[OsString]) -> u8 {
    if args.len() == 1
        && (args[0].as_os_str() == OsStr::new("--help") || args[0].as_os_str() == OsStr::new("-h"))
    {
        use std::io::Write;

        let mut stdout = io::stdout().lock();
        return match stdout
            .write_all(NAME_PLAN_HELP.as_bytes())
            .and_then(|()| stdout.flush())
        {
            Ok(()) => ExitClass::Success.code(),
            Err(error) => {
                eprintln!(
                    "ERROR[{}]: failed to deliver name-plan help: {}",
                    OperationCode::OutputPublicationUncertain.as_str(),
                    pyo3_bindgen_cli::escape_diagnostic(&error.to_string())
                );
                ExitClass::PartialPublication.code()
            }
        };
    }
    if !args.is_empty() {
        eprintln!("ERROR[invalid_arguments]: name-plan accepts no command-line arguments");
        return ExitClass::Usage.code();
    }
    match pyo3_bindgen_cli::run_name_plan_detailed() {
        Ok(()) => ExitClass::Success.code(),
        Err(error) => {
            eprintln!(
                "ERROR[{}]: {}",
                error.code.as_str(),
                pyo3_bindgen_cli::escape_diagnostic(&error.message)
            );
            let class = match error.code {
                OperationCode::InvalidArguments => ExitClass::Usage,
                OperationCode::OutputPublicationUncertain => ExitClass::PartialPublication,
                _ => ExitClass::Failure,
            };
            class.code()
        }
    }
}

/// Runs the root generation command and reports its failures.
fn run_generation(args: CliArgs) -> ExitCode {
    let outcome = pyo3_bindgen_cli::run_cli_outcome(args);
    if let Some(failure) = outcome.failure() {
        eprintln!(
            "ERROR[{}]: {}",
            failure.primary().code().as_str(),
            pyo3_bindgen_cli::escape_diagnostic(failure.primary().message())
        );
        for related in failure.related() {
            eprintln!(
                "ERROR[{}]: {}",
                related.code().as_str(),
                pyo3_bindgen_cli::escape_diagnostic(related.message())
            );
        }
    }
    ExitCode::from(outcome.exit_class().code())
}
