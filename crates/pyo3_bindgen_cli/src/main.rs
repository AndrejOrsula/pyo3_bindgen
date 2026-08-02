use clap::{error::ErrorKind, Parser};
use pyo3_bindgen_cli::{init_observability, run_cli_detailed, CliArgs, ExitClass, OperationCode};
use std::process::ExitCode;

fn main() -> ExitCode {
    init_observability();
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
            let _ = error.print();
            return ExitCode::from(ExitClass::Usage.code());
        }
    };
    let outcome = run_cli_detailed(args);
    if let Some(failure) = outcome.failure() {
        eprintln!(
            "ERROR[{}]: {}",
            failure.primary.code.as_str(),
            failure.primary.message
        );
        for related in &failure.related {
            eprintln!("ERROR[{}]: {}", related.code.as_str(), related.message);
        }
    }
    ExitCode::from(outcome.exit_class().code())
}
