use crate::{OperationCode, OperationFailure};
use serde::{Deserialize, Serialize};

const MAX_REQUEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_NAMES: usize = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamePlanRequest {
    python_names: Vec<String>,
}

#[derive(Serialize)]
struct NamePlanResponse {
    variants: Vec<pyo3_bindgen::EnumVariantPlan>,
}

/// Execute the batch enum-name planning protocol over stdin/stdout.
#[doc(hidden)]
pub fn run_name_plan() -> Result<(), String> {
    run_name_plan_detailed().map_err(|failure| failure.message)
}

/// Execute name planning while retaining typed input and response-delivery failures.
#[doc(hidden)]
pub fn run_name_plan_detailed() -> Result<(), OperationFailure> {
    run_name_plan_io(std::io::stdin().lock(), &mut std::io::stdout().lock())
}

fn run_name_plan_io(
    reader: impl std::io::Read,
    writer: &mut impl std::io::Write,
) -> Result<(), OperationFailure> {
    use std::io::Read as _;

    let invalid = |message| OperationFailure::new(OperationCode::InvalidArguments, message);
    let output_error = |error| {
        OperationFailure::new(
            OperationCode::OutputPublicationUncertain,
            format!("failed to deliver name-plan response: {error}"),
        )
    };
    let mut bytes = Vec::new();
    reader
        .take(MAX_REQUEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            OperationFailure::new(
                OperationCode::InputReadFailed,
                format!("failed to read name-plan request: {error}"),
            )
        })?;
    if bytes.len() as u64 > MAX_REQUEST_BYTES {
        return Err(invalid(format!(
            "name-plan request exceeds {MAX_REQUEST_BYTES} bytes"
        )));
    }
    let request: NamePlanRequest = serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("invalid name-plan JSON request: {error}")))?;
    if request.python_names.len() > MAX_NAMES {
        return Err(invalid(format!(
            "name-plan request exceeds {MAX_NAMES} names"
        )));
    }

    let response = NamePlanResponse {
        variants: pyo3_bindgen::plan_enum_variants(&request.python_names),
    };
    serde_json::to_writer(&mut *writer, &response)
        .map_err(|error| output_error(std::io::Error::other(error)))?;
    writer.write_all(b"\n").map_err(output_error)?;
    writer.flush().map_err(output_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Read, Write};

    const REQUEST: &[u8] = br#"{"python_names":["Example"]}"#;

    #[test]
    fn read_failure_preserves_output_and_is_not_invalid_arguments() {
        struct BrokenReader;
        impl Read for BrokenReader {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("read failed"))
            }
        }
        let mut output = Vec::new();
        let failure = run_name_plan_io(BrokenReader, &mut output).unwrap_err();
        assert_eq!(failure.code, OperationCode::InputReadFailed);
        assert_eq!((output).len(), 0);
    }

    #[test]
    fn partial_write_and_flush_failures_are_uncertain_delivery() {
        struct BrokenWriter {
            bytes: Vec<u8>,
            fail_write: bool,
        }
        impl Write for BrokenWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.fail_write && !self.bytes.is_empty() {
                    return Err(io::Error::other("write failed"));
                }
                let count = if self.fail_write { 1 } else { bytes.len() };
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }
        for fail_write in [true, false] {
            let mut output = BrokenWriter {
                bytes: Vec::new(),
                fail_write,
            };
            let failure = run_name_plan_io(REQUEST, &mut output).unwrap_err();
            assert_eq!(failure.code, OperationCode::OutputPublicationUncertain);
            assert_ne!((output.bytes).len(), 0);
            if !fail_write {
                assert!(output.bytes.ends_with(b"\n"));
            }
        }
    }
}
