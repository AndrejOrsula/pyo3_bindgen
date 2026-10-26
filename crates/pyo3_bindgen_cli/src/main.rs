#![warn(clippy::panic, clippy::unreachable)]
use clap::Parser;
use clap::error::ErrorKind;
use pyo3_bindgen_cli::{CliArgs, ExitClass, OperationCode};
use std::process::ExitCode;

const NAME_PLAN_HELP: &str = concat!(
    "Usage: pyo3_bindgen name-plan [--help | -h]\n\n",
    "Read one JSON request from stdin and write one JSON response to stdout.\n",
    "The request has a python_names array of strings.\n",
    "The response has a variants array.\n",
    "Each variant has python_name and rust_name strings.\n",
    "Example request: {\"python_names\":[\"Example\"]}\n",
    "No Python interpreter is started.\n",
);

fn main() -> ExitCode {
    pyo3_bindgen_cli::init_observability();
    let mut raw_args = std::env::args_os();
    let _program = raw_args.next();
    let command = raw_args.next();
    if command.as_deref() == Some(std::ffi::OsStr::new("compare")) {
        return ExitCode::from(pyo3_bindgen_cli::run_compare(
            std::iter::once(std::ffi::OsString::from("pyo3_bindgen compare")).chain(raw_args),
        ));
    }
    if command.as_deref() == Some(std::ffi::OsStr::new("capture")) {
        return ExitCode::from(
            pyo3_bindgen_cli::run_capture(
                std::iter::once(std::ffi::OsString::from("pyo3_bindgen capture")).chain(raw_args),
            )
            .code(),
        );
    }
    #[cfg(feature = "stubs")]
    if command.as_deref() == Some(std::ffi::OsStr::new("stub")) {
        return ExitCode::from(
            pyo3_bindgen_cli::run_stub(
                std::iter::once(std::ffi::OsString::from("pyo3_bindgen stub")).chain(raw_args),
            )
            .code(),
        );
    }
    if command.as_deref() == Some(std::ffi::OsStr::new("doctor")) {
        return ExitCode::from(
            pyo3_bindgen_cli::run_doctor(
                std::iter::once(std::ffi::OsString::from("pyo3_bindgen doctor")).chain(raw_args),
            )
            .code(),
        );
    }
    if command.as_deref() == Some(std::ffi::OsStr::new("name-plan")) {
        let args: Vec<_> = raw_args.collect();
        if args.len() == 1
            && (args[0].as_os_str() == std::ffi::OsStr::new("--help")
                || args[0].as_os_str() == std::ffi::OsStr::new("-h"))
        {
            use std::io::Write;

            let mut stdout = std::io::stdout().lock();
            return match stdout
                .write_all(NAME_PLAN_HELP.as_bytes())
                .and_then(|()| stdout.flush())
            {
                Ok(()) => ExitCode::from(ExitClass::Success.code()),
                Err(error) => {
                    eprintln!(
                        "ERROR[{}]: failed to deliver name-plan help: {}",
                        OperationCode::OutputPublicationUncertain.as_str(),
                        pyo3_bindgen_cli::escape_diagnostic(&error.to_string())
                    );
                    ExitCode::from(ExitClass::PartialPublication.code())
                }
            };
        }
        if !args.is_empty() {
            eprintln!("ERROR[invalid_arguments]: name-plan accepts no command-line arguments");
            return ExitCode::from(ExitClass::Usage.code());
        }
        return match pyo3_bindgen_cli::run_name_plan_detailed() {
            Ok(()) => ExitCode::from(ExitClass::Success.code()),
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
                ExitCode::from(class.code())
            }
        };
    }
    let args = match CliArgs::try_parse() {
        Ok(args) => args,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::from(ExitClass::Success.code());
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
