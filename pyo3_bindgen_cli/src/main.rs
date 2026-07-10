//! CLI tool for automatic generation of Rust FFI bindings to Python modules.

use clap::Parser;
use pyo3_bindgen::{DiagnosticSeverity, GenerationReport, OutputMetadata};
use std::{io::Write, process::ExitCode};

fn main() -> ExitCode {
    // Parse the CLI arguments
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ERROR: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let output_target = args.output_target()?;

    if args.check && output_target.is_none() {
        return Err("--check requires --output or --output-dir".to_owned());
    }

    let mut cfg = pyo3_bindgen::Config::default();
    if args.include_private {
        cfg.include_private = true;
    }
    if args.no_traverse_submodules {
        cfg.traverse_submodules = false;
    }
    if !args.blocklist_names.is_empty() {
        cfg.blocklist_names = args.blocklist_names.clone();
    }

    // Generate the bindings either from a pre-built IR file (`--ir`) or by live
    // introspection of the modules specified by `--module-name`.
    let mut codegen = pyo3_bindgen::Codegen::new(cfg);
    if let Some(ir_path) = &args.ir {
        let json = std::fs::read_to_string(ir_path).map_err(|err| {
            let message = format!("Failed to read IR file {}: {err}", ir_path.display());
            let _ = write_failure_report(&args.report, "ir_read_failed", None, &message);
            message
        })?;
        let schema: pyo3_bindgen::SchemaIr = serde_json::from_str(&json).map_err(|err| {
            let message = format!("Failed to parse IR file {}: {err}", ir_path.display());
            let _ = write_failure_report(&args.report, "ir_parse_failed", None, &message);
            message
        })?;
        codegen = match codegen.modules_from_ir(schema) {
            Ok(codegen) => codegen,
            Err(err) => {
                let message = format!(
                    "Failed to build bindings from IR file {}:\n{err}",
                    ir_path.display()
                );
                let _ = write_failure_report(&args.report, "ir_build_failed", None, &message);
                return Err(message);
            }
        };
    } else {
        for module_name in &args.module_names {
            codegen = match codegen.module_name(module_name) {
                Ok(codegen) => codegen,
                Err(err) => {
                    let message = format!(
                        "Failed to parse the content of '{module_name}' Python module:\n{err}"
                    );
                    let _ = write_failure_report(
                        &args.report,
                        "module_parse_failed",
                        Some(module_name.clone()),
                        &message,
                    );
                    return Err(message);
                }
            };
        }
    }
    let generated = match codegen.generate_with_report() {
        Ok(generated) => generated,
        Err(err) => {
            let message = format!("Failed to generate bindings for Python modules:\n{err}");
            let _ = write_failure_report(&args.report, "generation_failed", None, &message);
            return Err(message);
        }
    };

    // Format the bindings with prettyplease
    let mut report = generated.report;
    let parsed_bindings = match syn::parse2(generated.tokens) {
        Ok(parsed_bindings) => parsed_bindings,
        Err(err) => {
            let message = format!("Failed to parse generated Rust bindings:\n{err}");
            report.push_error("generated_rust_parse_failed", None, message.clone());
            if let Some(report_path) = &args.report {
                // A report-write failure must not mask the original parse error.
                let _ = write_report(report_path, &report);
            }
            return Err(message);
        }
    };
    let bindings = prettyplease::unparse(&parsed_bindings);
    report.outputs = vec![OutputMetadata {
        kind: output_target
            .as_ref()
            .map(|_| "file")
            .unwrap_or("stdout")
            .to_owned(),
        path: output_target
            .as_ref()
            .map(|path| path.display().to_string()),
        hash: pyo3_bindgen::stable_hash(bindings.as_bytes()),
        bytes: bindings.len(),
    }];

    let mut failed = false;
    apply_warning_policy(&args, &mut report, &mut failed);

    if args.check {
        check_output(
            output_target.as_ref().unwrap(),
            &bindings,
            &mut report,
            &mut failed,
        );
    }

    if !args.check && !failed {
        // Write the bindings to a file if the `--output` argument is provided
        if let Some(output) = &output_target {
            if let Some(parent) = output.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    format!(
                        "Failed to create output directory {}: {err}",
                        parent.display()
                    )
                })?;
            }
            std::fs::write(output, &bindings)
                .map_err(|err| format!("Failed to write to file {}: {err}", output.display()))?;
        } else {
            // Otherwise, print the bindings to STDOUT
            std::io::stdout()
                .write_all(bindings.as_bytes())
                .map_err(|err| format!("Failed to write generated bindings to stdout: {err}"))?;
        }
    }

    if let Some(report_path) = &args.report {
        write_report(report_path, &report)?;
    }

    if failed {
        return Err(report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; "));
    }

    Ok(())
}

fn apply_warning_policy(args: &Args, report: &mut GenerationReport, failed: &mut bool) {
    let warning_count = report.warning_count();
    if args.deny_warnings && warning_count > 0 {
        report.push_error(
            "warning_policy",
            None,
            format!("generation produced {warning_count} warning(s), but --deny-warnings is set"),
        );
        *failed = true;
    }
    if let Some(warning_budget) = args.warning_budget {
        if warning_count > warning_budget {
            report.push_error(
                "warning_budget_exceeded",
                None,
                format!(
                    "generation produced {warning_count} warning(s), exceeding warning budget {warning_budget}"
                ),
            );
            *failed = true;
        }
    }
}

fn write_failure_report(
    report_path: &Option<std::path::PathBuf>,
    code: impl Into<String>,
    path: Option<String>,
    message: &str,
) -> Result<(), String> {
    if let Some(report_path) = report_path {
        let mut report = GenerationReport::empty();
        report.push_error(code, path, message.to_owned());
        write_report(report_path, &report)?;
    }
    Ok(())
}

fn check_output(
    output: &std::path::Path,
    bindings: &str,
    report: &mut GenerationReport,
    failed: &mut bool,
) {
    match std::fs::read_to_string(output) {
        Ok(existing) if existing == bindings => {}
        Ok(_) => {
            report.push_error(
                "output_drift",
                Some(output.display().to_string()),
                format!("generated output drift detected for {}", output.display()),
            );
            *failed = true;
        }
        Err(err) => {
            report.push_error(
                "output_missing",
                Some(output.display().to_string()),
                format!(
                    "failed to read existing generated output {}: {err}",
                    output.display()
                ),
            );
            *failed = true;
        }
    }
}

fn write_report(path: &std::path::Path, report: &GenerationReport) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            format!(
                "Failed to create report directory {}: {err}",
                parent.display()
            )
        })?;
    }
    let report_json = serde_json::to_string_pretty(report)
        .map_err(|err| format!("Failed to serialize generation report: {err}"))?;
    std::fs::write(path, report_json)
        .map_err(|err| format!("Failed to write report {}: {err}", path.display()))
}

/// Arguments for the CLI tool
#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    #[arg(short='m', long="module-name", required_unless_present="ir", num_args=1..)]
    /// Name of the Python module for which to generate the bindings
    pub module_names: Vec<String>,
    #[arg(long, conflicts_with = "module_names")]
    /// Path to a JSON SchemaIr file to drive generation instead of live introspection
    pub ir: Option<std::path::PathBuf>,
    #[arg(short, long, conflicts_with = "output_dir")]
    /// Name of the output file to which to write the bindings [default: STDOUT]
    pub output: Option<std::path::PathBuf>,
    #[arg(long, conflicts_with = "output")]
    /// Directory in which to write bindings.rs
    pub output_dir: Option<std::path::PathBuf>,
    #[arg(long)]
    /// Name of the JSON report file to write
    pub report: Option<std::path::PathBuf>,
    #[arg(long)]
    /// Fail if generated output differs from the existing output file
    pub check: bool,
    #[arg(long)]
    /// Fail if generation emits any warning
    pub deny_warnings: bool,
    #[arg(long)]
    /// Fail if generation emits more warnings than this budget
    pub warning_budget: Option<usize>,
    #[arg(long)]
    /// Include private Python attributes during introspection
    pub include_private: bool,
    #[arg(long = "no-traverse-submodules")]
    /// Do not recursively traverse Python submodules
    pub no_traverse_submodules: bool,
    #[arg(long = "blocklist-name")]
    /// Replace the default blocklisted Python attribute names
    pub blocklist_names: Vec<String>,
}

impl Args {
    fn output_target(&self) -> Result<Option<std::path::PathBuf>, String> {
        match (&self.output, &self.output_dir) {
            (Some(output), None) => Ok(Some(output.clone())),
            (None, Some(output_dir)) => Ok(Some(output_dir.join("bindings.rs"))),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => {
                Err("--output and --output-dir cannot be used together".to_owned())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parser_all() {
        // Arrange
        let input = ["", "-m", "os", "--output", "bindings.rs"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["os"]);
        assert_eq!(args.output, Some("bindings.rs".into()));
    }

    #[test]
    fn test_parser_short() {
        // Arrange
        let input = ["", "-m", "sys"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["sys"]);
    }

    #[test]
    fn test_parser_long() {
        // Arrange
        let input = ["", "--module-name", "io"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["io"]);
    }

    #[test]
    fn test_parser_multiple() {
        // Arrange
        let input = ["", "-m", "os", "sys", "--module-name", "io"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["os", "sys", "io"]);
    }

    #[test]
    fn test_parser_ir_only() {
        // Arrange
        let input = ["", "--ir", "schema.json", "--output", "bindings.rs"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.ir, Some("schema.json".into()));
        assert!(args.module_names.is_empty());
    }

    #[test]
    fn test_parser_ir_and_module_conflict() {
        // Arrange
        let input = ["", "--ir", "schema.json", "-m", "os"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert (`--ir` and `-m` are mutually exclusive)
        assert!(result.is_err());
    }

    #[test]
    fn test_parser_neither_ir_nor_module_errors() {
        // Arrange
        let input = ["", "--output", "bindings.rs"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert (one of `--ir` / `-m` is required)
        assert!(result.is_err());
    }
}
