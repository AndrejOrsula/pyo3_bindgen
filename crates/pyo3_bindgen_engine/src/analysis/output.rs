//! Additive bounded JSON output, separate from the in-memory analysis contract.

use super::{AnalyzedArtifact, PrecisionAssessment, PrecisionFailure, PrecisionPolicy};
use crate::{GeneratedArtifactFailure, GenerationReport, PyBindgenError, TextArtifact};
use std::fmt::{Display, Formatter};
use std::{error, fmt};

/// Options for producing an analysis sidecar in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisOutputOptions {
    max_bytes: usize,
    precision: Option<PrecisionPolicy>,
}

impl Default for AnalysisOutputOptions {
    fn default() -> Self {
        Self {
            max_bytes: 64 * 1024 * 1024,
            precision: None,
        }
    }
}

impl AnalysisOutputOptions {
    /// Replace the inclusive JSON byte limit, including its final newline.
    /// Zero rejects every nonempty sidecar. This does not limit canonical Rust bytes.
    #[must_use]
    pub const fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }
    /// Enforce this validated policy before serializing or returning artifacts.
    #[must_use]
    pub fn with_precision(mut self, precision: PrecisionPolicy) -> Self {
        self.precision = Some(precision);
        self
    }
    /// The inclusive serialized-byte maximum.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }
    /// Optional policy; absence requests analysis without precision rejection.
    #[must_use]
    pub const fn precision(&self) -> Option<&PrecisionPolicy> {
        self.precision.as_ref()
    }
    pub(crate) fn into_parts(self) -> (usize, Option<PrecisionPolicy>) {
        (self.max_bytes, self.precision)
    }
}

/// Canonical Rust with its bounded JSON sidecar, before filesystem delivery.
///
/// The sidecar records type families when any are present.
#[derive(Debug, Clone)]
pub struct AnalysisOutput {
    analyzed: AnalyzedArtifact,
    assessment: Option<PrecisionAssessment>,
    sidecar: TextArtifact,
}

impl AnalysisOutput {
    pub(crate) const fn new(
        analyzed: AnalyzedArtifact,
        assessment: Option<PrecisionAssessment>,
        sidecar: TextArtifact,
    ) -> Self {
        Self {
            analyzed,
            assessment,
            sidecar,
        }
    }
    /// Selected Rust, ordinary report and immutable explanations.
    #[must_use]
    pub const fn analyzed(&self) -> &AnalyzedArtifact {
        &self.analyzed
    }
    /// Assessment when a precision policy was requested and satisfied.
    #[must_use]
    pub const fn assessment(&self) -> Option<&PrecisionAssessment> {
        self.assessment.as_ref()
    }
    /// Canonical UTF-8 JSON conforming to `analysis.json`, including one newline.
    #[must_use]
    pub const fn sidecar(&self) -> &TextArtifact {
        &self.sidecar
    }
    /// Take ownership of the checked artifacts without regenerating or serializing.
    #[must_use]
    pub fn into_parts(self) -> (AnalyzedArtifact, Option<PrecisionAssessment>, TextArtifact) {
        (self.analyzed, self.assessment, self.sidecar)
    }
}

/// An append would exceed the independent analysis serialization limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("analysis byte limit exceeded: attempted {observed} bytes, limit {limit}")]
pub struct AnalysisByteLimitExceeded {
    observed: u128,
    limit: usize,
}

impl AnalysisByteLimitExceeded {
    pub(crate) const fn new(observed: u128, limit: usize) -> Self {
        Self { observed, limit }
    }
    /// Size of the retained prefix plus the rejected append, not the eventual document size.
    #[must_use]
    pub const fn observed(&self) -> u128 {
        self.observed
    }
    /// Inclusive configured byte maximum.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }
}

/// Failure category for bounded analysis output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnalysisOutputFailureKind {
    /// The binding generation step failed before analysis output was produced.
    Generation,
    /// The precision operation failed while validating policy or assessing output.
    Precision,
    /// The serialized analysis output exceeded its configured byte limit.
    ByteLimit,
}

/// A failed analysis-output operation with its correlated report.
///
/// A sidecar-byte-limit failure retains the generated artifact for callers that
/// explicitly fall back to Rust-only output. It does not retain partial JSON or
/// publish either artifact.
#[derive(Debug)]
pub struct AnalysisOutputFailure {
    // Boxed so that `Result<_, AnalysisOutputFailure>` stays one pointer wide on every target.
    inner: Box<FailureData>,
}

#[derive(Debug)]
enum FailureData {
    Generation(GeneratedArtifactFailure),
    Precision(PrecisionFailure),
    ByteLimit(Box<ByteFailure>),
}

#[derive(Debug)]
struct ByteFailure {
    generated: crate::GeneratedArtifact,
    error: AnalysisByteLimitExceeded,
}

impl AnalysisOutputFailure {
    pub(crate) fn generation(failure: GeneratedArtifactFailure) -> Self {
        Self {
            inner: Box::new(FailureData::Generation(failure)),
        }
    }
    pub(crate) fn precision(failure: PrecisionFailure) -> Self {
        Self {
            inner: Box::new(FailureData::Precision(failure)),
        }
    }
    pub(crate) fn byte_limit(
        generated: crate::GeneratedArtifact,
        error: AnalysisByteLimitExceeded,
    ) -> Self {
        Self {
            inner: Box::new(FailureData::ByteLimit(Box::new(ByteFailure {
                generated,
                error,
            }))),
        }
    }
    /// Typed failure category; precision retains its more specific original code.
    #[must_use]
    pub const fn kind(&self) -> AnalysisOutputFailureKind {
        match *self.inner {
            FailureData::Generation(_) => AnalysisOutputFailureKind::Generation,
            FailureData::Precision(_) => AnalysisOutputFailureKind::Precision,
            FailureData::ByteLimit(_) => AnalysisOutputFailureKind::ByteLimit,
        }
    }
    /// Stable machine-readable failure code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match &*self.inner {
            FailureData::Generation(_) => "generation_failed",
            FailureData::Precision(failure) => failure.code(),
            FailureData::ByteLimit(_) => "analysis_byte_limit_exceeded",
        }
    }
    /// Ordinary report, preserving discovery completeness for policy/byte rejection.
    #[must_use]
    pub fn report(&self) -> &GenerationReport {
        match &*self.inner {
            FailureData::Generation(failure) => failure.report(),
            FailureData::Precision(failure) => failure.report(),
            FailureData::ByteLimit(failure) => &failure.generated.report,
        }
    }
    /// Generated Rust and its report, retained only when sidecar serialization
    /// exceeded its byte limit. Other failures do not return an artifact.
    #[must_use]
    pub const fn generated_artifact(&self) -> Option<&crate::GeneratedArtifact> {
        match &*self.inner {
            FailureData::ByteLimit(failure) => Some(&failure.generated),
            FailureData::Generation(_) | FailureData::Precision(_) => None,
        }
    }
    /// Existing typed generation error, including wall/RSS resource failures.
    #[must_use]
    pub fn generation_error(&self) -> Option<&PyBindgenError> {
        match &*self.inner {
            FailureData::Generation(failure) => Some(failure.error()),
            _ => None,
        }
    }
    /// Original precision rejection and its scoped explanations/assessment.
    #[must_use]
    pub const fn precision_failure(&self) -> Option<&PrecisionFailure> {
        match &*self.inner {
            FailureData::Precision(failure) => Some(failure),
            _ => None,
        }
    }
    /// Exact attempted append and limit for a byte-cap rejection.
    #[must_use]
    pub fn byte_limit_exceeded(&self) -> Option<&AnalysisByteLimitExceeded> {
        match &*self.inner {
            FailureData::ByteLimit(failure) => Some(&failure.error),
            _ => None,
        }
    }
}

impl Display for AnalysisOutputFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            FailureData::Generation(failure) => failure.fmt(formatter),
            FailureData::Precision(failure) => failure.fmt(formatter),
            FailureData::ByteLimit(failure) => failure.error.fmt(formatter),
        }
    }
}

impl error::Error for AnalysisOutputFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match &*self.inner {
            FailureData::Generation(failure) => Some(failure.error()),
            FailureData::Precision(failure) => Some(failure),
            FailureData::ByteLimit(failure) => Some(&failure.error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AnalysisOutputFailure;

    #[test]
    fn output_failure_is_one_pointer_wide() {
        // `clippy::result_large_err` rejected the unboxed failure on aarch64-apple-darwin.
        assert_eq!(
            size_of::<AnalysisOutputFailure>(),
            size_of::<usize>(),
            "the failure payload must stay boxed"
        );
    }
}
