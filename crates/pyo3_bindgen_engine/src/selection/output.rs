//! One checked semantic/analysis bundle from the selected emission.

use super::SelectedArtifact;
use crate::analysis::{
    AnalysisByteLimitExceeded, AnalysisOutputFailure, AnalysisOutputOptions, GenerationAnalysis,
    PrecisionAssessment, PrecisionFailure, PrecisionPolicy,
};
use crate::{GenerationReport, PyBindgenError, PyBindgenResult, TextArtifact};
use std::fmt::{Display, Formatter};
use std::{error, fmt};

/// Advisory producer facts, separate from generation of the supplied graph.
///
/// A recognized assessment means that the caller checked the capture metadata's
/// shape and schema association. It is not authentication of the producer's claims.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProducerAssessment {
    status: &'static str,
    source_complete: Option<bool>,
    representation_complete: Option<bool>,
    schema_sha256: Option<String>,
}

impl Default for ProducerAssessment {
    fn default() -> Self {
        Self::unknown("not_supplied")
    }
}

impl ProducerAssessment {
    fn unknown(status: &'static str) -> Self {
        Self {
            status,
            source_complete: None,
            representation_complete: None,
            schema_sha256: None,
        }
    }

    /// The input contains no capture assessment.
    #[must_use]
    pub fn absent() -> Self {
        Self::unknown("absent")
    }
    /// A capture assessment failed shape or consistency validation.
    #[must_use]
    pub fn invalid() -> Self {
        Self::unknown("invalid")
    }
    /// A capture assessment does not match the decoded schema.
    #[must_use]
    pub fn schema_mismatch() -> Self {
        Self::unknown("schema_mismatch")
    }

    /// Supply claims from a capture whose shape and schema association were checked.
    /// The digest is the unprefixed lowercase SHA-256 of the canonical captured schema.
    ///
    /// # Errors
    ///
    /// Returns an error if the digest is not 64 lowercase hexadecimal digits.
    pub fn recognized(
        source_complete: bool,
        representation_complete: bool,
        schema_sha256: impl Into<String>,
    ) -> PyBindgenResult<Self> {
        let schema_sha256: String = schema_sha256.into();
        if schema_sha256.len() != 64
            || !schema_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(PyBindgenError::CodegenError(
                "producer schema SHA-256 must contain 64 lowercase hexadecimal digits".into(),
            ));
        }
        Ok(Self {
            status: "recognized",
            source_complete: Some(source_complete),
            representation_complete: Some(representation_complete),
            schema_sha256: Some(schema_sha256),
        })
    }

    /// Stable status: `not_supplied`, `absent`, `unsupported`, `invalid`,
    /// `schema_mismatch` or `recognized`. Unknown producer facts are never represented
    /// as complete.
    #[must_use]
    pub const fn status(&self) -> &'static str {
        self.status
    }
    /// Source completeness claim, or `None` unless the assessment is recognized.
    #[must_use]
    pub const fn source_complete(&self) -> Option<bool> {
        self.source_complete
    }
    /// Representation completeness claim, or `None` unless the assessment is recognized.
    #[must_use]
    pub const fn representation_complete(&self) -> Option<bool> {
        self.representation_complete
    }
    /// Canonical captured-schema digest, or `None` unless the assessment is recognized.
    #[must_use]
    pub fn schema_sha256(&self) -> Option<&str> {
        self.schema_sha256.as_deref()
    }
}

/// Options for semantic-manifest and optional analysis output.
#[derive(Debug, Clone, Default)]
pub struct SelectionOutputOptions {
    analysis: Option<AnalysisOutputOptions>,
    precision: Option<PrecisionPolicy>,
    producer: ProducerAssessment,
}

impl SelectionOutputOptions {
    /// Include bounded analysis bytes in the same generated bundle.
    #[must_use]
    pub fn with_analysis(mut self, options: AnalysisOutputOptions) -> Self {
        self.analysis = Some(options);
        self
    }
    /// Enforce this precision policy even without analysis output.
    /// This explicit policy takes precedence over one inside analysis options.
    #[must_use]
    pub fn with_precision(mut self, policy: PrecisionPolicy) -> Self {
        self.precision = Some(policy);
        self
    }
    /// Carry advisory producer facts without changing graph completeness or generation policy.
    #[must_use]
    pub fn with_producer(mut self, assessment: ProducerAssessment) -> Self {
        self.producer = assessment;
        self
    }
    pub(crate) fn into_parts(self) -> (Option<usize>, Option<PrecisionPolicy>, ProducerAssessment) {
        let (maximum, analysis_policy) = self.analysis.map_or((None, None), |options| {
            let (maximum, policy) = options.into_parts();
            (Some(maximum), policy)
        });
        (maximum, self.precision.or(analysis_policy), self.producer)
    }
}

/// Immutable Rust, a semantic manifest and optional analysis from one generation.
#[derive(Debug, Clone)]
pub struct SelectionOutput {
    pub(crate) selected: SelectedArtifact,
    pub(crate) analysis: Option<GenerationAnalysis>,
    pub(crate) assessment: Option<PrecisionAssessment>,
    pub(crate) analysis_artifact: Option<TextArtifact>,
}

impl SelectionOutput {
    /// Selected Rust, ordinary generation report and semantic manifest.
    #[must_use]
    pub const fn selected(&self) -> &SelectedArtifact {
        &self.selected
    }
    /// Analysis of the selected emission, when analysis output was requested.
    #[must_use]
    pub const fn analysis(&self) -> Option<&GenerationAnalysis> {
        self.analysis.as_ref()
    }
    /// Precision counts when a precision policy was requested and satisfied.
    #[must_use]
    pub const fn assessment(&self) -> Option<&PrecisionAssessment> {
        self.assessment.as_ref()
    }
    /// Serialized analysis JSON when analysis output was requested.
    #[must_use]
    pub const fn analysis_artifact(&self) -> Option<&TextArtifact> {
        self.analysis_artifact.as_ref()
    }
    /// Consume the checked bundle without regenerating, rendering or serializing.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        SelectedArtifact,
        Option<GenerationAnalysis>,
        Option<PrecisionAssessment>,
        Option<TextArtifact>,
    ) {
        (
            self.selected,
            self.analysis,
            self.assessment,
            self.analysis_artifact,
        )
    }
}

/// Correlated generation, precision or analysis-byte rejection with no publishable bundle.
#[derive(Debug)]
pub struct SelectionOutputFailure(pub(crate) AnalysisOutputFailure);

impl SelectionOutputFailure {
    /// Stable machine-readable failure code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.0.code()
    }
    /// Generation report associated with the failure.
    #[must_use]
    pub fn report(&self) -> &GenerationReport {
        self.0.report()
    }
    /// Typed generation error when generation itself failed; `None` for precision
    /// rejection and analysis-byte-limit rejection.
    #[must_use]
    pub fn generation_error(&self) -> Option<&PyBindgenError> {
        self.0.generation_error()
    }
    /// Precision rejection details, or `None` for generation and byte-limit failures.
    #[must_use]
    pub const fn precision_failure(&self) -> Option<&PrecisionFailure> {
        self.0.precision_failure()
    }
    /// Attempted append and configured limit for a byte-cap rejection; `None` for
    /// generation and precision failures.
    #[must_use]
    pub fn analysis_byte_limit_exceeded(&self) -> Option<&AnalysisByteLimitExceeded> {
        self.0.byte_limit_exceeded()
    }
}

impl Display for SelectionOutputFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}
impl error::Error for SelectionOutputFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.0)
    }
}

#[cfg(test)]
#[path = "manifest/schema_parity_semantic_manifest.rs"]
mod schema_parity_semantic_manifest;
