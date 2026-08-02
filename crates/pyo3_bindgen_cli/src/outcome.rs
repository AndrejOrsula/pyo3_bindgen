//! Typed command and artifact-delivery outcomes for the CLI boundary.

use std::path::PathBuf;

/// Stable process exit classes used by the CLI executable.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitClass {
    /// The requested command completed successfully.
    Success = 0,
    /// The command failed before publishing a primary output.
    Failure = 1,
    /// Command-line parsing rejected the invocation.
    Usage = 2,
    /// A requested artifact was published, may have been published, or lost durability.
    PartialPublication = 3,
}

impl ExitClass {
    /// Return the stable numeric process status.
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Stable machine-readable category for a failed CLI operation.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationCode {
    /// Reusable arguments describe an invalid command combination.
    InvalidArguments,
    /// An artifact path was unsafe, ambiguous, or colliding.
    UnsafeArtifactPath,
    /// An artifact lock could not be acquired or initialized.
    ArtifactLockFailed,
    /// External input could not be read.
    InputReadFailed,
    /// External input exceeded its configured byte limit.
    InputLimitExceeded,
    /// External input was not valid JSON.
    InputParseFailed,
    /// External input violated the wire contract.
    InputContractFailed,
    /// Live Python module acquisition failed.
    ModuleParseFailed,
    /// Binding generation failed.
    GenerationFailed,
    /// Generated Rust could not be parsed or formatted.
    GeneratedRustParseFailed,
    /// Strict completeness rejected a best-effort discovery result.
    StrictCompletenessFailed,
    /// Warning policy rejected the generated result.
    WarningPolicyFailed,
    /// Existing output verification failed or found drift.
    OutputCheckFailed,
    /// A frozen artifact path failed pre-publication revalidation.
    ArtifactRevalidationFailed,
    /// Primary output publication failed before replacement.
    OutputWriteFailed,
    /// Primary output replacement may have partially occurred.
    OutputPublicationUncertain,
    /// Primary output was visible but its durability step failed.
    OutputDurabilityFailed,
    /// A report could not be serialized.
    ReportSerializationFailed,
    /// Report publication failed before replacement.
    ReportWriteFailed,
    /// Report replacement may have partially occurred.
    ReportPublicationUncertain,
    /// A report was visible but its durability step failed.
    ReportDurabilityFailed,
}

impl OperationCode {
    /// Return the stable textual code for logs and programmatic callers.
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
    /// Stable category for the failed operation.
    pub code: OperationCode,
    /// Human-readable diagnostic detail.
    pub message: String,
}

impl OperationFailure {
    pub(crate) fn new(code: OperationCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Primary failure plus independently typed cleanup or report failures.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFailure {
    /// Operation that caused the command to fail.
    pub primary: OperationFailure,
    /// Additional failures encountered while preserving diagnostics or cleanup state.
    pub related: Vec<OperationFailure>,
}

impl RunFailure {
    pub(crate) fn new(primary: OperationFailure) -> Self {
        Self {
            primary,
            related: Vec::new(),
        }
    }

    pub(crate) fn with_related(mut self, related: Option<OperationFailure>) -> Self {
        self.related.extend(related);
        self
    }

    /// Render the compatibility error message used by existing callers.
    pub fn message(&self) -> String {
        let mut message = self.primary.message.clone();
        for related in &self.related {
            message.push_str("\nAdditionally, ");
            message.push_str(&related.message);
        }
        message
    }
}

/// Kind of externally observable CLI delivery.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    /// Generated Rust written to a file.
    OutputFile,
    /// Generated Rust written to standard output.
    StandardOutput,
    /// JSON generation report written to a file.
    Report,
}

/// Durability guarantee associated with a visible delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryDurability {
    /// No filesystem durability operation applies, such as standard output or a read-only check.
    NotApplicable,
    /// The destination replacement and parent-directory synchronization succeeded.
    DirectorySynchronized,
    /// The platform cannot provide the supported parent-directory synchronization operation.
    PlatformUnsupported,
    /// Replacement became visible, but parent-directory synchronization failed.
    DirectorySyncFailed {
        /// Human-readable operating-system failure.
        message: String,
    },
}

/// Content identity and durability of a verified or visible delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryReceipt {
    /// Delivered artifact kind.
    pub kind: DeliveryKind,
    /// Frozen filesystem destination, absent for standard output.
    pub path: Option<PathBuf>,
    /// Stable content hash.
    pub hash: String,
    /// Exact content length in bytes.
    pub bytes: usize,
    /// Durability guarantee established for this delivery.
    pub durability: DeliveryDurability,
}

/// Complete known state of one requested delivery.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryState {
    /// This delivery was not requested.
    NotRequested,
    /// Delivery was requested but no replacement occurred.
    NotPublished {
        /// Requested artifact kind.
        kind: DeliveryKind,
        /// Frozen filesystem destination, absent for standard output.
        path: Option<PathBuf>,
    },
    /// Existing bytes were verified without publishing a replacement.
    Verified(DeliveryReceipt),
    /// A replacement or stream write became externally visible.
    Published(DeliveryReceipt),
    /// Delivery may have occurred, but the final visible state is not provable.
    PossiblyPublished {
        /// Artifact kind whose state is uncertain.
        kind: DeliveryKind,
        /// Intended filesystem destination, absent for standard output.
        path: Option<PathBuf>,
        /// Retained staged replacement path when the platform provides one.
        staged_path: Option<PathBuf>,
        /// Human-readable uncertainty detail.
        message: String,
    },
}

impl DeliveryState {
    pub(crate) fn pending(kind: DeliveryKind, path: Option<PathBuf>) -> Self {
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
                    )
            }
            Self::NotRequested | Self::NotPublished { .. } | Self::Verified(_) => false,
        }
    }
}

/// Typed output/report state retained on every command outcome.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunState {
    /// Primary generated-Rust delivery state.
    pub output: DeliveryState,
    /// Generation-report delivery state.
    pub report: DeliveryState,
}

impl RunState {
    pub(crate) fn new(output: DeliveryState, report: DeliveryState) -> Self {
        Self { output, report }
    }

    fn creates_partial_failure(&self) -> bool {
        self.output.creates_partial_failure(true) || self.report.creates_partial_failure(false)
    }
}

/// Total typed result of a CLI generation command.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// Every requested operation completed with an explicit delivery state.
    Success {
        /// Final output/report state.
        state: RunState,
    },
    /// The command failed without a primary or uncertain partial publication.
    Failure {
        /// Typed failure details.
        failure: RunFailure,
        /// Final output/report state.
        state: RunState,
    },
    /// The command failed after a primary output became visible or publication became uncertain.
    PartialSuccess {
        /// Typed failure details.
        failure: RunFailure,
        /// Final output/report state.
        state: RunState,
    },
}

impl RunOutcome {
    pub(crate) fn success(state: RunState) -> Self {
        Self::Success { state }
    }

    pub(crate) fn failed(failure: RunFailure, state: RunState) -> Self {
        if state.creates_partial_failure() {
            Self::PartialSuccess { failure, state }
        } else {
            Self::Failure { failure, state }
        }
    }

    /// Return the stable process exit class without inspecting diagnostic prose.
    pub const fn exit_class(&self) -> ExitClass {
        match self {
            Self::Success { .. } => ExitClass::Success,
            Self::Failure { .. } => ExitClass::Failure,
            Self::PartialSuccess { .. } => ExitClass::PartialPublication,
        }
    }

    /// Return the typed final delivery state.
    pub const fn state(&self) -> &RunState {
        match self {
            Self::Success { state }
            | Self::Failure { state, .. }
            | Self::PartialSuccess { state, .. } => state,
        }
    }

    /// Return typed failure details, if the command failed.
    pub const fn failure(&self) -> Option<&RunFailure> {
        match self {
            Self::Success { .. } => None,
            Self::Failure { failure, .. } | Self::PartialSuccess { failure, .. } => Some(failure),
        }
    }

    /// Convert to the legacy reusable result while preserving existing prose.
    pub fn into_legacy_result(self) -> Result<(), String> {
        match self {
            Self::Success { .. } => Ok(()),
            Self::Failure { failure, .. } | Self::PartialSuccess { failure, .. } => {
                Err(failure.message())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_state() -> RunState {
        RunState::new(
            DeliveryState::pending(DeliveryKind::OutputFile, Some("bindings.rs".into())),
            DeliveryState::pending(DeliveryKind::Report, Some("report.json".into())),
        )
    }

    fn failure() -> RunFailure {
        RunFailure::new(OperationFailure::new(
            OperationCode::OutputWriteFailed,
            "output failed",
        ))
    }

    #[test]
    fn stable_exit_codes_are_explicit() {
        assert_eq!(ExitClass::Success.code(), 0);
        assert_eq!(ExitClass::Failure.code(), 1);
        assert_eq!(ExitClass::Usage.code(), 2);
        assert_eq!(ExitClass::PartialPublication.code(), 3);
    }

    #[test]
    fn successful_failure_report_does_not_turn_primary_failure_into_partial_success() {
        let mut state = pending_state();
        state.report = DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::Report,
            path: Some("report.json".into()),
            hash: "fnv1a64:0".to_owned(),
            bytes: 2,
            durability: DeliveryDurability::DirectorySynchronized,
        });

        assert!(matches!(
            RunOutcome::failed(failure(), state),
            RunOutcome::Failure { .. }
        ));
    }

    #[test]
    fn visible_output_or_uncertain_report_produces_partial_exit() {
        let mut visible_output = pending_state();
        visible_output.output = DeliveryState::Published(DeliveryReceipt {
            kind: DeliveryKind::OutputFile,
            path: Some("bindings.rs".into()),
            hash: "fnv1a64:0".to_owned(),
            bytes: 1,
            durability: DeliveryDurability::DirectorySynchronized,
        });
        assert_eq!(
            RunOutcome::failed(failure(), visible_output).exit_class(),
            ExitClass::PartialPublication
        );

        let mut uncertain_report = pending_state();
        uncertain_report.report = DeliveryState::PossiblyPublished {
            kind: DeliveryKind::Report,
            path: Some("report.json".into()),
            staged_path: Some("report.tmp".into()),
            message: "uncertain".to_owned(),
        };
        assert_eq!(
            RunOutcome::failed(failure(), uncertain_report).exit_class(),
            ExitClass::PartialPublication
        );
    }
}
