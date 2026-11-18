//! Read-only semantic comparison; generation's byte checks remain separate.

use clap::error::ErrorKind;
use clap::{Parser, ValueEnum};
use pyo3_bindgen::comparison::{ComparisonOptions, FailurePolicy, Manifest};
use pyo3_bindgen::publication::Request;
use pyo3_bindgen::{TextArtifact, comparison};
use serde::Serialize;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
enum Format {
    #[default]
    Human,
    Json,
}
#[derive(Debug, Clone, Copy, Default, ValueEnum)]
enum Policy {
    #[default]
    Breaking,
    Review,
    Any,
    None,
}
impl From<Policy> for FailurePolicy {
    fn from(policy: Policy) -> Self {
        match policy {
            Policy::Breaking => Self::Breaking,
            Policy::Review => Self::Review,
            Policy::Any => Self::Any,
            Policy::None => Self::None,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "pyo3_bindgen compare",
    about = "Compare observed semantic APIs without executing Python"
)]
struct Args {
    /// Previous semantic manifest; must be a regular file.
    #[arg(value_parser = crate::args::FilePath)]
    old: PathBuf,
    /// New semantic manifest with the same generation policy.
    #[arg(value_parser = crate::args::FilePath)]
    new: PathBuf,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,
    /// Reject breaking changes, review concerns, any change, or no valid changes.
    #[arg(long, value_enum, default_value_t = Policy::Breaking)]
    fail_on: Policy,
    /// Lower the inclusive per-input byte cap (maximum 64 MiB)
    #[arg(long, default_value_t = comparison::MAX_BYTES)]
    max_input_bytes: usize,
    /// Lower the per-input JSON node cap, including object keys.
    #[arg(long, default_value_t = 1_000_000)]
    max_nodes: usize,
    /// Lower the number of retained changes (maximum 100000)
    #[arg(long, default_value_t = 100_000)]
    max_changes: usize,
    /// Lower the encoded output cap (maximum 64 MiB)
    #[arg(long, default_value_t = comparison::MAX_BYTES)]
    max_output_bytes: usize,
}

struct Failure {
    code: &'static str,
    message: String,
}
impl From<comparison::ComparisonError> for Failure {
    fn from(error: comparison::ComparisonError) -> Self {
        Self {
            code: error.code(),
            message: error.message().to_owned(),
        }
    }
}
fn read(path: &Path, options: &ComparisonOptions) -> Result<Manifest, Failure> {
    use std::io::Read as _;

    let failure = |message: String| Failure {
        code: "comparison_input_read_failed",
        message,
    };
    // Reuse the facade's path snapshot, regular-file, no-follow and handle checks.
    let session = Request::new(Some(path.to_owned()), None, None, false)
        .start()
        .map_err(|outcome| {
            failure(outcome.failure().map_or_else(
                || "input path rejected".to_owned(),
                |error| error.primary.message.clone(),
            ))
        })?;
    let mut file = session
        .open_text_input()
        .map_err(|error| failure(error.to_string()))?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(options.max_input_bytes() as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failure(error.to_string()))?;
    Manifest::from_slice(&bytes, options).map_err(Into::into)
}

fn execute(args: &Args) -> Result<(TextArtifact, u8), Failure> {
    if args.max_input_bytes > comparison::MAX_BYTES
        || args.max_nodes > 1_000_000
        || args.max_changes > 100_000
        || args.max_output_bytes > comparison::MAX_BYTES
    {
        return Err(Failure {
            code: "comparison_invalid_limits",
            message: "comparison limits can only be lowered from their defaults".into(),
        });
    }
    let options = ComparisonOptions::default()
        .with_max_input_bytes(args.max_input_bytes)
        .with_max_nodes(args.max_nodes)
        .with_max_changes(args.max_changes)
        .with_max_output_bytes(args.max_output_bytes);
    let old = read(&args.old, &options)?;
    let new = read(&args.new, &options)?;
    let result = comparison::compare(&old, &new, &options)?;
    let policy: FailurePolicy = args.fail_on.into();
    let code = u8::from(policy.rejects(&result));
    let artifact = match args.format {
        Format::Human => result.human(policy),
        Format::Json => result.json(policy),
    }?;
    Ok((artifact, code))
}

#[derive(Serialize)]
struct ErrorDocument<'a> {
    status: &'static str,
    code: &'static str,
    policy: FailurePolicy,
    scope: &'static str,
    message: &'a str,
}

fn error_document<'a>(
    code: &'static str,
    policy: FailurePolicy,
    message: &'a str,
) -> ErrorDocument<'a> {
    ErrorDocument {
        status: "invalid",
        code,
        policy,
        scope: "observed_api_only",
        message,
    }
}

/// Run the separate comparison command. Valid rejected comparisons exit 1;
/// invalid/incompatible/incomplete input exits 2; an output failure exits 3.
pub fn run_compare(args: impl IntoIterator<Item = OsString>) -> u8 {
    use std::io::Write as _;

    let args = match Args::try_parse_from(args) {
        Ok(args) => args,
        Err(error) => {
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                return crate::print_help_or_version(&error).code();
            }
            eprintln!(
                "ERROR[invalid_arguments]: {}",
                crate::escape_diagnostic(&error.to_string())
            );
            return 2;
        }
    };
    let (bytes, code) = match execute(&args) {
        Ok((artifact, code)) => (artifact.bytes().to_vec(), code),
        Err(failure) => {
            let bytes = match args.format {
                Format::Json => {
                    let document =
                        error_document(failure.code, args.fail_on.into(), &failure.message);
                    let Ok(mut bytes) = serde_json::to_vec(&document) else {
                        return 2;
                    };
                    bytes.push(b'\n');
                    bytes
                }
                Format::Human => {
                    eprintln!(
                        "ERROR[{}]: {}",
                        failure.code,
                        crate::escape_diagnostic(&failure.message)
                    );
                    Vec::new()
                }
            };
            (bytes, 2)
        }
    };
    if bytes.len() > args.max_output_bytes.min(comparison::MAX_BYTES) {
        eprintln!(
            "ERROR[comparison_output_limit]: comparison output exceeds its inclusive byte limit"
        );
        return 2;
    }
    let mut stdout = io::stdout().lock();
    if stdout
        .write_all(&bytes)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        eprintln!(
            "ERROR[comparison_output_failed]: comparison output could not be delivered completely"
        );
        return 3;
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_support;
    use serde_json::Value;

    #[test]
    fn semantic_comparison_error_document_wire_parity() {
        let schema: Value =
            serde_json::from_str(include_str!("../../../schemas/semantic_comparison.json"))
                .expect("checked semantic comparison schema");
        let codes = [
            "comparison_input_read_failed",
            "comparison_invalid_limits",
            "comparison_invalid_manifest",
            "comparison_incompatible",
            "comparison_incomplete",
            "comparison_input_limit",
            "comparison_node_limit",
            "comparison_change_limit",
            "comparison_output_limit",
            "comparison_encoding",
        ];
        let policies = [
            FailurePolicy::Breaking,
            FailurePolicy::Review,
            FailurePolicy::Any,
            FailurePolicy::None,
        ];
        let documents: Vec<Value> = codes
            .into_iter()
            .flat_map(|code| {
                policies.into_iter().map(move |policy| {
                    serde_json::to_value(error_document(code, policy, "parity"))
                        .expect("error document should serialize")
                })
            })
            .collect();
        for document in &documents {
            schema_support::assert_valid(&schema, document);
        }
        let branch_json =
            serde_json::to_string(&schema["oneOf"][1]).expect("branch schema should serialize");
        schema_support::check(&branch_json, &documents, "", &[]);
    }
}
