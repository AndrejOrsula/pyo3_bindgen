//! Engine-owned artifact publication.
//!
//! This module is the single coordination boundary for filesystem artifacts. Callers choose
//! a policy and provide paths; identity, locks, revalidation, replacement, durability, report
//! delivery, and typed outcomes stay here.
//!
//! Direct platform calls provide stable file identities and cross-process locks where the
//! standard library exposes neither; each unsafe call documents its local safety conditions.

use super::identity::{self, ArtifactPath, ArtifactPathKind, ArtifactPaths};
use super::lock_set::ArtifactLockSet;
use crate::artifact::{
    ArtifactDurability, ArtifactStatus, ArtifactUpdate, ArtifactWriteFailure, RustArtifact,
    TextArtifact,
};
use crate::report::GenerationReport;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Stable process exit classes used by the command-facing publication boundary.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitClass {
    Success = 0,
    Failure = 1,
    Usage = 2,
    PartialPublication = 3,
}

impl ExitClass {
    #[doc(hidden)]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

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
    pub const fn exit_class(&self) -> ExitClass {
        match self {
            Self::Success { .. } => ExitClass::Success,
            Self::Failure { failure, .. }
                if matches!(failure.primary.code, OperationCode::InvalidArguments) =>
            {
                ExitClass::Usage
            }
            Self::Failure { .. } => ExitClass::Failure,
            Self::PartialSuccess { .. } => ExitClass::PartialPublication,
        }
    }

    #[doc(hidden)]
    pub const fn state(&self) -> &RunState {
        match self {
            Self::Success { state }
            | Self::Failure { state, .. }
            | Self::PartialSuccess { state, .. } => state,
        }
    }

    #[doc(hidden)]
    pub fn operation_id(&self) -> &str {
        self.state().operation_id()
    }

    #[doc(hidden)]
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

/// Explicit caller policy for the shared publication interface.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationPolicy {
    Cli,
    Codegen,
}

impl PublicationPolicy {
    #[doc(hidden)]
    pub const fn cli() -> Self {
        Self::Cli
    }

    #[doc(hidden)]
    pub const fn codegen() -> Self {
        Self::Codegen
    }
}

/// A planned, identity-frozen publication request.
#[doc(hidden)]
#[derive(Debug)]
pub struct PublicationPlan {
    pub(super) policy: PublicationPolicy,
    pub(super) paths: ArtifactPaths,
}

impl PublicationPlan {
    #[doc(hidden)]
    pub fn snapshot(
        policy: PublicationPolicy,
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
    ) -> Result<Self, String> {
        if matches!(policy, PublicationPolicy::Codegen)
            && (ir.is_some() || output.is_none() || report.is_some())
        {
            return Err(
                "Codegen publication requires exactly one output path and no IR or report path"
                    .to_owned(),
            );
        }
        Ok(Self {
            policy,
            paths: ArtifactPaths::snapshot(ir, output, report)?,
        })
    }

    #[doc(hidden)]
    pub fn targets(&self) -> PublicationTargets<'_> {
        PublicationTargets::from_paths(&self.paths)
    }

    #[doc(hidden)]
    pub fn acquire(self) -> Result<PublicationSession, String> {
        let locks = ArtifactLockSet::acquire(&self.paths)?;
        Ok(PublicationSession {
            policy: self.policy,
            paths: self.paths,
            operation_id: None,
            _locks: locks,
        })
    }
}

/// An identity-frozen publication request with its ordered locks held.
#[doc(hidden)]
#[derive(Debug)]
pub struct PublicationSession {
    policy: PublicationPolicy,
    pub(super) paths: ArtifactPaths,
    pub(super) operation_id: Option<String>,
    _locks: ArtifactLockSet,
}

impl PublicationSession {
    #[doc(hidden)]
    pub fn set_operation_id(&mut self, operation_id: Option<&str>) {
        self.operation_id = operation_id.map(str::to_owned);
    }

    #[doc(hidden)]
    pub const fn policy(&self) -> PublicationPolicy {
        self.policy
    }

    #[doc(hidden)]
    pub fn targets(&self) -> PublicationTargets<'_> {
        PublicationTargets::from_paths(&self.paths)
    }

    #[doc(hidden)]
    pub fn revalidate(&self) -> Result<(), String> {
        let result = self.paths.revalidate();
        let targets = self.targets();
        let target_count = usize::from(targets.ir().is_some())
            + usize::from(targets.output().is_some())
            + usize::from(targets.report().is_some())
            + usize::from(targets.analysis().is_some())
            + usize::from(targets.semantic().is_some());
        tracing::debug!(
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_count,
            result = if result.is_ok() { "ok" } else { "failed" },
            "artifact targets revalidated"
        );
        result
    }

    #[doc(hidden)]
    pub fn open_ir(&self) -> Result<File, IrArtifactOpenError> {
        let Some(path) = self.paths.ir.as_ref() else {
            return Err(IrArtifactOpenError::NoPath);
        };
        if path.snapshot_pin.is_some() {
            // The retained snapshot handle pins the snapshotted inode, so an identity match
            // below cannot be a reused inode. Compare the resolved path, whose identity the
            // snapshot recorded, first so a replacement there (such as a FIFO or device) is
            // not even opened. Windows identity references do not follow a final symlink, so
            // the absolute path would name the link itself; the opened-handle check below
            // still rejects a retargeted final symlink.
            let current_identity = identity::current_file_identity(path.resolved())
                .map_err(IrArtifactOpenError::Revalidation)?;
            if path.snapshot_file_identity != current_identity {
                return Err(IrArtifactOpenError::Revalidation(format!(
                    "{} path {} changed identity during generation",
                    path.argument,
                    path.absolute().display()
                )));
            }
        }
        // Every caller gets a fresh, independent open file description (its own offset),
        // opened without blocking and checked against the snapshot identity.
        open_ir_artifact_file_inner(path, false)
    }

    /// Open the snapshotted input as regular text, rejecting final symlinks and FIFOs.
    ///
    /// # Errors
    ///
    /// The error reports invalid publication state or a filesystem revalidation failure.
    pub fn open_text_input(&self) -> Result<File, IrArtifactOpenError> {
        let Some(path) = self.paths.ir.as_ref() else {
            return Err(IrArtifactOpenError::Revalidation(
                "publication request has no input path".to_owned(),
            ));
        };
        open_ir_artifact_file_inner(path, true)
    }

    #[doc(hidden)]
    pub fn check_output(&self, artifact: &RustArtifact) -> Result<ArtifactStatus, String> {
        self.check_text_output(artifact.as_text())
    }

    #[doc(hidden)]
    pub fn check_text_output(&self, artifact: &TextArtifact) -> Result<ArtifactStatus, String> {
        self.revalidate()?;
        let output = self
            .paths
            .output
            .as_ref()
            .ok_or_else(|| "publication request has no output path".to_owned())?;
        artifact
            .check(output.resolved())
            .map_err(|error| error.to_string())
    }

    #[doc(hidden)]
    pub fn publish_output(&self, artifact: &RustArtifact) -> PublicationAttempt {
        self.publish_text_output(artifact.as_text())
    }

    #[doc(hidden)]
    pub fn publish_text_output(&self, artifact: &TextArtifact) -> PublicationAttempt {
        let span = tracing::info_span!(
            "pyo3_bindgen.publication.output",
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = "output_file",
        );
        let _entered = span.enter();
        let Some(output) = self.paths.output.as_ref() else {
            return PublicationAttempt::failure(
                DeliveryKind::OutputFile,
                None,
                OperationCode::OutputWriteFailed,
                "publication request has no output path",
            );
        };
        if let Err(error) = self.revalidate() {
            return PublicationAttempt {
                delivery: DeliveryState::pending(
                    DeliveryKind::OutputFile,
                    Some(output.resolved().to_owned()),
                ),
                failure: Some(OperationFailure::new(
                    OperationCode::ArtifactRevalidationFailed,
                    error,
                )),
            };
        }
        let write_result = write_output_artifact(artifact, output.resolved());
        let attempt = output_attempt(
            self.policy,
            output.resolved(),
            artifact,
            write_result,
            OperationCode::OutputWriteFailed,
            OperationCode::OutputPublicationUncertain,
            OperationCode::OutputDurabilityFailed,
        );
        if let DeliveryState::Published(receipt) = &attempt.delivery {
            tracing::info!(
                operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
                target_kind = "output_file",
                outcome = if attempt.failure.is_none() {
                    "published"
                } else {
                    "partially_published"
                },
                bytes = receipt.bytes,
                hash = receipt.hash.as_str(),
                durability = receipt.durability.as_str(),
                "output publication completed"
            );
        }
        attempt
    }

    /// Deliver current bytes without replacement, or publish through the ordinary writer.
    /// The locks remain held across comparison, synchronization, and delivery.
    #[doc(hidden)]
    pub fn publish_output_if_changed(
        &self,
        artifact: &RustArtifact,
    ) -> (PublicationAttempt, Option<ArtifactUpdate>) {
        self.publish_text_output_if_changed(artifact.as_text())
    }

    /// Apply the same conditional output policy to exact text bytes.
    #[doc(hidden)]
    pub fn publish_text_output_if_changed(
        &self,
        artifact: &TextArtifact,
    ) -> (PublicationAttempt, Option<ArtifactUpdate>) {
        let Some(output) = self.paths.output.as_ref() else {
            return (self.publish_text_output(artifact), None);
        };
        let path = output.resolved();
        let rejected = |code, message: String| {
            (
                PublicationAttempt::failure(
                    DeliveryKind::OutputFile,
                    Some(path.to_owned()),
                    code,
                    message,
                ),
                None,
            )
        };
        if let Err(error) = self.revalidate() {
            return rejected(OperationCode::ArtifactRevalidationFailed, error);
        }
        let mut file = match crate::artifact::open_regular_file(path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let attempt = self.publish_text_output(artifact);
                let update = matches!(attempt.delivery, DeliveryState::Published(_))
                    .then_some(ArtifactUpdate::Replaced);
                return (attempt, update);
            }
            Err(error) => return rejected(OperationCode::OutputCheckFailed, error.to_string()),
        };
        if let Err(error) = self.revalidate_output_handle(&file, path) {
            return rejected(OperationCode::ArtifactRevalidationFailed, error);
        }
        let current = match crate::artifact::file_matches(&mut file, artifact.bytes()) {
            Ok(current) => current,
            Err(error) => return rejected(OperationCode::OutputCheckFailed, error.to_string()),
        };
        if let Err(error) = self.revalidate_output_handle(&file, path) {
            return rejected(OperationCode::ArtifactRevalidationFailed, error);
        }
        if !current {
            drop(file);
            let attempt = self.publish_text_output(artifact);
            let update = matches!(attempt.delivery, DeliveryState::Published(_))
                .then_some(ArtifactUpdate::Replaced);
            return (attempt, update);
        }
        let result = synchronize_unchanged_output_artifact(&file, path);
        if let Err(error) = self.revalidate_output_handle(&file, path) {
            return rejected(OperationCode::ArtifactRevalidationFailed, error);
        }
        let attempt = output_attempt_for_update(
            self.policy,
            path,
            artifact,
            result,
            OperationCode::OutputWriteFailed,
            OperationCode::OutputPublicationUncertain,
            OperationCode::OutputDurabilityFailed,
            ArtifactUpdate::Unchanged,
        );
        tracing::info!(
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = "output_file",
            outcome = "unchanged",
            accepted = matches!(attempt.delivery, DeliveryState::Published(_)),
            successful = attempt.failure.is_none(),
            bytes = artifact.len(),
            hash = artifact.hash(),
            "unchanged output synchronization completed"
        );
        (attempt, Some(ArtifactUpdate::Unchanged))
    }

    fn revalidate_output_handle(&self, file: &File, path: &Path) -> Result<(), String> {
        self.revalidate()?;
        let opened = identity::opened_file_identity(file, path)?;
        if identity::existing_file_identity(path)?.as_ref() != Some(&opened) {
            return Err(format!(
                "Output {} changed file identity during comparison",
                path.display()
            ));
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn publish_report(&self, report: &GenerationReport) -> ReportWriteAttempt {
        self.publish_report_with_recovery(report, false)
    }

    #[doc(hidden)]
    pub fn publish_report_recovery(&self, report: &GenerationReport) -> ReportWriteAttempt {
        self.publish_report_with_recovery(report, true)
    }

    fn publish_report_with_recovery(
        &self,
        report: &GenerationReport,
        recovery: bool,
    ) -> ReportWriteAttempt {
        let attempt = publish_report_inner(self.policy, &self.paths, report, recovery);
        tracing::info!(
            operation_id = self.operation_id.as_deref().unwrap_or("unavailable"),
            target_kind = "report",
            recovery,
            result = if attempt.failure.is_none() {
                "published"
            } else {
                "failed"
            },
            "report delivery completed"
        );
        attempt
    }
}

/// Read-only descriptors for the exact targets captured by a publication plan or session.
///
/// Descriptors expose paths for diagnostics and delivery metadata, but do not expose the
/// identity snapshot used by publication operations and cannot be supplied to those operations.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicationTarget<'a> {
    kind: ArtifactPathKind,
    absolute: &'a Path,
    resolved: &'a Path,
    was_present_at_snapshot: bool,
}

impl<'a> PublicationTarget<'a> {
    #[doc(hidden)]
    pub const fn kind(self) -> ArtifactPathKind {
        self.kind
    }

    /// The absolute spelling captured from the caller's request.
    #[doc(hidden)]
    pub const fn requested_path(&self) -> &'a Path {
        self.absolute
    }

    /// The identity-resolved path used for delivery metadata.
    #[doc(hidden)]
    pub const fn path(&self) -> &'a Path {
        self.resolved
    }

    #[doc(hidden)]
    pub const fn was_present_at_snapshot(&self) -> bool {
        self.was_present_at_snapshot
    }
}

/// The exact, typed target set owned by one publication request.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicationTargets<'a> {
    ir: Option<PublicationTarget<'a>>,
    output: Option<PublicationTarget<'a>>,
    report: Option<PublicationTarget<'a>>,
    analysis: Option<&'a Path>,
    semantic: Option<&'a Path>,
}

impl<'a> PublicationTargets<'a> {
    fn from_paths(paths: &'a ArtifactPaths) -> Self {
        Self {
            ir: paths.ir.as_ref().map(PublicationTarget::from_path),
            output: paths.output.as_ref().map(PublicationTarget::from_path),
            report: paths.report.as_ref().map(PublicationTarget::from_path),
            analysis: paths.analysis.as_ref().map(ArtifactPath::resolved),
            semantic: paths.semantic.as_ref().map(ArtifactPath::resolved),
        }
    }

    #[doc(hidden)]
    pub const fn ir(self) -> Option<PublicationTarget<'a>> {
        self.ir
    }

    #[doc(hidden)]
    pub const fn output(self) -> Option<PublicationTarget<'a>> {
        self.output
    }

    #[doc(hidden)]
    pub const fn report(self) -> Option<PublicationTarget<'a>> {
        self.report
    }

    /// The frozen analysis destination, with the same write-path policy as Rust/report targets.
    pub const fn analysis(self) -> Option<&'a Path> {
        self.analysis
    }

    /// The frozen semantic-manifest destination under the complete write-path policy.
    pub const fn semantic(self) -> Option<&'a Path> {
        self.semantic
    }
}

impl<'a> PublicationTarget<'a> {
    fn from_path(path: &'a ArtifactPath) -> Self {
        Self {
            kind: path.kind,
            absolute: &path.absolute,
            resolved: &path.resolved,
            was_present_at_snapshot: path.snapshot_file_identity.is_some(),
        }
    }
}

/// Result of one output or report publication attempt.
#[doc(hidden)]
#[must_use = "publication attempts carry delivery state and failures"]
#[derive(Debug)]
pub struct PublicationAttempt {
    pub delivery: DeliveryState,
    pub failure: Option<OperationFailure>,
}

impl PublicationAttempt {
    fn failure(
        kind: DeliveryKind,
        path: Option<PathBuf>,
        code: OperationCode,
        message: impl Into<String>,
    ) -> Self {
        Self {
            delivery: DeliveryState::pending(kind, path),
            failure: Some(OperationFailure::new(code, message)),
        }
    }
}

/// Detailed report-delivery result retained by the CLI and build adapters.
#[doc(hidden)]
pub type ReportWriteAttempt = PublicationAttempt;

/// Input-file open failure that distinguishes transport errors from identity races.
#[doc(hidden)]
#[derive(Debug)]
pub enum IrArtifactOpenError {
    NoPath,
    Read(io::Error),
    Revalidation(String),
}

impl fmt::Display for IrArtifactOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPath => formatter.write_str("publication request has no IR path"),
            Self::Read(error) => error.fmt(formatter),
            Self::Revalidation(error) => formatter.write_str(error),
        }
    }
}

impl std::error::Error for IrArtifactOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NoPath | Self::Revalidation(_) => None,
            Self::Read(error) => Some(error),
        }
    }
}

/// Open the IR path and prove that the opened regular file is the snapshotted file.
#[doc(hidden)]
fn open_ir_artifact_file_inner(
    path: &ArtifactPath,
    regular_text: bool,
) -> Result<File, IrArtifactOpenError> {
    let file = if regular_text {
        crate::artifact::open_regular_file(path.absolute(), false)
    } else {
        identity::open_ir_path_nonblocking(path.absolute())
    }
    .map_err(|error| {
        if path.snapshot_file_identity.is_some()
            && matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        {
            IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation: {error}",
                path.argument,
                path.absolute().display()
            ))
        } else {
            IrArtifactOpenError::Read(error)
        }
    })?;
    let metadata = file.metadata().map_err(|error| {
        IrArtifactOpenError::Revalidation(format!(
            "Failed to inspect opened --ir artifact {}: {error}",
            path.absolute().display()
        ))
    })?;
    if metadata.is_file() {
        let opened_file_identity = identity::opened_file_identity(&file, path.absolute())
            .map_err(IrArtifactOpenError::Revalidation)?;
        if path.snapshot_file_identity.as_ref() == Some(&opened_file_identity) {
            path.require_snapshot_pin()
                .map_err(IrArtifactOpenError::Revalidation)?;
            Ok(file)
        } else {
            Err(IrArtifactOpenError::Revalidation(format!(
                "{} path {} changed identity during generation",
                path.argument,
                path.absolute().display()
            )))
        }
    } else {
        Err(IrArtifactOpenError::Revalidation(
            "the opened --ir artifact is not a regular file".to_owned(),
        ))
    }
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn open_ir_artifact_file(
    publication: &PublicationSession,
) -> Result<File, IrArtifactOpenError> {
    publication.open_ir()
}

fn delivery_receipt(
    kind: DeliveryKind,
    path: Option<&Path>,
    hash: String,
    bytes: usize,
    durability: DeliveryDurability,
) -> DeliveryReceipt {
    DeliveryReceipt {
        kind,
        path: path.map(Path::to_owned),
        hash,
        bytes,
        durability,
    }
}

fn unsupported_durability_failure(
    policy: PublicationPolicy,
    kind: DeliveryKind,
    path: &Path,
) -> Option<OperationFailure> {
    if !matches!(policy, PublicationPolicy::Cli) {
        return None;
    }
    let (code, label) = match kind {
        DeliveryKind::OutputFile => (OperationCode::OutputDurabilityFailed, "Output"),
        DeliveryKind::Report => (OperationCode::ReportDurabilityFailed, "Report"),
        DeliveryKind::StandardOutput => return None,
    };
    Some(OperationFailure::new(
        code,
        format!(
            "{label} {} was published, but parent directory synchronization is unsupported on this platform",
            path.display()
        ),
    ))
}

fn output_attempt(
    policy: PublicationPolicy,
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure>,
    write_code: OperationCode,
    uncertain_code: OperationCode,
    durability_code: OperationCode,
) -> PublicationAttempt {
    output_attempt_for_update(
        policy,
        path,
        artifact,
        result,
        write_code,
        uncertain_code,
        durability_code,
        ArtifactUpdate::Replaced,
    )
}

#[expect(clippy::too_many_arguments)]
fn output_attempt_for_update(
    policy: PublicationPolicy,
    path: &Path,
    artifact: &TextArtifact,
    result: Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure>,
    write_code: OperationCode,
    uncertain_code: OperationCode,
    durability_code: OperationCode,
    update: ArtifactUpdate,
) -> PublicationAttempt {
    let delivered = match update {
        ArtifactUpdate::Replaced => "was published",
        ArtifactUpdate::Unchanged => "was already current",
    };
    let pending = || DeliveryState::pending(DeliveryKind::OutputFile, Some(path.to_owned()));
    match result {
        Ok(receipt) => match receipt.durability {
            ArtifactDurability::DirectorySynchronized => PublicationAttempt {
                delivery: DeliveryState::Published(delivery_receipt(
                    DeliveryKind::OutputFile,
                    Some(path),
                    artifact.hash(),
                    artifact.len(),
                    DeliveryDurability::DirectorySynchronized,
                )),
                failure: None,
            },
            ArtifactDurability::PlatformUnsupported => PublicationAttempt {
                delivery: DeliveryState::Published(delivery_receipt(
                    DeliveryKind::OutputFile,
                    Some(path),
                    artifact.hash(),
                    artifact.len(),
                    DeliveryDurability::PlatformUnsupported,
                )),
                failure: unsupported_durability_failure(policy, DeliveryKind::OutputFile, path)
                    .map(|mut failure| {
                        if update == ArtifactUpdate::Unchanged {
                            failure.message = format!("Output {} {delivered}, but parent directory synchronization is unsupported on this platform", path.display());
                        }
                        failure
                    }),
            },
            ArtifactDurability::DirectorySyncFailed(error) => {
                let message = format!(
                    "Output {} {delivered}, but parent directory synchronization failed: {error}",
                    path.display()
                );
                PublicationAttempt {
                    delivery: DeliveryState::Published(delivery_receipt(
                        DeliveryKind::OutputFile,
                        Some(path),
                        artifact.hash(),
                        artifact.len(),
                        DeliveryDurability::DirectorySyncFailed {
                            message: error.to_string(),
                        },
                    )),
                    failure: Some(OperationFailure::new(durability_code, message)),
                }
            }
        },
        Err(ArtifactWriteFailure::NotPublished(error)) => PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                write_code,
                match update {
                    ArtifactUpdate::Replaced => format!("Failed to write to file {}: {error}", path.display()),
                    ArtifactUpdate::Unchanged => format!("Failed to synchronize current file {}: {error}", path.display()),
                },
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!("Output {} may have been published: {error}", path.display());
            PublicationAttempt {
                delivery: DeliveryState::PossiblyPublished {
                    kind: DeliveryKind::OutputFile,
                    path: Some(path.to_owned()),
                    staged_path: Some(staged_path),
                    message: message.clone(),
                },
                failure: Some(OperationFailure::new(uncertain_code, message)),
            }
        }
    }
}

#[doc(hidden)]
fn publish_report_inner(
    policy: PublicationPolicy,
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
    recovery: bool,
) -> ReportWriteAttempt {
    let Some(path) = artifact_paths.report.as_ref() else {
        return PublicationAttempt {
            delivery: DeliveryState::NotRequested,
            failure: None,
        };
    };
    let pending = || DeliveryState::pending(DeliveryKind::Report, Some(path.resolved().to_owned()));
    let report_json = match serde_json::to_string_pretty(report) {
        Ok(report_json) => report_json,
        Err(error) => {
            return PublicationAttempt {
                delivery: pending(),
                failure: Some(OperationFailure::new(
                    OperationCode::ReportSerializationFailed,
                    format!("Failed to serialize generation report: {error}"),
                )),
            };
        }
    };
    let revalidation = if recovery {
        artifact_paths.revalidate_report_for_recovery()
    } else {
        artifact_paths.revalidate()
    };
    if let Err(error) = revalidation {
        return PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ArtifactRevalidationFailed,
                error,
            )),
        };
    }

    tracing::debug!(
        path = %path.resolved().display(),
        diagnostics = report.diagnostics.len(),
        outputs = report.outputs.len(),
        recovery,
        "writing generation report"
    );
    let artifact = TextArtifact::new(report_json);
    let write_result = write_report_artifact(&artifact, path.resolved());
    let identity = |durability| {
        delivery_receipt(
            DeliveryKind::Report,
            Some(path.resolved()),
            artifact.hash(),
            artifact.len(),
            durability,
        )
    };
    match write_result {
        Ok(receipt) => match receipt.durability {
            ArtifactDurability::DirectorySynchronized => PublicationAttempt {
                delivery: DeliveryState::Published(identity(
                    DeliveryDurability::DirectorySynchronized,
                )),
                failure: None,
            },
            ArtifactDurability::PlatformUnsupported => PublicationAttempt {
                delivery: DeliveryState::Published(identity(
                    DeliveryDurability::PlatformUnsupported,
                )),
                failure: unsupported_durability_failure(
                    policy,
                    DeliveryKind::Report,
                    path.resolved(),
                ),
            },
            ArtifactDurability::DirectorySyncFailed(error) => {
                let message = format!(
                    "Report {} was published, but parent directory synchronization failed: {error}",
                    path.resolved().display()
                );
                PublicationAttempt {
                    delivery: DeliveryState::Published(identity(
                        DeliveryDurability::DirectorySyncFailed {
                            message: error.to_string(),
                        },
                    )),
                    failure: Some(OperationFailure::new(
                        OperationCode::ReportDurabilityFailed,
                        message,
                    )),
                }
            }
        },
        Err(ArtifactWriteFailure::NotPublished(error)) => PublicationAttempt {
            delivery: pending(),
            failure: Some(OperationFailure::new(
                OperationCode::ReportWriteFailed,
                format!(
                    "Failed to write report {}: {error}",
                    path.resolved().display()
                ),
            )),
        },
        Err(ArtifactWriteFailure::PossiblyPublished { error, staged_path }) => {
            let message = format!(
                "Report {} may have been published: {error}",
                path.resolved().display()
            );
            PublicationAttempt {
                delivery: DeliveryState::PossiblyPublished {
                    kind: DeliveryKind::Report,
                    path: Some(path.resolved().to_owned()),
                    staged_path: Some(staged_path),
                    message: message.clone(),
                },
                failure: Some(OperationFailure::new(
                    OperationCode::ReportPublicationUncertain,
                    message,
                )),
            }
        }
    }
}

/// Compatibility shim for the pre-session hidden facade surface.
#[doc(hidden)]
pub fn publish_report(
    publication: &PublicationSession,
    report: &GenerationReport,
    recovery: bool,
) -> ReportWriteAttempt {
    publish_report_inner(publication.policy, &publication.paths, report, recovery)
}

#[cfg(test)]
mod interface_tests {
    use super::super::identity::*;
    #[cfg(windows)]
    use super::super::lock_set::{retire_windows_artifact_lock, windows_delete_lock_on_close};
    use super::super::locking::*;
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    #[cfg(unix)]
    use std::time::Duration;

    #[cfg(unix)]
    #[test]
    fn artifact_lock_directory_is_private_at_creation() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_PRIVATE_LOCK_DIRECTORY_CHILD";
        const CHILD_ROLE: &str = "private-lock-directory-child-v1";
        const TEST_NAME: &str = "publication::implementation::interface_tests::artifact_lock_directory_is_private_at_creation";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            use std::os::unix::fs::PermissionsExt;

            // SAFETY: This exact test is rerun in its own subprocess, so changing
            // the process umask cannot affect other tests or application threads.
            unsafe { libc::umask(0) };
            let parent = test_directory();
            let directory = parent.join("locks");
            let creation = create_artifact_lock_directory(&directory);
            if creation.is_err() {
                std::fs::remove_dir_all(&parent).unwrap();
            }
            creation.unwrap();
            let mode =
                std::fs::metadata(&directory).map(|metadata| metadata.permissions().mode() & 0o777);
            std::fs::remove_dir_all(&parent).unwrap();
            let mode = mode.unwrap();
            println!("private-lock-directory-child-executed mode={mode:04o}");
            assert_eq!(mode, 0o700, "new lock directory mode before repair");
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let timeout = Duration::from_secs(10);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let kill = child.kill();
                    let wait = child.wait();
                    panic!(
                        "private lock-directory child exceeded {timeout:?}; kill: {kill:?}; wait: {wait:?}"
                    );
                }
                Err(error) => {
                    let kill = child.kill();
                    let wait = child.wait();
                    panic!(
                        "private lock-directory child status check failed: {error}; kill: {kill:?}; wait: {wait:?}"
                    );
                }
            }
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "private lock-directory child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let marker_count = stdout
            .lines()
            .filter(|line| line.contains("private-lock-directory-child-executed mode="))
            .count();
        assert_eq!(
            marker_count, 1,
            "private lock-directory child must execute exactly once: {stdout}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn artifact_lock_directory_uses_private_per_user_root() {
        use std::os::unix::fs::PermissionsExt;

        let uid = unsafe {
            // SAFETY: `geteuid` has no preconditions.
            libc::geteuid()
        };
        let locks = |root: &Path| root.join("pyo3-bindgen").join("artifact-locks");
        let directory = test_directory();
        let runtime = directory.join("runtime");
        let cache = directory.join("cache");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();

        // A user-owned mode-0700 runtime directory wins.
        assert_eq!(
            artifact_lock_directory_from(Some(&runtime), Some(&cache), None, uid).unwrap(),
            locks(&runtime)
        );
        // Another owner, a missing, group/other-accessible, symlinked, or relative runtime
        // directory falls back to the cache directory.
        let invalid_runtime = directory.join("invalid-runtime");
        std::fs::create_dir(&invalid_runtime).unwrap();
        std::fs::set_permissions(&invalid_runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime_link = directory.join("runtime-link");
        std::os::unix::fs::symlink(&runtime, &runtime_link).unwrap();
        for (candidate, candidate_uid) in [
            (runtime.as_path(), uid ^ 1),
            (directory.join("absent-runtime").as_path(), uid),
            (invalid_runtime.as_path(), uid),
            (runtime_link.as_path(), uid),
            (Path::new("relative-runtime"), uid),
        ] {
            let root =
                artifact_lock_directory_from(Some(candidate), Some(&cache), None, candidate_uid)
                    .unwrap();
            assert_eq!(root, locks(&cache), "runtime candidate {candidate:?}");
            assert!(!root.starts_with("/tmp/pyo3-bindgen-artifact-locks"));
        }
        // Without a usable XDG cache directory, `~/.cache` is used.
        for cache_candidate in [None, Some(Path::new("relative-cache"))] {
            assert_eq!(
                artifact_lock_directory_from(None, cache_candidate, Some(&directory), uid).unwrap(),
                locks(&directory.join(".cache"))
            );
        }
        assert!(artifact_lock_directory_from(None, None, None, uid).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn secure_lock_directory_checks_the_application_directory() {
        use std::os::unix::fs::PermissionsExt;

        let directory = test_directory();
        let application = directory.join("pyo3-bindgen");
        let locks = application.join("artifact-locks");
        create_artifact_lock_directory(&locks).unwrap();
        std::fs::set_permissions(&application, std::fs::Permissions::from_mode(0o755)).unwrap();
        secure_lock_directory(&locks).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&application), 0o700);
        assert_eq!(mode(&locks), 0o700);

        let elsewhere = directory.join("elsewhere");
        std::fs::rename(&application, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &application).unwrap();
        let error = secure_lock_directory(&locks).unwrap_err();
        assert!(error.contains("must not be a symbolic link"), "{error}");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_lock_rechecks_identity_and_keeps_exclusive_access() {
        let directory = test_directory();
        let path = directory.join("lock");
        let moved = directory.join("old-lock");
        let old = open_artifact_lock_inner(&path).unwrap();
        assert!(windows_lock_matches_path(&old, &path).unwrap());
        let error = open_artifact_lock_inner(&path).unwrap_err();
        assert!(lock_is_contended(&error), "{error}");

        // FILE_SHARE_DELETE permits a rename after the exclusive open, before its
        // identity check. The acquisition check must reject that obsolete handle.
        std::fs::rename(&path, &moved).unwrap();
        assert!(!windows_lock_matches_path(&old, &path).unwrap());
        let current = open_artifact_lock_inner(&path).unwrap();
        assert!(!windows_lock_matches_path(&old, &path).unwrap());
        assert!(windows_lock_matches_path(&current, &path).unwrap());
        let error = open_artifact_lock_inner(&path).unwrap_err();
        assert!(lock_is_contended(&error), "{error}");
        drop((old, current));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn windows_legacy_retirement_retries_pending_deletion_and_recovers() {
        use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

        let directory = test_directory();
        let path = directory.join("lock");
        let lock = open_artifact_lock_inner(&path).unwrap();
        let stale_reference = open_identity_reference(&path).unwrap();
        windows_delete_lock_on_close(&lock).unwrap();
        drop(lock);
        // The stale attribute handle delays the fallback's final deletion. Even
        // though the exclusive holder closed, no new holder may enter this file.
        let error = open_artifact_lock_inner(&path).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
        drop(stale_reference);
        let current = open_artifact_lock_inner(&path).unwrap();
        assert!(windows_lock_matches_path(&current, &path).unwrap());
        retire_windows_artifact_lock(&current).unwrap();
        drop(current);
        assert!(!path.exists(), "retired lock must be deleted on close");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn replaced_target_with_hard_link_keeps_its_identity_lock() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        let alias = directory.join("alias.rs");
        std::fs::write(&output, "initial").unwrap();
        let session =
            PublicationPlan::snapshot(PublicationPolicy::codegen(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        // A link added after acquisition must prevent retirement too.
        std::fs::hard_link(&output, &alias).unwrap();
        let path = ArtifactPath::snapshot(ArtifactPathKind::Output, &alias, &directory).unwrap();
        let key = artifact_lock_keys(&path)
            .unwrap()
            .into_iter()
            .find(|key| key.starts_with(FILE_LOCK_KEY_TAG))
            .unwrap();
        let lock_path = artifact_lock_path(&key).unwrap();
        let artifact =
            RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
        let attempt = session.publish_output(&artifact);
        assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
        drop(session);
        assert_eq!(std::fs::read_to_string(&alias).unwrap(), "initial");
        assert!(
            lock_path.exists(),
            "a live alias must retain its identity lock"
        );
        let holder = ArtifactLock::acquire(&alias, &key).unwrap();
        let error = ArtifactLock::acquire(&alias, &key).unwrap_err();
        assert!(error.contains("is locked by active process"), "{error}");
        drop(holder);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn replaced_single_link_target_leaves_bounded_lock_files() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        std::fs::write(&output, "initial").unwrap();
        let mut lock_files = std::collections::BTreeSet::new();
        // Keep every replaced inode open so the filesystem cannot reuse its number; a
        // reused number would hide lock-file growth.
        let mut replaced_inodes = Vec::new();
        let mut counts = Vec::new();
        for publication in 0..5 {
            replaced_inodes.push(open_identity_reference(&output).unwrap());
            let path =
                ArtifactPath::snapshot(ArtifactPathKind::Output, &output, &directory).unwrap();
            let keys = artifact_lock_keys(&path).unwrap();
            assert!(keys.iter().any(|key| key.starts_with(FILE_LOCK_KEY_TAG)));
            lock_files.extend(keys.iter().map(|key| artifact_lock_path(key).unwrap()));
            let session =
                PublicationPlan::snapshot(PublicationPolicy::codegen(), None, Some(&output), None)
                    .unwrap()
                    .acquire()
                    .unwrap();
            let artifact = RustArtifact::from_tokens(
                format!("pub fn generation_{publication}() {{}}")
                    .parse()
                    .unwrap(),
            )
            .unwrap();
            let attempt = session.publish_output(&artifact);
            assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
            drop(session);
            counts.push(lock_files.iter().filter(|path| path.exists()).count());
        }
        // Only the path and directory-entry lock files remain; each replaced inode's lock
        // file was retired by the session that replaced it.
        assert_eq!(
            counts,
            vec![2; 5],
            "lock files of this target per publication"
        );
        drop(replaced_inodes);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn hard_link_created_after_lock_acquisition_still_conflicts() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        let alias = directory.join("alias.rs");
        std::fs::write(&output, "single link").unwrap();
        let first = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
            .unwrap()
            .acquire()
            .unwrap();

        std::fs::hard_link(&output, &alias).unwrap();
        let second = PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&alias), None)
            .unwrap()
            .acquire();

        let error = second.expect_err("a later hard-link alias must share the inode lock");
        assert!(error.contains("is locked by active process"), "{error}");
        drop(first);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn open_ir_handles_have_independent_offsets() {
        let directory = test_directory();
        let input = directory.join("schema.json");
        std::fs::write(&input, "0123456789").unwrap();
        let session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
            .unwrap()
            .acquire()
            .unwrap();

        let mut first = session.open_ir().unwrap();
        let mut prefix = [0_u8; 4];
        io::Read::read_exact(&mut first, &mut prefix).unwrap();
        let mut second = session.open_ir().unwrap();
        let mut whole = String::new();
        io::Read::read_to_string(&mut second, &mut whole).unwrap();
        let mut rest = String::new();
        io::Read::read_to_string(&mut first, &mut rest).unwrap();

        assert_eq!(&prefix, b"0123");
        assert_eq!(whole, "0123456789");
        assert_eq!(rest, "456789");
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn open_ir_fails_closed_when_the_snapshot_was_not_pinned() {
        let directory = test_directory();
        let input = directory.join("schema.json");
        std::fs::write(&input, "{}").unwrap();
        let mut session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
                .unwrap()
                .acquire()
                .unwrap();
        let path = session.paths.ir.as_mut().unwrap();
        assert!(path.snapshot_pin.is_some());
        path.snapshot_pin = None;

        let error = session
            .open_ir()
            .expect_err("an unpinned snapshot must not accept a matching identity");
        assert!(
            matches!(&error, IrArtifactOpenError::Revalidation(message) if message.contains("could not be pinned")),
            "{error}"
        );
        let error = session
            .open_text_input()
            .expect_err("text input must not accept an unpinned snapshot either");
        assert!(
            matches!(&error, IrArtifactOpenError::Revalidation(message) if message.contains("could not be pinned")),
            "{error}"
        );
        let path = session.paths.ir.as_ref().unwrap();
        let message = path
            .revalidate_file_identity(path.absolute())
            .expect_err("identity revalidation must not trust an unpinned snapshot");
        assert!(message.contains("could not be pinned"), "{message}");
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_ir_follows_an_unchanged_symlink_and_rejects_a_retargeted_one() {
        let directory = test_directory();
        let target = directory.join("schema.json");
        let other = directory.join("other.json");
        let link = directory.join("link.json");
        std::fs::write(&target, "snapshot").unwrap();
        std::fs::write(&other, "other").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let session = PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&link), None, None)
            .unwrap()
            .acquire()
            .unwrap();

        let mut contents = String::new();
        io::Read::read_to_string(&mut session.open_ir().unwrap(), &mut contents).unwrap();
        assert_eq!(contents, "snapshot");

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert!(matches!(
            session.open_ir(),
            Err(IrArtifactOpenError::Revalidation(_))
        ));
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn session_publication_sweeps_stale_staging_file_of_killed_writer() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        std::fs::write(&output, "old").unwrap();
        let namespace = locked_staging_namespace().unwrap();
        let stale = directory.join(crate::artifact::staging_file_name(
            crate::artifact::StagingScope::Locked {
                namespace: &namespace,
            },
            std::ffi::OsStr::new("bindings.rs"),
            0xdead,
            1,
            1,
        ));
        std::fs::write(&stale, "partial staging from a killed writer").unwrap();
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();

        let artifact = RustArtifact::from_tokens(quote::quote! { pub fn fresh() {} }).unwrap();
        let attempt = session.publish_output(&artifact);

        assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
        assert!(!stale.exists(), "stale staging file survived publication");
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn session_publication_sweeps_staging_file_left_by_an_aborted_writer() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_ABORTED_WRITER_CHILD";
        const CHILD_ROLE: &str = "aborted-writer-child-v1";
        const DIRECTORY_ENV: &str = "PYO3_BINDGEN_ABORTED_WRITER_DIRECTORY";
        const TEST_NAME: &str = "publication::implementation::interface_tests::session_publication_sweeps_staging_file_left_by_an_aborted_writer";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let directory = std::env::var_os(DIRECTORY_ENV).unwrap();
            let output = PathBuf::from(directory).join("bindings.rs");
            let session =
                PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                    .unwrap()
                    .acquire()
                    .unwrap();
            crate::artifact::inject_staging_abort();
            let artifact = RustArtifact::from_tokens(quote::quote! { pub fn lost() {} }).unwrap();
            let attempt = session.publish_output(&artifact);
            panic!("the staged write was expected to abort the process: {attempt:?}");
        }

        let directory = test_directory();
        let output = directory.join("bindings.rs");
        std::fs::write(&output, "old").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, CHILD_ROLE)
            .env(DIRECTORY_ENV, &directory)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "the writer was expected to abort");
        let names = |directory: &Path| {
            let mut names = std::fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            names.sort();
            names
        };
        let left = names(&directory);
        assert_eq!(left.len(), 2, "aborted writer left {left:?}");
        assert_eq!(std::fs::read(&output).unwrap(), b"old");

        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        let artifact = RustArtifact::from_tokens(quote::quote! { pub fn fresh() {} }).unwrap();
        let attempt = session.publish_output(&artifact);

        assert!(attempt.failure.is_none(), "{:?}", attempt.failure);
        assert_eq!(names(&directory), [std::ffi::OsString::from("bindings.rs")]);
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_ir_rejects_fifo_replaced_after_snapshot_without_blocking() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_IR_FIFO_REPLACEMENT_CHILD";
        const CHILD_ROLE: &str = "ir-fifo-replacement-child-v1";
        const TEST_NAME: &str = "publication::implementation::interface_tests::open_ir_rejects_fifo_replaced_after_snapshot_without_blocking";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let directory = test_directory();
            let input = directory.join("schema.json");
            std::fs::write(&input, "snapshot").unwrap();
            let session =
                PublicationPlan::snapshot(PublicationPolicy::cli(), Some(&input), None, None)
                    .unwrap()
                    .acquire()
                    .unwrap();
            std::fs::remove_file(&input).unwrap();
            let path = std::ffi::CString::new(input.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: `path` owns a NUL-terminated CString that remains alive through this
            // synchronous call, and `0o600` passes the FIFO permission bits to mkfifo.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            assert!(matches!(
                session.open_ir(),
                Err(IrArtifactOpenError::Revalidation(_))
            ));
            drop(session);
            std::fs::remove_dir_all(directory).unwrap();
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let timeout = Duration::from_secs(5);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let kill = child.kill();
                    let wait = child.wait();
                    panic!(
                        "IR replacement child exceeded {timeout:?}; kill: {kill:?}; wait: {wait:?}"
                    );
                }
                Err(error) => panic!("IR replacement child status check failed: {error}"),
            }
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "IR replacement child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[cfg(unix)]
    #[test]
    fn session_release_unlocks_despite_duplicated_descriptors() {
        let directory = test_directory();
        let output = directory.join("inherited.rs");
        let key = output.as_os_str().as_encoded_bytes();
        let acquire = || ArtifactLock::acquire(&output, key);
        let lock = acquire().unwrap();
        // dup and fork retain the same open file description. Keep duplicates alive
        // to deterministically model a concurrent child that has not reached exec.
        let inherited = lock.file.try_clone().unwrap();
        assert!(
            acquire().is_err(),
            "a live session must still exclude writers"
        );
        drop(lock);
        let next = acquire().expect("session release must not wait for an unrelated child");
        drop(inherited);
        assert!(
            acquire().is_err(),
            "closing old copies must not release the new lock"
        );
        drop(next);
        drop(acquire().unwrap());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn inherited_guard_does_not_unlock_the_acquiring_process() {
        let directory = test_directory();
        let output = directory.join("parent.rs");
        let key = output.as_os_str().as_encoded_bytes();
        let parent = ArtifactLock::acquire(&output, key).unwrap();
        // Model a guard copied by fork: the descriptor is shared, but the
        // acquiring PID differs from the process dropping the inherited copy.
        let inherited = ArtifactLock {
            file: parent.file.try_clone().unwrap(),
            owner_pid: std::process::id().wrapping_add(1),
            path: parent.path.clone(),
        };
        drop(inherited);
        assert!(ArtifactLock::acquire(&output, key).is_err());
        drop(parent);
        drop(ArtifactLock::acquire(&output, key).unwrap());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(target_os = "linux")]
    fn retained_reference_count(identity: &[u8]) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .metadata()
                    .is_ok_and(|metadata| unix_file_identity(&metadata) == identity)
            })
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn identity_lock_retains_replaced_object_until_session_release() {
        let directory = test_directory();
        let output = directory.join("retained.rs");
        let report = directory.join("report.json");
        let analysis = directory.join("analysis.json");
        let mut identities = Vec::new();
        for path in [&output, &report, &analysis] {
            std::fs::write(path, "old contents").unwrap();
            identities.push(existing_file_identity(path).unwrap().unwrap());
        }
        identities.push(existing_file_identity(&directory).unwrap().unwrap());
        // Prevent unrelated concurrent tests from reusing these identities after drop.
        // One witness per object remains; the session must add and then release its own.
        let witnesses: Vec<_> = [&output, &report, &analysis, &directory]
            .into_iter()
            .map(|path| open_identity_reference(path).unwrap())
            .collect();
        let session = PublicationPlan::snapshot_with_analysis(
            PublicationPolicy::cli(),
            None,
            Some(&output),
            Some(&report),
            &analysis,
        )
        .unwrap()
        .acquire()
        .unwrap();
        let artifact =
            RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
        let attempt = session.publish_output(&artifact);
        assert!(
            attempt.failure.is_none(),
            "publishing with an unreadable old destination failed: {:?}",
            attempt.failure
        );
        assert!(
            session
                .publish_report(&GenerationReport::empty())
                .failure
                .is_none()
        );
        assert!(
            session
                .publish_analysis(&TextArtifact::new("{}".to_owned()))
                .failure()
                .is_none()
        );
        let unrelated = directory.join("unrelated.rs");
        std::fs::write(&unrelated, "unrelated contents").unwrap();
        let independent =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&unrelated), None)
                .unwrap()
                .acquire()
                .unwrap();
        drop(independent);
        std::fs::remove_dir_all(&directory).unwrap();
        for identity in &identities {
            assert!(
                retained_reference_count(identity) > 1,
                "write objects and parents must stay alive while identity locks are held"
            );
        }
        drop(session);
        for identity in &identities {
            assert_eq!(
                retained_reference_count(identity),
                1,
                "session drop must leave only the test witness"
            );
        }
        drop(witnesses);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn identity_reference_does_not_require_destination_read_permission() {
        use std::os::unix::fs::PermissionsExt;
        let directory = test_directory();
        let output = directory.join("unreadable.rs");
        std::fs::write(&output, "old contents").unwrap();
        std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o000)).unwrap();
        let old_identity = existing_file_identity(&output).unwrap().unwrap();
        let witness = open_identity_reference(&output).unwrap();
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        let artifact =
            RustArtifact::from_tokens(quote::quote! { pub fn replacement() {} }).unwrap();
        assert!(retained_reference_count(&old_identity) > 1);
        let attempt = session.publish_output(&artifact);
        assert!(retained_reference_count(&old_identity) > 1);
        let current_identity = existing_file_identity(&output).unwrap().unwrap();
        if matches!(attempt.delivery, DeliveryState::Published(_)) {
            assert_ne!(current_identity, old_identity);
        } else {
            assert_eq!(
                attempt.failure.as_ref().map(|failure| failure.code),
                Some(OperationCode::OutputWriteFailed),
                "destination metadata denial must stop replacement"
            );
            assert_eq!(current_identity, old_identity);
        }
        assert_eq!(
            std::fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0
        );
        drop(session);
        assert_eq!(retained_reference_count(&old_identity), 1);
        drop(witness);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_lock_acquisition_releases_references_and_partial_locks() {
        let directory = test_directory();
        let output = directory.join("contended.rs");
        std::fs::write(&output, "old contents").unwrap();
        let old_identity = existing_file_identity(&output).unwrap().unwrap();
        let parent_identity = existing_file_identity(&directory).unwrap().unwrap();
        let plan =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None).unwrap();
        let mut keys = artifact_lock_keys(plan.paths.output.as_ref().unwrap()).unwrap();
        keys.sort();
        // Hold the last legacy key so acquisition must release earlier locks on failure.
        let blocker = ArtifactLock::acquire(&output, keys.last().unwrap()).unwrap();
        assert!(plan.acquire().is_err());
        assert_eq!(retained_reference_count(&old_identity), 0);
        assert_eq!(retained_reference_count(&parent_identity), 0);
        drop(blocker);
        let released =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        drop(released);
        std::fs::remove_dir_all(directory).unwrap();
    }

    static DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn test_directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_publication_interface_{}_{}",
            std::process::id(),
            DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn codegen_policy_rejects_non_output_artifacts() {
        let output = Path::new("bindings.rs");
        let report = Path::new("report.json");
        assert!(PublicationPlan::snapshot(PublicationPolicy::codegen(), None, None, None).is_err());
        assert!(
            PublicationPlan::snapshot(
                PublicationPolicy::codegen(),
                None,
                Some(output),
                Some(report),
            )
            .is_err()
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn unchanged_comparison_rejects_a_replaced_open_handle() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        std::fs::write(&output, b"same bytes").unwrap();
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        let file = crate::artifact::open_regular_file(&output, true).unwrap();
        session.revalidate_output_handle(&file, &output).unwrap();
        std::fs::rename(&output, directory.join("old.rs")).unwrap();
        std::fs::write(&output, b"same bytes").unwrap();
        assert!(
            session
                .revalidate_output_handle(&file, &output)
                .unwrap_err()
                .contains("changed file identity")
        );
        drop(file);
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn unchanged_read_only_output_is_accepted() {
        let directory = test_directory();
        let output = directory.join("read-only.rs");
        let artifact = RustArtifact::from_tokens(quote::quote!(
            pub fn unchanged() {}
        ))
        .unwrap();
        artifact.write(&output).unwrap();
        let mut permissions = std::fs::metadata(&output).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&output, permissions).unwrap();
        let session =
            PublicationPlan::snapshot(PublicationPolicy::cli(), None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();

        let (attempt, update) = session.publish_output_if_changed(&artifact);

        assert_eq!(update, Some(ArtifactUpdate::Unchanged));
        assert!(matches!(attempt.delivery, DeliveryState::Published(_)));
        assert_ne!(
            attempt.failure.as_ref().map(|failure| failure.code),
            Some(OperationCode::OutputCheckFailed)
        );
        drop(session);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(all(feature = "__internal-test-hooks", any(unix, windows)))]
    #[test]
    fn unchanged_publication_keeps_each_callers_durability_policy() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        let artifact = RustArtifact::from_tokens(quote::quote!(
            pub fn unchanged() {}
        ))
        .unwrap();
        artifact.write(&output).unwrap();
        let before = std::fs::metadata(&output).unwrap().modified().unwrap();
        for policy in [PublicationPolicy::Cli, PublicationPolicy::Codegen] {
            for fault in [
                TestPublicationFailure::NotPublished,
                TestPublicationFailure::DirectorySyncFailed,
                TestPublicationFailure::PlatformUnsupported,
            ] {
                let session = PublicationPlan::snapshot(policy, None, Some(&output), None)
                    .unwrap()
                    .acquire()
                    .unwrap();
                inject_output_publication_failure_once(fault);
                let (attempt, update) = session.publish_output_if_changed(&artifact);
                assert_eq!(update, Some(ArtifactUpdate::Unchanged));
                match fault {
                    TestPublicationFailure::NotPublished => {
                        assert_eq!(
                            attempt.failure.unwrap().code,
                            OperationCode::OutputWriteFailed
                        );
                        assert!(matches!(
                            attempt.delivery,
                            DeliveryState::NotPublished { .. }
                        ));
                    }
                    TestPublicationFailure::DirectorySyncFailed => {
                        assert_eq!(
                            attempt.failure.unwrap().code,
                            OperationCode::OutputDurabilityFailed
                        );
                        assert!(matches!(
                            attempt.delivery,
                            DeliveryState::Published(DeliveryReceipt {
                                durability: DeliveryDurability::DirectorySyncFailed { .. },
                                ..
                            })
                        ));
                    }
                    TestPublicationFailure::PlatformUnsupported => {
                        assert_eq!(
                            attempt.failure.map(|failure| failure.code),
                            (policy == PublicationPolicy::Cli)
                                .then_some(OperationCode::OutputDurabilityFailed)
                        );
                        assert!(matches!(
                            attempt.delivery,
                            DeliveryState::Published(DeliveryReceipt {
                                durability: DeliveryDurability::PlatformUnsupported,
                                ..
                            })
                        ));
                    }
                }
                assert_eq!(std::fs::read(&output).unwrap(), artifact.bytes());
                assert_eq!(
                    std::fs::metadata(&output).unwrap().modified().unwrap(),
                    before
                );
            }
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn session_owns_locked_output_and_report_delivery() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        let report_path = directory.join("report.json");
        let session = PublicationPlan::snapshot(
            PublicationPolicy::cli(),
            None,
            Some(&output),
            Some(&report_path),
        )
        .unwrap()
        .acquire()
        .unwrap();
        assert_eq!(session.policy(), PublicationPolicy::Cli);

        let artifact = RustArtifact::from_tokens(quote::quote! {
            pub fn generated() -> bool { true }
        })
        .unwrap();
        let output_attempt = session.publish_output(&artifact);
        if cfg!(unix) {
            assert!(output_attempt.failure.is_none());
        } else {
            assert_eq!(
                output_attempt.failure.as_ref().map(|failure| failure.code),
                Some(OperationCode::OutputDurabilityFailed)
            );
        }
        let DeliveryState::Published(output_receipt) = &output_attempt.delivery else {
            panic!(
                "output must retain a published receipt: {:?}",
                output_attempt.delivery
            );
        };
        assert_eq!(output_receipt.kind, DeliveryKind::OutputFile);
        assert_eq!(output_receipt.hash, artifact.hash());
        assert_eq!(output_receipt.bytes, artifact.len());
        let expected_durability = if cfg!(unix) {
            DeliveryDurability::DirectorySynchronized
        } else {
            DeliveryDurability::PlatformUnsupported
        };
        assert_eq!(output_receipt.durability, expected_durability);

        let report = GenerationReport::empty();
        let report_attempt = session.publish_report(&report);
        if cfg!(unix) {
            assert!(report_attempt.failure.is_none());
        } else {
            assert_eq!(
                report_attempt.failure.as_ref().map(|failure| failure.code),
                Some(OperationCode::ReportDurabilityFailed)
            );
        }
        let DeliveryState::Published(report_receipt) = &report_attempt.delivery else {
            panic!(
                "report must retain a published receipt: {:?}",
                report_attempt.delivery
            );
        };
        assert_eq!(report_receipt.kind, DeliveryKind::Report);
        assert_eq!(report_receipt.durability, expected_durability);
        drop(session);

        assert_eq!(std::fs::read(&output).unwrap(), artifact.bytes());
        let report_bytes = std::fs::read(&report_path).unwrap();
        assert_eq!(report_receipt.bytes, report_bytes.len());
        assert_eq!(report_receipt.hash, crate::stable_hash(&report_bytes));
        let decoded: GenerationReport = serde_json::from_slice(&report_bytes).unwrap();
        assert_eq!(decoded, report);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn artifact_lock_set_emits_aggregate_counts() {
        const CHILD_ENV: &str = "PYO3_BINDGEN_LOCK_SUMMARY_CHILD";
        const CHILD_ROLE: &str = "pyo3-bindgen-lock-summary-child-v1";
        const TEST_NAME: &str = "publication::implementation::interface_tests::artifact_lock_set_emits_aggregate_counts";

        if std::env::var(CHILD_ENV).as_deref() == Ok(CHILD_ROLE) {
            let subscriber = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .without_time()
                .with_target(false)
                // The parent asserts plain-text `key=value` substrings; ANSI styling would split
                // them, and the default depends on ambient `NO_COLOR`/`FORCE_COLOR`.
                .with_ansi(false)
                .with_writer(io::stderr)
                .finish();
            let _subscriber = tracing::subscriber::set_default(subscriber);
            let directory = test_directory();
            let output = directory.join("bindings.rs");
            let report = directory.join("report.json");
            let session = PublicationPlan::snapshot(
                PublicationPolicy::cli(),
                None,
                Some(&output),
                Some(&report),
            )
            .unwrap()
            .acquire()
            .unwrap();
            drop(session);
            std::fs::remove_dir_all(directory).unwrap();
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, CHILD_ROLE)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "lock-summary child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let summaries = stderr
            .lines()
            .filter(|line| line.contains("artifact lock set acquired"))
            .collect::<Vec<_>>();
        assert_eq!(
            summaries.len(),
            1,
            "lock child must emit exactly one summary: {stderr}"
        );
        let summary = summaries[0];
        for field in ["requested_targets=2", "lock_count="] {
            assert!(summary.contains(field), "missing {field:?}: {summary}");
        }
    }

    #[test]
    fn session_exposes_owned_target_descriptors_and_opens_owned_ir() {
        let directory = test_directory();
        let ir_path = directory.join("schema.json");
        let output_path = directory.join("bindings.rs");
        let report_path = directory.join("report.json");
        std::fs::write(&ir_path, "{\"modules\":[]}").unwrap();

        let plan = PublicationPlan::snapshot(
            PublicationPolicy::cli(),
            Some(&ir_path),
            Some(&output_path),
            Some(&report_path),
        )
        .unwrap();
        let plan_targets = plan.targets();
        assert_eq!(
            plan_targets.ir().unwrap().requested_path(),
            ir_path.as_path()
        );
        assert_eq!(plan_targets.output().unwrap().path(), output_path.as_path());
        assert_eq!(plan_targets.report().unwrap().path(), report_path.as_path());
        assert!(plan_targets.ir().unwrap().was_present_at_snapshot());

        let session = plan.acquire().unwrap();
        let mut opened = session.open_ir().unwrap();
        let mut contents = String::new();
        io::Read::read_to_string(&mut opened, &mut contents).unwrap();
        assert_eq!(contents, "{\"modules\":[]}");
        let session_targets = session.targets();
        assert_eq!(session_targets.ir().unwrap().requested_path(), ir_path);
        assert_eq!(session_targets.output().unwrap().path(), output_path);
        assert_eq!(session_targets.report().unwrap().path(), report_path);

        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn cli_output_platform_unsupported_is_a_typed_durability_failure() {
        let artifact = RustArtifact::from_tokens(quote::quote! {
            pub fn generated() -> bool { true }
        })
        .unwrap();
        let attempt = output_attempt(
            PublicationPolicy::Cli,
            Path::new("bindings.rs"),
            artifact.as_text(),
            Ok(crate::artifact::ArtifactWriteReceipt {
                durability: ArtifactDurability::PlatformUnsupported,
            }),
            OperationCode::OutputWriteFailed,
            OperationCode::OutputPublicationUncertain,
            OperationCode::OutputDurabilityFailed,
        );

        assert!(matches!(
            attempt.delivery,
            DeliveryState::Published(DeliveryReceipt {
                durability: DeliveryDurability::PlatformUnsupported,
                ..
            })
        ));
        assert_eq!(
            attempt.failure.as_ref().map(|failure| failure.code),
            Some(OperationCode::OutputDurabilityFailed)
        );
    }

    #[test]
    fn unsupported_durability_mapping_is_cli_only_and_typed_by_delivery_kind() {
        let output_failure = unsupported_durability_failure(
            PublicationPolicy::Cli,
            DeliveryKind::OutputFile,
            Path::new("bindings.rs"),
        )
        .unwrap();
        assert_eq!(output_failure.code, OperationCode::OutputDurabilityFailed);

        let report_failure = unsupported_durability_failure(
            PublicationPolicy::Cli,
            DeliveryKind::Report,
            Path::new("report.json"),
        )
        .unwrap();
        assert_eq!(report_failure.code, OperationCode::ReportDurabilityFailed);

        assert!(
            unsupported_durability_failure(
                PublicationPolicy::Codegen,
                DeliveryKind::OutputFile,
                Path::new("bindings.rs"),
            )
            .is_none()
        );
        assert!(
            unsupported_durability_failure(
                PublicationPolicy::Codegen,
                DeliveryKind::Report,
                Path::new("report.json"),
            )
            .is_none()
        );
        assert!(
            unsupported_durability_failure(
                PublicationPolicy::Cli,
                DeliveryKind::StandardOutput,
                Path::new("stdout"),
            )
            .is_none()
        );
    }

    #[test]
    fn unsupported_report_durability_classifies_as_partial_publication() {
        let state = RunState::new(
            DeliveryState::NotRequested,
            DeliveryState::Published(DeliveryReceipt {
                kind: DeliveryKind::Report,
                path: Some(PathBuf::from("report.json")),
                hash: "fnv1a64:0000000000000000".to_owned(),
                bytes: 0,
                durability: DeliveryDurability::PlatformUnsupported,
            }),
        );
        let outcome = RunOutcome::failed(
            RunFailure::new(OperationFailure::new(
                OperationCode::ReportDurabilityFailed,
                "report durability unsupported",
            )),
            state,
        );

        assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
        assert!(matches!(outcome, RunOutcome::PartialSuccess { .. }));
    }

    #[cfg(feature = "__internal-test-hooks")]
    #[test]
    fn codegen_policy_keeps_platform_unsupported_as_success() {
        let directory = test_directory();
        let output = directory.join("bindings.rs");
        inject_output_publication_failure_once(TestPublicationFailure::PlatformUnsupported);
        let publication =
            PublicationPlan::snapshot(PublicationPolicy::Codegen, None, Some(&output), None)
                .unwrap()
                .acquire()
                .unwrap();
        let artifact = RustArtifact::from_tokens(quote::quote! {
            pub fn generated() -> bool { true }
        })
        .unwrap();

        let attempt = publication.publish_output(&artifact);

        assert!(attempt.failure.is_none());
        assert!(matches!(
            attempt.delivery,
            DeliveryState::Published(DeliveryReceipt {
                durability: DeliveryDurability::PlatformUnsupported,
                ..
            })
        ));
        assert!(output.exists());
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// Publish a session target whose artifact lock the caller holds.
///
/// The staging name is bound to this host and lock root so a stale staging file left by a
/// killed holder of the same lock can be swept. Without a lock namespace (unsupported
/// platform) the direct writer is used and nothing is swept.
fn write_locked_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    match locked_staging_namespace() {
        Some(namespace) => artifact.write_detailed_locked(path, &namespace),
        None => artifact.write_detailed(path),
    }
}

/// The scope within which artifact locks exclude each other: this host and lock root.
fn locked_staging_namespace() -> Option<Vec<u8>> {
    let directory = super::locking::artifact_lock_directory().ok()?;
    let mut namespace = host_name()?;
    namespace.push(0);
    namespace.extend_from_slice(directory.as_os_str().as_encoded_bytes());
    Some(namespace)
}

#[cfg(unix)]
fn host_name() -> Option<Vec<u8>> {
    let mut buffer = [0_u8; 256];
    let status = unsafe {
        // SAFETY: `buffer` is writable for its full length, which is passed as the bound.
        libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len())
    };
    if status != 0 {
        return None;
    }
    let length = buffer.iter().position(|byte| *byte == 0)?;
    Some(buffer[..length].to_vec())
}

#[cfg(not(unix))]
fn host_name() -> Option<Vec<u8>> {
    std::env::var_os("COMPUTERNAME").map(|name| name.as_encoded_bytes().to_vec())
}

/// Write the generated artifact, honouring an injected failure when the test hooks are compiled in.
///
/// A default build has no injection state at all: this reduces to the real write, and the selector
/// type below does not exist. Exporting a way to fail a real publication is exactly what the
/// `__internal-test-hooks` feature keeps out of published crates.
#[cfg(not(feature = "__internal-test-hooks"))]
fn write_output_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

fn synchronize_unchanged_output_artifact(
    file: &File,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    let synchronize = || {
        // Unix flushes through the read-only comparison handle. Windows `FlushFileBuffers`
        // needs write access, which a read-only up-to-date output cannot grant, so the
        // unchanged bytes are not flushed there.
        #[cfg(not(windows))]
        file.sync_all()?;
        #[cfg(windows)]
        let _ = file;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        Ok(crate::artifact::ArtifactWriteReceipt {
            durability: crate::artifact::parent_directory_durability(parent),
        })
    };
    #[cfg(feature = "__internal-test-hooks")]
    {
        test_hooks::output_operation(synchronize)
    }
    #[cfg(not(feature = "__internal-test-hooks"))]
    {
        synchronize()
    }
}

#[cfg(not(feature = "__internal-test-hooks"))]
fn write_report_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_analysis_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(not(feature = "__internal-test-hooks"))]
pub(super) fn write_semantic_artifact(
    artifact: &TextArtifact,
    path: &Path,
) -> Result<crate::artifact::ArtifactWriteReceipt, ArtifactWriteFailure> {
    write_locked_artifact(artifact, path)
}

#[cfg(feature = "__internal-test-hooks")]
mod test_hooks {
    use super::{
        ArtifactDurability, ArtifactWriteFailure, Path, TextArtifact, write_locked_artifact,
    };
    use crate::artifact::ArtifactWriteReceipt;
    use std::io;

    /// Fault-injection selector used by the publication guarantee tests.
    #[doc(hidden)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TestPublicationFailure {
        NotPublished,
        DirectorySyncFailed,
        PlatformUnsupported,
    }

    thread_local! {
        static INJECT_OUTPUT_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_REPORT_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_ANALYSIS_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
        static INJECT_SEMANTIC_FAILURE: std::cell::Cell<Option<TestPublicationFailure>> =
            const { std::cell::Cell::new(None) };
    }

    #[doc(hidden)]
    pub fn inject_output_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_OUTPUT_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_report_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_REPORT_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_analysis_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_ANALYSIS_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    #[doc(hidden)]
    pub fn inject_semantic_publication_failure_once(failure: TestPublicationFailure) {
        INJECT_SEMANTIC_FAILURE.with(|slot| slot.set(Some(failure)));
    }

    fn injected(
        failure: TestPublicationFailure,
        write: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
        what: &'static str,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        match failure {
            TestPublicationFailure::NotPublished => Err(ArtifactWriteFailure::NotPublished(
                io::Error::other(format!("injected {what} write failure")),
            )),
            TestPublicationFailure::DirectorySyncFailed => write().map(|_| ArtifactWriteReceipt {
                durability: ArtifactDurability::DirectorySyncFailed(io::Error::other(format!(
                    "injected {what} directory sync failure"
                ))),
            }),
            TestPublicationFailure::PlatformUnsupported => write().map(|_| ArtifactWriteReceipt {
                durability: ArtifactDurability::PlatformUnsupported,
            }),
        }
    }

    pub(super) fn write_output_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        output_operation(|| write_locked_artifact(artifact, path))
    }

    pub(super) fn output_operation(
        operation: impl FnOnce() -> Result<ArtifactWriteReceipt, ArtifactWriteFailure>,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        match INJECT_OUTPUT_FAILURE.with(std::cell::Cell::take) {
            Some(failure) => injected(failure, operation, "output"),
            None => operation(),
        }
    }

    pub(super) fn write_report_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_REPORT_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| injected(failure, || write_locked_artifact(artifact, path), "report"),
            )
    }

    pub(in crate::publication) fn write_analysis_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_ANALYSIS_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| {
                    injected(
                        failure,
                        || write_locked_artifact(artifact, path),
                        "analysis",
                    )
                },
            )
    }

    pub(in crate::publication) fn write_semantic_artifact(
        artifact: &TextArtifact,
        path: &Path,
    ) -> Result<ArtifactWriteReceipt, ArtifactWriteFailure> {
        INJECT_SEMANTIC_FAILURE
            .with(std::cell::Cell::take)
            .map_or_else(
                || write_locked_artifact(artifact, path),
                |failure| {
                    injected(
                        failure,
                        || write_locked_artifact(artifact, path),
                        "semantic manifest",
                    )
                },
            )
    }
}

#[cfg(feature = "__internal-test-hooks")]
pub use test_hooks::{
    TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};

#[cfg(feature = "__internal-test-hooks")]
pub(super) use test_hooks::{write_analysis_artifact, write_semantic_artifact};

#[cfg(feature = "__internal-test-hooks")]
use test_hooks::{write_output_artifact, write_report_artifact};
