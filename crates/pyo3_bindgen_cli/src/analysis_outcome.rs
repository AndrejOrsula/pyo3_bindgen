//! Rich command results with an explicit conversion to the retained legacy identity.

use crate::{ExitClass, OperationCode, OperationFailure, RunOutcome, RunState};
use pyo3_bindgen::ArtifactUpdate;
use pyo3_bindgen::publication::{
    AnalysisDeliveryState, AnalysisOperationCode, AnalysisOperationFailure, AnalysisOutcome,
    Outcome, SemanticDeliveryState, SemanticOperationCode, SemanticOperationFailure,
    SemanticOutcome,
};

/// Stable operation categories for process analysis and precision controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CliOperationCode {
    /// Failure reported by an analysis or Rust-output operation, including delivery.
    Publication(AnalysisOperationCode),
    /// Failure reported by a semantic operation, including artifact delivery.
    SemanticPublication(SemanticOperationCode),
    /// The requested precision policy is invalid.
    InvalidPrecisionPolicy,
    /// The selected precision policy produced no selected members.
    PrecisionEmptySelection,
    /// The selected precision policy exceeded its configured limit.
    PrecisionLimitExceeded,
    /// Analysis input exceeded its configured byte limit.
    AnalysisByteLimitExceeded,
}

impl CliOperationCode {
    /// Stable machine-readable category name for this failure.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Publication(code) => code.as_str(),
            Self::SemanticPublication(code) => code.as_str(),
            Self::InvalidPrecisionPolicy => "invalid_precision_policy",
            Self::PrecisionEmptySelection => "precision_empty_selection",
            Self::PrecisionLimitExceeded => "precision_limit_exceeded",
            Self::AnalysisByteLimitExceeded => "analysis_byte_limit_exceeded",
        }
    }

    /// Compatibility category; richer identity remains available through this type.
    #[must_use]
    pub const fn legacy_code(self) -> OperationCode {
        match self {
            Self::Publication(code) => code.legacy_code(),
            Self::SemanticPublication(code) => code.legacy_code(),
            Self::InvalidPrecisionPolicy | Self::PrecisionEmptySelection => {
                OperationCode::InvalidArguments
            }
            Self::PrecisionLimitExceeded | Self::AnalysisByteLimitExceeded => {
                OperationCode::GenerationFailed
            }
        }
    }
}

impl From<OperationCode> for CliOperationCode {
    fn from(code: OperationCode) -> Self {
        Self::Publication(AnalysisOperationCode::Operation(code))
    }
}

/// One failure with a stable category and human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct CliOperationFailure {
    code: CliOperationCode,
    message: String,
}

impl CliOperationFailure {
    pub(crate) fn semantic_publication(&self) -> SemanticOperationFailure {
        match self.code {
            CliOperationCode::SemanticPublication(code) => {
                SemanticOperationFailure::new(code, self.message.clone())
            }
            CliOperationCode::Publication(code) => SemanticOperationFailure::new(
                SemanticOperationCode::Analysis(code),
                self.message.clone(),
            ),
            _ => self.legacy().into(),
        }
    }
    pub(crate) fn new(code: CliOperationCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    /// The stable category for this failure.
    #[must_use]
    pub const fn code(&self) -> CliOperationCode {
        self.code
    }
    /// Human-readable explanation for this failure.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
    pub(crate) fn legacy(&self) -> OperationFailure {
        OperationFailure::new(self.code.legacy_code(), self.message.clone())
    }
    pub(crate) fn publication(&self) -> AnalysisOperationFailure {
        match self.code {
            CliOperationCode::Publication(code) => {
                AnalysisOperationFailure::new(code, self.message.clone())
            }
            _ => self.legacy().into(),
        }
    }
}

impl From<OperationFailure> for CliOperationFailure {
    fn from(value: OperationFailure) -> Self {
        Self::new(value.code.into(), value.message)
    }
}
impl From<AnalysisOperationFailure> for CliOperationFailure {
    fn from(value: AnalysisOperationFailure) -> Self {
        Self::new(CliOperationCode::Publication(value.code()), value.message())
    }
}

impl From<SemanticOperationFailure> for CliOperationFailure {
    fn from(value: SemanticOperationFailure) -> Self {
        Self::new(
            CliOperationCode::SemanticPublication(value.code()),
            value.message(),
        )
    }
}

/// Ordered primary and recovery failures with analysis-specific codes retained.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct CliRunFailure {
    primary: CliOperationFailure,
    related: Vec<CliOperationFailure>,
}

impl CliRunFailure {
    /// The primary failure that determined the run's exit classification.
    #[must_use = "Inspect the primary failure."]
    pub const fn primary(&self) -> &CliOperationFailure {
        &self.primary
    }
    /// Recovery or follow-up failures, in occurrence order.
    #[must_use = "Inspect recovery and follow-up failures."]
    pub fn related(&self) -> &[CliOperationFailure] {
        &self.related
    }
    /// Primary message followed by each related failure message.
    #[must_use]
    pub fn message(&self) -> String {
        let mut message = self.primary.message.clone();
        for related in &self.related {
            message.push_str("\nAdditionally, ");
            message.push_str(related.message());
        }
        message
    }
}

/// Facade-derived delivery evidence plus process analysis/precision failure categories.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct CliOutcome {
    inner: Box<OutcomeData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutcomeData {
    legacy: RunOutcome,
    analysis: AnalysisDeliveryState,
    semantic: SemanticDeliveryState,
    output_update: Option<ArtifactUpdate>,
    failure: Option<CliRunFailure>,
}

impl From<Outcome> for CliOutcome {
    fn from(outcome: Outcome) -> Self {
        let failure = outcome.failure().map(|failure| CliRunFailure {
            primary: failure.primary.clone().into(),
            related: failure.related.iter().cloned().map(Into::into).collect(),
        });
        let output_update = outcome.output_update();
        Self {
            inner: Box::new(OutcomeData {
                legacy: outcome.into(),
                analysis: AnalysisDeliveryState::NotRequested,
                semantic: SemanticDeliveryState::NotRequested,
                output_update,
                failure,
            }),
        }
    }
}

impl From<AnalysisOutcome> for CliOutcome {
    fn from(outcome: AnalysisOutcome) -> Self {
        let failure = outcome.failure().map(|failure| CliRunFailure {
            primary: failure.primary().clone().into(),
            related: failure.related().iter().cloned().map(Into::into).collect(),
        });
        let analysis = outcome.analysis_delivery().clone();
        let output_update = outcome.output_update();
        Self {
            inner: Box::new(OutcomeData {
                legacy: outcome.into_legacy_outcome(),
                analysis,
                semantic: SemanticDeliveryState::NotRequested,
                output_update,
                failure,
            }),
        }
    }
}

impl CliOutcome {
    /// Final delivery evidence for the semantic manifest.
    #[must_use]
    pub fn semantic_delivery(&self) -> &SemanticDeliveryState {
        &self.inner.semantic
    }
    // Only replace the process category of the exact failure passed to the facade.
    // The facade remains authoritative for ordering, delivery and exit classification.
    pub(crate) fn with_primary(mut self, primary: CliOperationFailure) -> Self {
        let failure = self
            .inner
            .failure
            .as_mut()
            .expect("facade retained the caller's failure");
        debug_assert_eq!(
            failure.primary.legacy(),
            primary.legacy(),
            "replacement failure must preserve the facade legacy failure"
        );
        failure.primary = primary;
        self
    }
    /// Stable process exit classification.
    #[must_use]
    pub fn exit_class(&self) -> ExitClass {
        ExitClass::from(&self.inner.legacy)
    }
    /// Generation correlation, or `unavailable` before generation establishes it.
    #[must_use]
    pub fn operation_id(&self) -> &str {
        self.inner.legacy.operation_id()
    }
    /// Ordered primary and related failures, if any.
    #[must_use]
    pub fn failure(&self) -> Option<&CliRunFailure> {
        self.inner.failure.as_ref()
    }
    /// Legacy Rust output and report delivery state.
    #[must_use]
    pub fn state(&self) -> &RunState {
        self.inner.legacy.state()
    }
    /// Final delivery evidence for the analysis sidecar.
    #[must_use]
    pub fn analysis_delivery(&self) -> &AnalysisDeliveryState {
        &self.inner.analysis
    }
    /// Rust output update when known; consult failure state for synchronization errors.
    #[must_use]
    pub fn output_update(&self) -> Option<ArtifactUpdate> {
        self.inner.output_update
    }
    /// Keep exit class and existing receipts; omit the extra receipt and reduce new codes.
    pub fn into_legacy_outcome(self) -> RunOutcome {
        self.inner.legacy
    }
}

impl From<SemanticOutcome> for CliOutcome {
    fn from(outcome: SemanticOutcome) -> Self {
        let failure = outcome.failure().map(|failure| CliRunFailure {
            primary: failure.primary().clone().into(),
            related: failure.related().iter().cloned().map(Into::into).collect(),
        });
        let analysis = outcome.analysis_delivery().clone();
        let semantic = outcome.semantic_delivery().clone();
        let output_update = outcome.output_update();
        Self {
            inner: Box::new(OutcomeData {
                legacy: outcome.into_legacy_outcome(),
                analysis,
                semantic,
                output_update,
                failure,
            }),
        }
    }
}
