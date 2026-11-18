//! Typed publication outcomes: operation failures and delivery state.

use std::path::PathBuf;

/// Stable machine-readable category for a publication or command operation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationCode {
    InvalidArguments,
    UnsafeArtifactPath,
    ArtifactLockFailed,
    InputReadFailed,
    InputLimitExceeded,
    InputParseFailed,
    InputContractFailed,
    ModuleParseFailed,
    GenerationFailed,
    GeneratedRustParseFailed,
    StrictCompletenessFailed,
    WarningPolicyFailed,
    OutputCheckFailed,
    ArtifactRevalidationFailed,
    OutputWriteFailed,
    OutputPublicationUncertain,
    OutputDurabilityFailed,
    ReportSerializationFailed,
    ReportWriteFailed,
    ReportPublicationUncertain,
    ReportDurabilityFailed,
}

impl OperationCode {
    #[doc(hidden)]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArguments => "invalid_arguments",
            Self::UnsafeArtifactPath => "unsafe_artifact_path",
            Self::ArtifactLockFailed => "artifact_lock_failed",
            Self::InputReadFailed => "input_read_failed",
            Self::InputLimitExceeded => "input_limit_exceeded",
            Self::InputParseFailed => "input_parse_failed",
            Self::InputContractFailed => "input_contract_failed",
            Self::ModuleParseFailed => "module_parse_failed",
            Self::GenerationFailed => "generation_failed",
            Self::GeneratedRustParseFailed => "generated_rust_parse_failed",
            Self::StrictCompletenessFailed => "strict_completeness_failed",
            Self::WarningPolicyFailed => "warning_policy_failed",
            Self::OutputCheckFailed => "output_check_failed",
            Self::ArtifactRevalidationFailed => "artifact_revalidation_failed",
            Self::OutputWriteFailed => "output_write_failed",
            Self::OutputPublicationUncertain => "output_publication_uncertain",
            Self::OutputDurabilityFailed => "output_durability_failed",
            Self::ReportSerializationFailed => "report_serialization_failed",
            Self::ReportWriteFailed => "report_write_failed",
            Self::ReportPublicationUncertain => "report_publication_uncertain",
            Self::ReportDurabilityFailed => "report_durability_failed",
        }
    }
}

/// One typed operation failure.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationFailure {
    pub code: OperationCode,
    pub message: String,
}

impl OperationFailure {
    #[doc(hidden)]
    pub fn new(code: OperationCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Primary failure plus report/recovery failures.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFailure {
    pub primary: OperationFailure,
    pub related: Vec<OperationFailure>,
}

impl RunFailure {
    #[doc(hidden)]
    #[must_use]
    pub fn new(primary: OperationFailure) -> Self {
        Self {
            primary,
            related: Vec::new(),
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_related(mut self, related: Option<OperationFailure>) -> Self {
        self.related.extend(related);
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn message(&self) -> String {
        let mut message = self.primary.message.clone();
        for related in &self.related {
            message.push_str("\nAdditionally, ");
            message.push_str(&related.message);
        }
        message
    }
}

/// Kind of externally visible delivery.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    OutputFile,
    StandardOutput,
    Report,
}

/// Durability guarantee associated with a visible delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryDurability {
    NotApplicable,
    DirectorySynchronized,
    PlatformUnsupported,
    DirectorySyncFailed { message: String },
}

impl DeliveryDurability {
    pub(super) const fn as_str(&self) -> &'static str {
        match self {
            Self::NotApplicable => "not_applicable",
            Self::DirectorySynchronized => "directory_synchronized",
            Self::PlatformUnsupported => "platform_unsupported",
            Self::DirectorySyncFailed { .. } => "directory_sync_failed",
        }
    }
}

/// Content identity and durability of a verified or visible delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryReceipt {
    pub kind: DeliveryKind,
    pub path: Option<PathBuf>,
    pub hash: String,
    pub bytes: usize,
    pub durability: DeliveryDurability,
}

/// Complete known state of one requested delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryState {
    NotRequested,
    NotPublished {
        kind: DeliveryKind,
        path: Option<PathBuf>,
    },
    Verified(DeliveryReceipt),
    Published(DeliveryReceipt),
    PossiblyPublished {
        kind: DeliveryKind,
        path: Option<PathBuf>,
        staged_path: Option<PathBuf>,
        message: String,
    },
}

impl DeliveryState {
    #[doc(hidden)]
    #[must_use]
    pub fn pending(kind: DeliveryKind, path: Option<PathBuf>) -> Self {
        Self::NotPublished { kind, path }
    }

    fn creates_partial_failure(&self, primary_output: bool) -> bool {
        match self {
            Self::PossiblyPublished { .. } => true,
            Self::Published(receipt) => {
                primary_output
                    || matches!(
                        receipt.durability,
                        DeliveryDurability::DirectorySyncFailed { .. }
                            | DeliveryDurability::PlatformUnsupported
                    )
            }
            Self::NotRequested | Self::NotPublished { .. } | Self::Verified(_) => false,
        }
    }
}

/// Typed output/report state retained on a command outcome.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    pub output: DeliveryState,
    pub report: DeliveryState,
    operation_id: String,
}

impl RunState {
    #[doc(hidden)]
    #[must_use]
    pub fn new(output: DeliveryState, report: DeliveryState) -> Self {
        Self {
            output,
            report,
            operation_id: "unavailable".to_owned(),
        }
    }

    #[doc(hidden)]
    pub fn set_operation_id(&mut self, operation_id: Option<&str>) {
        operation_id
            .unwrap_or("unavailable")
            .clone_into(&mut self.operation_id);
    }

    #[doc(hidden)]
    #[must_use]
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    fn creates_partial_failure(&self) -> bool {
        self.output.creates_partial_failure(true) || self.report.creates_partial_failure(false)
    }
}

/// Total typed result of a command publication.
#[doc(hidden)]
#[must_use = "publication outcomes carry delivery state and failures"]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Success {
        state: RunState,
    },
    Failure {
        failure: RunFailure,
        state: RunState,
    },
    PartialSuccess {
        failure: RunFailure,
        state: RunState,
    },
}

impl RunOutcome {
    #[doc(hidden)]
    pub fn success(state: RunState) -> Self {
        Self::Success { state }
    }

    #[doc(hidden)]
    pub fn failed(failure: RunFailure, state: RunState) -> Self {
        if state.creates_partial_failure() {
            Self::PartialSuccess { failure, state }
        } else {
            Self::Failure { failure, state }
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn state(&self) -> &RunState {
        match self {
            Self::Success { state }
            | Self::Failure { state, .. }
            | Self::PartialSuccess { state, .. } => state,
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn operation_id(&self) -> &str {
        self.state().operation_id()
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn failure(&self) -> Option<&RunFailure> {
        match self {
            Self::Success { .. } => None,
            Self::Failure { failure, .. } | Self::PartialSuccess { failure, .. } => Some(failure),
        }
    }

    #[doc(hidden)]
    pub fn into_legacy_result(self) -> Result<(), String> {
        match self {
            Self::Success { .. } => Ok(()),
            Self::Failure { failure, .. } | Self::PartialSuccess { failure, .. } => {
                Err(failure.message())
            }
        }
    }
}
