//! Command publication with facade-owned request, delivery state, and outcomes.
//!
//! The engine retains path identity, ordered locks, revalidation, atomic replacement, and
//! durability policy. Callers retain generation, diagnostics, and command policy. This interface
//! uses CLI durability semantics; it does not change direct artifact writers or `Codegen::build`.

use pyo3_bindgen_engine as engine;
use std::{fs::File, io::Write, path::PathBuf};

pub use engine::{
    AnalysisDeliveryReceipt, AnalysisDeliveryState, AnalysisOperationCode,
    AnalysisOperationFailure, SemanticDeliveryReceipt, SemanticDeliveryState,
    SemanticOperationCode, SemanticOperationFailure,
};
use engine::{ArtifactStatus, ArtifactUpdate, GenerationReport, RustArtifact, TextArtifact};
pub use engine::{ExitClass, IrArtifactOpenError, OperationCode, OperationFailure, RunFailure};

mod analysis;
mod semantic;
pub use analysis::{
    AnalysisCheck, AnalysisOutcome, AnalysisRequest, AnalysisRunFailure, AnalysisSession,
};
pub use semantic::{
    SemanticCheck, SemanticOutcome, SemanticRequest, SemanticRunFailure, SemanticSession,
};

/// An owned command request, before path validation or lock acquisition.
#[derive(Debug)]
pub struct Request {
    ir: Option<PathBuf>,
    output: Option<PathBuf>,
    report: Option<PathBuf>,
    check: bool,
    write_if_changed: bool,
}

impl Request {
    /// Construct a request without filesystem effects. A missing output means standard output
    /// unless `check` is selected; check mode requires an output file.
    pub fn new(
        ir: Option<PathBuf>,
        output: Option<PathBuf>,
        report: Option<PathBuf>,
        check: bool,
    ) -> Self {
        Self {
            ir,
            output,
            report,
            check,
            write_if_changed: false,
        }
    }

    /// Select conditional file publication instead of unconditional replacement.
    /// Check mode and standard output cannot use this policy.
    #[must_use]
    pub fn with_write_if_changed(mut self, enabled: bool) -> Self {
        self.write_if_changed = enabled;
        self
    }

    /// Add coordinated delivery of the checked analysis sidecar through an additive session.
    /// Select any conditional Rust-file policy before calling this method.
    pub fn with_analysis(self, path: impl Into<PathBuf>) -> AnalysisRequest {
        AnalysisRequest::new(self, path.into())
    }

    /// Deliver a checked semantic bundle; optional analysis can be added to the returned request.
    pub fn with_semantic_manifest(self, path: impl Into<PathBuf>) -> SemanticRequest {
        SemanticRequest::new(self, path.into())
    }

    fn validate(&self) -> Result<(), OperationFailure> {
        if self.write_if_changed && (self.check || self.output.is_none()) {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "--write-if-changed requires file output and cannot be combined with --check",
            ));
        }
        if self.check && self.output.is_none() {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "--check requires --output or --output-dir",
            ));
        }
        Ok(())
    }

    /// Validate the request, freeze target identities, and acquire the engine's ordered locks.
    ///
    /// # Errors
    ///
    /// Returns an outcome with the failure and delivery state if validation, path snapshotting,
    /// or lock acquisition fails.
    pub fn start(self) -> Result<Session, Outcome> {
        if let Err(failure) = self.validate() {
            return Err(self.reject(failure));
        }
        let state = self.provisional_state();
        let plan = self.snapshot().map_err(|message| {
            Outcome::failed(
                OperationFailure::new(OperationCode::UnsafeArtifactPath, message),
                state,
            )
        })?;
        let state = frozen_state(&plan, self.check);
        match plan.acquire() {
            Ok(inner) => Ok(Session::new(
                inner,
                state,
                self.check,
                self.write_if_changed,
            )),
            Err(message) => Err(Outcome::failed(
                OperationFailure::new(OperationCode::ArtifactLockFailed, message),
                state,
            )),
        }
    }

    /// Reject a request without filesystem effects, preserving provisional target spellings.
    pub fn reject(self, primary: OperationFailure) -> Outcome {
        Outcome::failed(primary, self.provisional_state())
    }

    /// Reject a command and attempt a caller-authored recovery report when its targets are safe.
    ///
    /// An unsafe snapshot preserves the original failure without writing. A lock failure is
    /// related to the original failure. This recovery path intentionally permits check mode
    /// without an output, so invalid commands can still report their diagnostics.
    pub fn reject_with_report(
        self,
        primary: OperationFailure,
        report: GenerationReport,
    ) -> Outcome {
        let mut state = self.provisional_state();
        state.set_operation_id(report.operation_id.as_deref());
        if self.report.is_none() {
            return Outcome::failed(primary, state);
        }
        let Ok(plan) = self.snapshot() else {
            return Outcome::failed(primary, state);
        };
        let mut state = frozen_state(&plan, self.check);
        state.set_operation_id(report.operation_id.as_deref());
        match plan.acquire() {
            Ok(inner) => Session::new(inner, state, self.check, self.write_if_changed)
                .finish_failure(primary, report),
            Err(message) => Outcome {
                output_update: None,
                inner: Box::new(engine::RunOutcome::failed(
                    RunFailure::new(primary).with_related(Some(OperationFailure::new(
                        OperationCode::ArtifactLockFailed,
                        message,
                    ))),
                    state,
                )),
            },
        }
    }

    fn snapshot(&self) -> Result<engine::PublicationPlan, String> {
        engine::PublicationPlan::snapshot(
            engine::PublicationPolicy::cli(),
            self.ir.as_deref(),
            self.output.as_deref(),
            self.report.as_deref(),
        )
    }

    fn provisional_state(&self) -> engine::RunState {
        pending_state(self.output.clone(), self.report.clone(), self.check)
    }
}

fn pending_state(
    output: Option<PathBuf>,
    report: Option<PathBuf>,
    check: bool,
) -> engine::RunState {
    let output = match output {
        Some(path) => engine::DeliveryState::pending(engine::DeliveryKind::OutputFile, Some(path)),
        None if check => engine::DeliveryState::NotRequested,
        None => engine::DeliveryState::pending(engine::DeliveryKind::StandardOutput, None),
    };
    let report = report.map_or(engine::DeliveryState::NotRequested, |path| {
        engine::DeliveryState::pending(engine::DeliveryKind::Report, Some(path))
    });
    engine::RunState::new(output, report)
}

fn frozen_state(plan: &engine::PublicationPlan, check: bool) -> engine::RunState {
    pending_state(
        plan.targets()
            .output()
            .map(|target| target.path().to_owned()),
        plan.targets()
            .report()
            .map(|target| target.path().to_owned()),
        check,
    )
}

/// Owned diagnostic information about the input captured by a request.
#[derive(Debug)]
pub struct IrTarget {
    requested: PathBuf,
    was_present: bool,
}

impl IrTarget {
    /// The absolute input spelling captured at snapshot time.
    pub fn requested_path(&self) -> &std::path::Path {
        &self.requested
    }
    /// Whether the input existed when its identity was captured.
    pub fn was_present_at_snapshot(&self) -> bool {
        self.was_present
    }
}

/// A command's locked publication session and private delivery state.
///
/// Perform one primary output/check attempt in the requested mode. A repeated or wrong-mode
/// operation fails without replacing the retained delivery evidence. Report recovery may repeat.
#[derive(Debug)]
pub struct Session {
    inner: engine::PublicationSession,
    state: engine::RunState,
    report_failure: Option<OperationFailure>,
    check: bool,
    write_if_changed: bool,
    output_update: Option<ArtifactUpdate>,
    output_attempted: bool,
}

impl Session {
    fn new(
        inner: engine::PublicationSession,
        state: engine::RunState,
        check: bool,
        write_if_changed: bool,
    ) -> Self {
        Self {
            inner,
            state,
            report_failure: None,
            check,
            write_if_changed,
            output_update: None,
            output_attempted: false,
        }
    }

    /// Copy input information for diagnostics without lending the publication identity.
    pub fn ir_target(&self) -> Option<IrTarget> {
        self.inner.targets().ir().map(|target| IrTarget {
            requested: target.requested_path().to_owned(),
            was_present: target.was_present_at_snapshot(),
        })
    }

    /// Copy the frozen output path, or return `None` for standard output.
    pub fn output_path(&self) -> Option<PathBuf> {
        self.inner
            .targets()
            .output()
            .map(|target| target.path().to_owned())
    }

    /// Adopt generation correlation for both engine events and the eventual outcome.
    /// A report without an identifier leaves established correlation unchanged.
    pub fn observe_report(&mut self, report: &GenerationReport) {
        if let Some(operation_id) = report.operation_id.as_deref() {
            self.state.set_operation_id(Some(operation_id));
            self.inner.set_operation_id(Some(operation_id));
        }
    }

    /// Revalidate every captured artifact identity.
    ///
    /// # Errors
    ///
    /// Returns a message if a captured artifact identity no longer matches its snapshot.
    pub fn revalidate(&self) -> Result<(), String> {
        self.inner.revalidate()
    }

    /// Open the captured input with the engine's identity checks.
    ///
    /// # Errors
    ///
    /// Returns an error if the captured input cannot be opened safely.
    pub fn open_ir(&self) -> Result<File, IrArtifactOpenError> {
        self.inner.open_ir()
    }

    /// Open the frozen input role for text comparison, rejecting final symlinks and FIFOs.
    ///
    /// # Errors
    ///
    /// Returns an error if the input is absent, unsafe, or cannot be opened.
    pub fn open_text_input(&self) -> Result<File, IrArtifactOpenError> {
        self.inner.open_text_input()
    }

    /// Check output bytes. Record verification only when the caller's other policies accept it.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects the check or reading/comparing fails.
    pub fn check_output(
        &mut self,
        artifact: &RustArtifact,
        accepted: bool,
    ) -> Result<ArtifactStatus, OperationFailure> {
        self.check_text_output(artifact.as_text(), accepted)
    }

    /// Check exact text bytes under the same path and caller-policy guards as Rust output.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects the check or reading/comparing fails.
    pub fn check_text_output(
        &mut self,
        artifact: &TextArtifact,
        accepted: bool,
    ) -> Result<ArtifactStatus, OperationFailure> {
        self.begin_output(true, true, false)?;
        let status = self
            .inner
            .check_text_output(artifact)
            .map_err(|message| OperationFailure::new(OperationCode::OutputCheckFailed, message))?;
        if accepted && status == ArtifactStatus::Current {
            self.state.output = engine::DeliveryState::Verified(text_receipt(
                artifact,
                engine::DeliveryKind::OutputFile,
                self.output_path(),
            ));
        }
        Ok(status)
    }

    /// Publish the output file and retain its receipt, including uncertain/durability failures.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or delivery fails.
    pub fn publish_output(&mut self, artifact: &RustArtifact) -> Result<(), OperationFailure> {
        self.publish_text_output(artifact.as_text())
    }

    /// Publish exact text without parsing or formatting, retaining actual delivery evidence.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or delivery fails.
    pub fn publish_text_output(&mut self, artifact: &TextArtifact) -> Result<(), OperationFailure> {
        self.begin_output(false, true, false)?;
        let attempt = self.inner.publish_text_output(artifact);
        if matches!(attempt.delivery, engine::DeliveryState::Published(_)) {
            self.output_update = Some(ArtifactUpdate::Replaced);
        }
        self.state.output = attempt.delivery;
        attempt.failure.map_or(Ok(()), Err)
    }

    /// Retain and synchronize equal file contents, or atomically replace different bytes.
    /// The retained delivery receipt also covers accepted unchanged contents; the typed result
    /// distinguishes that case from replacement. Report delivery remains independent.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or delivery fails.
    pub fn publish_output_if_changed(
        &mut self,
        artifact: &RustArtifact,
    ) -> Result<ArtifactUpdate, OperationFailure> {
        self.publish_text_output_if_changed(artifact.as_text())
    }

    /// Synchronize equal text without replacement, or atomically publish changed bytes.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or delivery fails.
    pub fn publish_text_output_if_changed(
        &mut self,
        artifact: &TextArtifact,
    ) -> Result<ArtifactUpdate, OperationFailure> {
        self.begin_output(false, true, true)?;
        let (attempt, update) = self.inner.publish_text_output_if_changed(artifact);
        self.state.output = attempt.delivery;
        self.output_update = update;
        match attempt.failure {
            Some(failure) => Err(failure),
            None => update.ok_or_else(|| {
                OperationFailure::new(
                    OperationCode::OutputWriteFailed,
                    "successful output delivery did not identify its filesystem update",
                )
            }),
        }
    }

    /// Whether file or standard-output bytes were positively delivered, even if not durable.
    /// Conditional delivery includes accepted existing bytes without replacement.
    pub fn output_published(&self) -> bool {
        matches!(self.state.output, engine::DeliveryState::Published(_))
    }

    /// Write to the caller-selected standard-output writer, preserving uncertain-prefix errors.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects output, revalidation fails, or writing
    /// fails (possibly after writing a prefix).
    pub fn write_stdout<W: Write>(
        &mut self,
        artifact: &RustArtifact,
        writer: &mut W,
    ) -> Result<(), OperationFailure> {
        self.write_text_stdout_labeled(artifact.as_text(), writer, "generated bindings")
    }

    /// Write exact text to the selected stdout writer, preserving uncertain-prefix failures.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects output, revalidation fails, or writing
    /// fails (possibly after writing a prefix).
    pub fn write_text_stdout<W: Write>(
        &mut self,
        artifact: &TextArtifact,
        writer: &mut W,
    ) -> Result<(), OperationFailure> {
        self.write_text_stdout_labeled(artifact, writer, "output")
    }

    fn write_text_stdout_labeled<W: Write>(
        &mut self,
        artifact: &TextArtifact,
        writer: &mut W,
        label: &str,
    ) -> Result<(), OperationFailure> {
        self.begin_output(false, false, false)?;
        self.inner.revalidate().map_err(|error| {
            OperationFailure::new(
                OperationCode::ArtifactRevalidationFailed,
                format!("Artifact revalidation failed before output publication: {error}"),
            )
        })?;
        if let Err(error) = writer.write_all(artifact.bytes()) {
            let message = format!(
                "Failed to write {label} to stdout; a prefix may have been delivered: {error}"
            );
            self.state.output = engine::DeliveryState::PossiblyPublished {
                kind: engine::DeliveryKind::StandardOutput,
                path: None,
                staged_path: None,
                message: message.clone(),
            };
            return Err(OperationFailure::new(
                OperationCode::OutputPublicationUncertain,
                message,
            ));
        }
        self.state.output = engine::DeliveryState::Published(text_receipt(
            artifact,
            engine::DeliveryKind::StandardOutput,
            None,
        ));
        Ok(())
    }

    fn begin_output(
        &mut self,
        check: bool,
        file: bool,
        write_if_changed: bool,
    ) -> Result<(), OperationFailure> {
        if self.check != check
            || self.write_if_changed != write_if_changed
            || self.inner.targets().output().is_some() != file
        {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "publication session does not permit this output operation",
            ));
        }
        if self.output_attempted {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "publication session already attempted its output operation",
            ));
        }
        self.output_attempted = true;
        Ok(())
    }

    /// Publish the caller's report, replacing the retained report-delivery attempt.
    pub fn publish_report(&mut self, report: &GenerationReport) -> Option<OperationFailure> {
        self.observe_report(report);
        let attempt = self.inner.publish_report(report);
        self.state.report = attempt.delivery;
        self.report_failure = attempt.failure;
        self.report_failure.clone()
    }

    /// Publish a recovery report under the engine's independently-safe report-target policy.
    pub fn publish_report_recovery(
        &mut self,
        report: &GenerationReport,
    ) -> Option<OperationFailure> {
        self.observe_report(report);
        let attempt = self.inner.publish_report_recovery(report);
        self.state.report = attempt.delivery;
        self.report_failure = attempt.failure;
        self.report_failure.clone()
    }

    /// Finalize ordered caller failures, followed by the most recent report failure.
    /// Callers must include failures returned by output/check operations and their own policies.
    /// Empty failures cannot certify incomplete requested deliveries as successful.
    pub fn finish(self, mut failures: Vec<OperationFailure>) -> Outcome {
        failures.extend(self.report_failure);
        if failures.is_empty()
            && (!matches!(
                self.state.output,
                engine::DeliveryState::Published(_) | engine::DeliveryState::Verified(_)
            ) || !matches!(
                self.state.report,
                engine::DeliveryState::NotRequested | engine::DeliveryState::Published(_)
            ))
        {
            failures.push(OperationFailure::new(
                OperationCode::InvalidArguments,
                "publication session finished before requested delivery completed",
            ));
        }
        let inner = if failures.is_empty() {
            engine::RunOutcome::success(self.state)
        } else {
            let primary = failures.remove(0);
            engine::RunOutcome::failed(
                RunFailure {
                    primary,
                    related: failures,
                },
                self.state,
            )
        };
        Outcome {
            inner: Box::new(inner),
            output_update: self.output_update,
        }
    }

    /// Attempt a caller-authored failure report and finalize the original failure first.
    pub fn finish_failure(
        mut self,
        primary: OperationFailure,
        report: GenerationReport,
    ) -> Outcome {
        self.publish_report_recovery(&report);
        self.finish(vec![primary])
    }
}

fn receipt(
    artifact: &RustArtifact,
    kind: engine::DeliveryKind,
    path: Option<PathBuf>,
) -> engine::DeliveryReceipt {
    text_receipt(artifact.as_text(), kind, path)
}

fn text_receipt(
    artifact: &TextArtifact,
    kind: engine::DeliveryKind,
    path: Option<PathBuf>,
) -> engine::DeliveryReceipt {
    engine::DeliveryReceipt {
        kind,
        path,
        hash: artifact.hash(),
        bytes: artifact.len(),
        durability: engine::DeliveryDurability::NotApplicable,
    }
}

/// Read-only command outcome with private delivery state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    inner: Box<engine::RunOutcome>,
    output_update: Option<ArtifactUpdate>,
}

impl Outcome {
    fn failed(primary: OperationFailure, state: engine::RunState) -> Self {
        Self {
            inner: Box::new(engine::RunOutcome::failed(RunFailure::new(primary), state)),
            output_update: None,
        }
    }
    /// Whether the file-delivery attempt replaced or retained current bytes, when known.
    /// Consult the failure/exit class separately: synchronization may still have failed.
    pub const fn output_update(&self) -> Option<ArtifactUpdate> {
        self.output_update
    }
    /// Stable command exit classification.
    pub fn exit_class(&self) -> ExitClass {
        self.inner.exit_class()
    }
    /// Ordered primary and related failures, if any.
    pub fn failure(&self) -> Option<&RunFailure> {
        self.inner.failure()
    }
    /// Generation correlation, or `unavailable` before generation establishes it.
    pub fn operation_id(&self) -> &str {
        self.inner.operation_id()
    }
    /// Preserve the traditional string-error command interface.
    ///
    /// # Errors
    ///
    /// Returns the legacy failure message when this outcome did not succeed.
    pub fn into_legacy_result(self) -> Result<(), String> {
        self.inner.into_legacy_result()
    }
}

/// Compatibility bridge for the existing detailed CLI return identity.
impl From<Outcome> for engine::RunOutcome {
    fn from(outcome: Outcome) -> Self {
        *outcome.inner
    }
}
