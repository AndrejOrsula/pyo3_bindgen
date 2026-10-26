//! Shared values and error contracts for external IR input.

use pyo3_bindgen::SchemaIr;
use std::fmt;
use std::io;

use super::{CaptureMetadata, StubMetadata};

pub(super) const BARE_WARNING_PATH_LIMIT: usize = 256;

#[derive(Debug, PartialEq, Eq, Default)]
pub(crate) struct BareWarningSummary {
    pub(crate) paths: Vec<String>,
    pub(crate) count: usize,
    pub(crate) truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ExternalIrSnapshot {
    pub(crate) schema: SchemaIr,
    pub(crate) raw_bytes: Vec<u8>,
    pub(crate) sha256: String,
    pub(crate) byte_limit: usize,
    pub(crate) compatibility_warnings: Vec<String>,
    pub(crate) warning_summary: BareWarningSummary,
    pub(crate) capture_metadata: CaptureMetadata,
    pub(crate) stub_metadata: StubMetadata,
    pub(crate) accepted_envelope: bool,
}

/// Parse generation metadata from the accepted envelope while its original bytes remain intact.
pub(crate) fn external_ir_metadata(
    schema: &SchemaIr,
    raw_bytes: &[u8],
    accepted_envelope: bool,
) -> pyo3_bindgen::PyBindgenResult<Option<pyo3_bindgen::ExternalIrMetadata>> {
    accepted_envelope
        .then(|| pyo3_bindgen::ExternalIrMetadata::from_envelope_json(schema, raw_bytes))
        .transpose()
}

impl ExternalIrSnapshot {
    pub(crate) fn warnings(&self) -> &[String] {
        &self.compatibility_warnings
    }
}

#[derive(Debug)]
pub(crate) enum ExternalIrInputError {
    Read(io::Error),
    TooLarge { limit: usize },
    Parse(serde_json::Error),
    UnknownField { path: String },
    InvalidEnvelope { reason: String },
    BareWarningPolicy { path: String },
}

impl ExternalIrInputError {
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::Read(_) => "ir_read_failed",
            Self::TooLarge { .. } => "ir_input_too_large",
            Self::Parse(_) => "ir_parse_failed",
            Self::UnknownField { .. } => "ir_unknown_field",
            Self::InvalidEnvelope { .. } => "ir_invalid_envelope",
            Self::BareWarningPolicy { .. } => "warning_policy",
        }
    }

    pub(super) fn report_path(&self) -> Option<String> {
        match self {
            Self::UnknownField { path } | Self::BareWarningPolicy { path } => Some(path.clone()),
            Self::Read(_)
            | Self::TooLarge { .. }
            | Self::Parse(_)
            | Self::InvalidEnvelope { .. } => None,
        }
    }
}

impl fmt::Display for ExternalIrInputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(formatter, "failed to read external IR: {error}"),
            Self::TooLarge { limit } => {
                write!(
                    formatter,
                    "external IR exceeds the configured limit of {limit} bytes"
                )
            }
            Self::Parse(error) => write!(formatter, "failed to parse external IR: {error}"),
            Self::UnknownField { path } => {
                write!(formatter, "unknown field in envelope external IR at {path}")
            }
            Self::InvalidEnvelope { reason } => {
                write!(formatter, "invalid external IR envelope: {reason}")
            }
            Self::BareWarningPolicy { path } => write!(
                formatter,
                "bare external IR contains an unknown field at {path}, but --deny-warnings is set"
            ),
        }
    }
}

impl std::error::Error for ExternalIrInputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Read(error) = self {
            return Some(error);
        }
        if let Self::Parse(error) = self {
            return Some(error);
        }
        None
    }
}
