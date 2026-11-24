//! Engine-owned artifact publication.
//!
//! This module is the single coordination boundary for filesystem artifacts. Callers choose
//! a policy and provide paths; identity, locks, revalidation, replacement, durability, report
//! delivery, and typed outcomes stay here.
//!
//! Direct platform calls provide stable file identities and cross-process locks where the
//! standard library exposes neither; each unsafe call documents its local safety conditions.

use super::deliver::{
    IrArtifactOpenError, open_ir_artifact_file_inner, output_attempt, output_attempt_for_update,
    publish_report_inner,
};
use super::identity::{self, ArtifactPath, ArtifactPathKind, ArtifactPaths};
use super::lock_set::ArtifactLockSet;
use super::outcome::{DeliveryKind, DeliveryState, OperationCode, OperationFailure};
use super::writers::{ArtifactTarget, synchronize_unchanged_output_artifact};
use crate::artifact;
use crate::artifact::{ArtifactStatus, ArtifactUpdate, RustArtifact, TextArtifact};
use crate::report::GenerationReport;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Explicit caller policy for the shared publication interface.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationPolicy {
    Cli,
    Codegen,
}

impl PublicationPolicy {
    #[doc(hidden)]
    #[must_use]
    pub const fn cli() -> Self {
        Self::Cli
    }

    #[doc(hidden)]
    #[must_use]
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
    #[must_use]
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
    pub(super) policy: PublicationPolicy,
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
    #[must_use]
    pub const fn policy(&self) -> PublicationPolicy {
        self.policy
    }

    #[doc(hidden)]
    #[must_use]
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
        let write_result = ArtifactTarget::Output.write(artifact, output.resolved());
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
        let mut file = match artifact::open_regular_file(path, false) {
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
        let current = match artifact::file_matches(&mut file, artifact.bytes()) {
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

    pub(super) fn revalidate_output_handle(&self, file: &File, path: &Path) -> Result<(), String> {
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
    #[must_use]
    pub const fn kind(self) -> ArtifactPathKind {
        self.kind
    }

    /// The absolute spelling captured from the caller's request.
    #[doc(hidden)]
    #[must_use]
    pub const fn requested_path(&self) -> &'a Path {
        self.absolute
    }

    /// The identity-resolved path used for delivery metadata.
    #[doc(hidden)]
    #[must_use]
    pub const fn path(&self) -> &'a Path {
        self.resolved
    }

    #[doc(hidden)]
    #[must_use]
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
    #[must_use]
    pub const fn ir(self) -> Option<PublicationTarget<'a>> {
        self.ir
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn output(self) -> Option<PublicationTarget<'a>> {
        self.output
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn report(self) -> Option<PublicationTarget<'a>> {
        self.report
    }

    /// The frozen analysis destination, with the same write-path policy as Rust/report targets.
    #[must_use]
    pub const fn analysis(self) -> Option<&'a Path> {
        self.analysis
    }

    /// The frozen semantic-manifest destination under the complete write-path policy.
    #[must_use]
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
