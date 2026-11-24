//! Shared values and error contracts for external IR input.

use pyo3_bindgen::selection::ProducerAssessment;
use pyo3_bindgen::{
    Codegen, ExternalIrMetadata, ExternalIrSourceContext, GenerationReport, PyBindgenResult,
    SchemaIr,
};
use std::{error, fmt, io};

use super::{CaptureMetadata, StubMetadata};
use crate::reports;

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
    pub(crate) warning_summary: BareWarningSummary,
    pub(crate) capture_metadata: CaptureMetadata,
    pub(crate) stub_metadata: StubMetadata,
    pub(crate) accepted_envelope: bool,
}

impl ExternalIrSnapshot {
    pub(crate) fn warnings(&self) -> &[String] {
        &self.warning_summary.paths
    }

    /// Register the captured schema and retain only the CLI provenance needed for its report.
    pub(crate) fn into_codegen(
        self,
        codegen: Codegen,
    ) -> (ExternalIrProvenance, PyBindgenResult<Codegen>) {
        let Self {
            schema,
            raw_bytes,
            sha256,
            byte_limit,
            warning_summary,
            capture_metadata,
            stub_metadata,
            accepted_envelope,
        } = self;
        let metadata = accepted_envelope
            .then(|| ExternalIrMetadata::from_envelope_json(&schema, &raw_bytes))
            .transpose();
        let provenance = ExternalIrProvenance {
            bytes: raw_bytes.len(),
            sha256: sha256.clone(),
            byte_limit,
            warning_summary,
            capture_metadata,
            stub_metadata,
        };
        // Release the captured file before registering its schema with the generator.
        drop(raw_bytes);

        let result = metadata.and_then(|metadata| {
            let codegen = match metadata {
                Some(metadata) => codegen.with_external_ir_metadata(metadata)?,
                None => codegen,
            };
            let source_context = ExternalIrSourceContext::bounded(
                sha256,
                provenance.bytes,
                byte_limit,
                "cli:bounded_file_snapshot",
            )?;
            codegen.modules_from_ir_with_source_context(schema, source_context)
        });
        (provenance, result)
    }
}

#[derive(Debug)]
pub(crate) struct ExternalIrProvenance {
    bytes: usize,
    sha256: String,
    byte_limit: usize,
    warning_summary: BareWarningSummary,
    capture_metadata: CaptureMetadata,
    stub_metadata: StubMetadata,
}

impl ExternalIrProvenance {
    pub(crate) const fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }

    pub(crate) fn producer_assessment(&self) -> Result<ProducerAssessment, String> {
        let capture = self.capture_metadata.producer_assessment()?;
        let stub = self.stub_metadata.producer_assessment()?;
        match (capture.status(), stub.status()) {
            ("recognized", "recognized") => combine_recognized_assessments(capture, stub),
            ("recognized", _) => Ok(capture),
            (_, "recognized") => Ok(stub),
            _ if !matches!(self.capture_metadata, CaptureMetadata::Absent) => Ok(capture),
            _ => Ok(stub),
        }
    }

    pub(crate) fn attach(&self, report: &mut GenerationReport) {
        reports::attach_external_ir_provenance(report, self.bytes, &self.sha256, self.byte_limit);
        reports::attach_external_ir_warning_summary(report, &self.warning_summary);
        self.capture_metadata.attach(report);
        self.stub_metadata.attach(report);
    }
}

fn combine_recognized_assessments(
    capture: ProducerAssessment,
    stub: ProducerAssessment,
) -> Result<ProducerAssessment, String> {
    let capture_hash = capture
        .schema_sha256()
        .expect("recognized capture assessment has a schema hash");
    let stub_hash = stub
        .schema_sha256()
        .expect("recognized stub assessment has a schema hash");
    debug_assert_eq!(
        capture_hash, stub_hash,
        "recognized capture and stub assessments must share one schema hash"
    );
    ProducerAssessment::recognized(
        capture.source_complete().unwrap_or(false) && stub.source_complete().unwrap_or(false),
        capture.representation_complete().unwrap_or(false)
            && stub.representation_complete().unwrap_or(false),
        capture_hash,
    )
    .map_err(|error| error.to_string())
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

impl error::Error for ExternalIrInputError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        if let Self::Read(error) = self {
            return Some(error);
        }
        if let Self::Parse(error) = self {
            return Some(error);
        }
        None
    }
}
