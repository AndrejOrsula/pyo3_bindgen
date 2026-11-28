//! Coordinate Rust output, semantic manifests, and optional analysis JSON in one session.

use super::{
    AnalysisDeliveryState, ArtifactStatus, ArtifactUpdate, ExitClass, GenerationReport,
    IrArtifactOpenError, IrTarget, OperationCode, OperationFailure, Outcome, Request,
    SemanticDeliveryState, SemanticOperationFailure, Session, engine,
};
use crate::selection::SelectionOutput;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A command request extended with a required semantic-file destination.
#[derive(Debug)]
pub struct SemanticRequest {
    base: Request,
    semantic: PathBuf,
    analysis: Option<PathBuf>,
}

impl SemanticRequest {
    pub(super) fn new(base: Request, semantic: PathBuf) -> Self {
        Self {
            base,
            semantic,
            analysis: None,
        }
    }

    /// Also deliver the analysis bytes from the same generated bundle.
    #[must_use]
    pub fn with_analysis(mut self, path: impl Into<PathBuf>) -> Self {
        self.analysis = Some(path.into());
        self
    }

    fn pending_analysis(&self) -> AnalysisDeliveryState {
        self.analysis
            .as_ref()
            .map_or(AnalysisDeliveryState::NotRequested, |path| {
                AnalysisDeliveryState::NotPublished { path: path.clone() }
            })
    }

    fn pending_semantic(&self) -> SemanticDeliveryState {
        SemanticDeliveryState::NotPublished {
            path: self.semantic.clone(),
        }
    }

    fn snapshot(&self) -> Result<engine::PublicationPlan, String> {
        engine::PublicationPlan::snapshot_with_semantic(
            engine::PublicationPolicy::cli(),
            self.base.ir.as_deref(),
            self.base.output.as_deref(),
            self.base.report.as_deref(),
            &self.semantic,
            self.analysis.as_deref(),
        )
    }

    /// Validate the request, secure its destinations, and start a session.
    ///
    /// # Errors
    ///
    /// Returns an outcome if the request is invalid, an artifact path is unsafe, or lock
    /// acquisition fails.
    pub fn start(self) -> Result<SemanticSession, SemanticOutcome> {
        if let Err(failure) = self.base.validate() {
            return Err(self.reject(failure.into()));
        }
        let plan = match self.snapshot() {
            Ok(plan) => plan,
            Err(message) => {
                return Err(self.reject(
                    OperationFailure::new(OperationCode::UnsafeArtifactPath, message).into(),
                ));
            }
        };
        let semantic = match frozen_semantic(&plan) {
            Ok(state) => state,
            Err(failure) => return Err(self.reject(failure.into())),
        };
        let analysis = frozen_analysis(&plan);
        let state = super::frozen_state(&plan, self.base.check);
        match plan.acquire() {
            Ok(inner) => Ok(SemanticSession::new(
                Session::new(inner, state, self.base.check, self.base.write_if_changed),
                semantic,
                analysis,
            )),
            Err(message) => Err(SemanticOutcome::failed(
                OperationFailure::new(OperationCode::ArtifactLockFailed, message).into(),
                Vec::new(),
                state,
                semantic,
                analysis,
            )),
        }
    }

    /// Reject without writing and retain the requested targets.
    pub fn reject(self, primary: SemanticOperationFailure) -> SemanticOutcome {
        SemanticOutcome::failed(
            primary,
            Vec::new(),
            self.base.provisional_state(),
            self.pending_semantic(),
            self.pending_analysis(),
        )
    }

    /// Attempt a recovery report only when the complete target set is independently safe.
    pub fn reject_with_report(
        self,
        primary: SemanticOperationFailure,
        report: GenerationReport,
    ) -> SemanticOutcome {
        let mut provisional = self.base.provisional_state();
        provisional.set_operation_id(report.operation_id.as_deref());
        let pending = self.pending_semantic();
        let pending_analysis = self.pending_analysis();
        if self.base.report.is_none() {
            return SemanticOutcome::failed(
                primary,
                Vec::new(),
                provisional,
                pending,
                pending_analysis,
            );
        }
        let Ok(plan) = self.snapshot() else {
            return SemanticOutcome::failed(
                primary,
                Vec::new(),
                provisional,
                pending,
                pending_analysis,
            );
        };
        let Ok(semantic) = frozen_semantic(&plan) else {
            return SemanticOutcome::failed(
                primary,
                Vec::new(),
                provisional,
                pending,
                pending_analysis,
            );
        };
        let analysis = frozen_analysis(&plan);
        let mut state = super::frozen_state(&plan, self.base.check);
        state.set_operation_id(report.operation_id.as_deref());
        match plan.acquire() {
            Ok(inner) => SemanticSession::new(
                Session::new(inner, state, self.base.check, self.base.write_if_changed),
                semantic,
                analysis,
            )
            .finish_failure(primary, report),
            Err(message) => SemanticOutcome::failed(
                primary,
                vec![OperationFailure::new(OperationCode::ArtifactLockFailed, message).into()],
                state,
                semantic,
                analysis,
            ),
        }
    }
}

fn frozen_analysis(plan: &engine::PublicationPlan) -> AnalysisDeliveryState {
    plan.targets()
        .analysis()
        .map_or(AnalysisDeliveryState::NotRequested, |path| {
            AnalysisDeliveryState::NotPublished {
                path: path.to_owned(),
            }
        })
}

fn frozen_semantic(
    plan: &engine::PublicationPlan,
) -> Result<SemanticDeliveryState, OperationFailure> {
    plan.targets()
        .semantic()
        .map(|path| SemanticDeliveryState::NotPublished {
            path: path.to_owned(),
        })
        .ok_or_else(|| {
            OperationFailure::new(
                OperationCode::InvalidArguments,
                "semantic plan omitted its requested destination",
            )
        })
}

/// Separate comparison results for Rust, the semantic manifest and optional analysis JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticCheck {
    output: ArtifactStatus,
    semantic: ArtifactStatus,
    analysis: Option<ArtifactStatus>,
}

impl SemanticCheck {
    /// Status of the generated Rust artifact.
    #[must_use]
    pub const fn output(&self) -> ArtifactStatus {
        self.output
    }
    /// Status of the semantic manifest.
    #[must_use]
    pub const fn semantic(&self) -> ArtifactStatus {
        self.semantic
    }
    /// Status of the optional analysis JSON file, when it was requested.
    #[must_use]
    pub const fn analysis(&self) -> Option<ArtifactStatus> {
        self.analysis
    }
}

/// Holds the engine lock set during delivery or checking. Repeated calls and wrong-mode
/// calls preserve the last failed attempt.
#[derive(Debug)]
pub struct SemanticSession {
    base: Session,
    semantic: SemanticDeliveryState,
    analysis: AnalysisDeliveryState,
    attempted: bool,
    attempt_failure: Option<SemanticOperationFailure>,
}

impl SemanticSession {
    fn new(
        base: Session,
        semantic: SemanticDeliveryState,
        analysis: AnalysisDeliveryState,
    ) -> Self {
        Self {
            base,
            semantic,
            analysis,
            attempted: false,
            attempt_failure: None,
        }
    }

    /// Copy captured input diagnostics without exposing its filesystem identity.
    #[must_use]
    pub fn ir_target(&self) -> Option<IrTarget> {
        self.base.ir_target()
    }
    /// Copy the frozen Rust output path, or return `None` for standard output.
    #[must_use]
    pub fn output_path(&self) -> Option<PathBuf> {
        self.base.output_path()
    }
    /// Copy the frozen semantic manifest path.
    pub fn semantic_path(&self) -> Option<PathBuf> {
        self.base.inner.targets().semantic().map(Path::to_owned)
    }
    /// Revalidate all captured artifact identities.
    ///
    /// # Errors
    ///
    /// Returns a message if a captured artifact identity no longer matches its snapshot.
    pub fn revalidate(&self) -> Result<(), String> {
        self.base.revalidate()
    }
    /// Open the captured input with the engine's identity checks.
    ///
    /// # Errors
    ///
    /// Returns an error if the captured input cannot be opened safely.
    pub fn open_ir(&self) -> Result<File, IrArtifactOpenError> {
        self.base.open_ir()
    }
    /// Adopt generation correlation for engine events and the eventual outcome.
    pub fn observe_report(&mut self, report: &GenerationReport) {
        self.base.observe_report(report);
    }
    /// Whether Rust output bytes were positively delivered, even if not durable.
    #[must_use]
    pub fn output_published(&self) -> bool {
        self.base.output_published()
    }

    /// Copy the frozen destination path for the analysis JSON file.
    pub fn analysis_path(&self) -> Option<PathBuf> {
        self.base.inner.targets().analysis().map(Path::to_owned)
    }

    fn begin(
        &mut self,
        check: bool,
        file: bool,
        output: &SelectionOutput,
    ) -> Result<(), SemanticOperationFailure> {
        if self.base.check != check || self.base.output_path().is_some() != file {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "semantic publication session does not permit this output operation",
            )
            .into());
        }
        if self.attempted {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "semantic publication session already attempted its output operation",
            )
            .into());
        }
        if self.analysis_path().is_some() != output.analysis_artifact().is_some() {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "semantic bundle and publication analysis request differ",
            )
            .into());
        }
        self.attempted = true;
        Ok(())
    }

    fn remember<T>(
        &mut self,
        result: Result<T, SemanticOperationFailure>,
    ) -> Result<T, SemanticOperationFailure> {
        if let Err(failure) = &result {
            self.attempt_failure = Some(failure.clone());
        }
        result
    }

    fn publish_sidecar(
        &mut self,
        output: &SelectionOutput,
    ) -> Result<(), SemanticOperationFailure> {
        let (state, failure) = self
            .base
            .inner
            .publish_semantic(output.selected().manifest_artifact())
            .into_parts();
        self.semantic = state;
        self.remember(failure.map_or(Ok(()), Err))?;
        if let Some(analysis) = output.analysis_artifact() {
            let (state, failure) = self.base.inner.publish_analysis(analysis).into_parts();
            self.analysis = state;
            self.remember(failure.map_or(Ok(()), |error| Err(error.into())))?;
        }
        Ok(())
    }

    /// Deliver Rust with its replacement/unchanged policy, then the semantic manifest and optional analysis JSON file.
    /// Any primary failure prevents writing the manifest and analysis JSON; reports remain independently recoverable.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or any requested delivery
    /// fails.
    pub fn publish_output(
        &mut self,
        output: &SelectionOutput,
    ) -> Result<(), SemanticOperationFailure> {
        self.begin(false, true, output)?;
        self.base
            .observe_report(&output.selected().generated().report);
        let artifact = &output.selected().generated().artifact;
        let result = if self.base.write_if_changed {
            self.base.publish_output_if_changed(artifact).map(|_| ())
        } else {
            self.base.publish_output(artifact)
        };
        self.remember(result.map_err(Into::into))?;
        self.publish_sidecar(output)
    }

    /// Deliver Rust to the supplied writer, then semantic and optional analysis files.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects output, writing fails, or a requested
    /// manifest or analysis JSON delivery fails.
    pub fn write_stdout<W: Write>(
        &mut self,
        output: &SelectionOutput,
        writer: &mut W,
    ) -> Result<(), SemanticOperationFailure> {
        self.begin(false, false, output)?;
        self.base
            .observe_report(&output.selected().generated().report);
        let result = self
            .base
            .write_stdout(&output.selected().generated().artifact, writer);
        self.remember(result.map_err(Into::into))?;
        self.publish_sidecar(output)
    }

    /// Verify only after caller acceptance and every requested generated file compares current.
    /// Missing/unreadable files retain the existing typed check-error behavior.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects the check or comparing an artifact
    /// fails.
    pub fn check_output(
        &mut self,
        output: &SelectionOutput,
        accepted: bool,
    ) -> Result<SemanticCheck, SemanticOperationFailure> {
        self.begin(true, true, output)?;
        self.base
            .observe_report(&output.selected().generated().report);
        let artifact = &output.selected().generated().artifact;
        let result = self.base.check_output(artifact, false);
        let rust = self.remember(result.map_err(Into::into))?;
        let result = self.base.inner.check_semantic(
            output.selected().manifest_artifact(),
            accepted && rust == ArtifactStatus::Current,
        );
        let (semantic, semantic_state) = self.remember(result)?;
        let (analysis, analysis_state) = if let Some(artifact) = output.analysis_artifact() {
            let result = self
                .base
                .inner
                .check_analysis(
                    artifact,
                    accepted
                        && rust == ArtifactStatus::Current
                        && semantic == ArtifactStatus::Current,
                )
                .map_err(Into::into);
            let (status, state) = self.remember(result)?;
            (Some(status), state)
        } else {
            (None, AnalysisDeliveryState::NotRequested)
        };
        let current = accepted
            && rust == ArtifactStatus::Current
            && semantic == ArtifactStatus::Current
            && analysis.is_none_or(|status| status == ArtifactStatus::Current);
        if current {
            self.semantic = semantic_state;
            self.analysis = analysis_state;
            self.base.state.output = engine::DeliveryState::Verified(super::receipt(
                artifact,
                engine::DeliveryKind::OutputFile,
                self.base.output_path(),
            ));
        }
        Ok(SemanticCheck {
            output: rust,
            semantic,
            analysis,
        })
    }

    /// Publish a report when this request has a configured report target.
    ///
    /// Replaces the retained report attempt and returns its failure, if publication failed.
    /// Returns `None` when the attempt succeeds or no report target was configured.
    pub fn publish_report(
        &mut self,
        report: &GenerationReport,
    ) -> Option<SemanticOperationFailure> {
        self.base.publish_report(report).map(Into::into)
    }

    /// Attempt report recovery under the independently safe report-target policy.
    ///
    /// Replaces the retained report attempt and returns its failure, if recovery failed.
    /// Returns `None` when the attempt succeeds or no report target was configured.
    pub fn publish_report_recovery(
        &mut self,
        report: &GenerationReport,
    ) -> Option<SemanticOperationFailure> {
        self.base.publish_report_recovery(report).map(Into::into)
    }

    /// Finalize retained attempt/report failures. Incomplete requested deliveries cannot succeed.
    pub fn finish(self) -> SemanticOutcome {
        self.complete(None)
    }

    /// Preserve a caller's rejection first, attempt its recovery report, and finalize all evidence.
    pub fn finish_failure(
        mut self,
        primary: SemanticOperationFailure,
        report: GenerationReport,
    ) -> SemanticOutcome {
        self.base.publish_report_recovery(&report);
        self.complete(Some(primary))
    }

    fn complete(mut self, primary: Option<SemanticOperationFailure>) -> SemanticOutcome {
        let mut failures: Vec<_> = primary.into_iter().collect();
        if let Some(attempt) = self.attempt_failure {
            // Recovery commonly receives the error returned by the retained attempt.
            // Keep that failure once while preserving a distinct caller rejection first.
            if failures.first() != Some(&attempt) {
                failures.push(attempt);
            }
        }
        failures.extend(self.base.report_failure.take().map(Into::into));
        if failures.is_empty()
            && (!matches!(
                self.semantic,
                SemanticDeliveryState::Published(_) | SemanticDeliveryState::Verified(_)
            ) || !matches!(
                self.analysis,
                AnalysisDeliveryState::NotRequested
                    | AnalysisDeliveryState::Published(_)
                    | AnalysisDeliveryState::Verified(_)
            ))
        {
            failures.push(
                OperationFailure::new(
                    OperationCode::InvalidArguments,
                    "semantic publication session finished before requested delivery completed",
                )
                .into(),
            );
        }
        let legacy = self.base.finish(
            failures
                .iter()
                .cloned()
                .map(SemanticOperationFailure::into_legacy_failure)
                .collect(),
        );
        SemanticOutcome::from_parts(legacy, self.semantic, self.analysis, failures)
    }
}

/// Ordered failures without reducing semantic-specific categories to legacy output codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticRunFailure {
    primary: SemanticOperationFailure,
    related: Vec<SemanticOperationFailure>,
}

impl SemanticRunFailure {
    /// Return the primary failure.
    #[must_use]
    pub const fn primary(&self) -> &SemanticOperationFailure {
        &self.primary
    }
    /// Return the additional failures in their recorded order.
    #[must_use]
    pub fn related(&self) -> &[SemanticOperationFailure] {
        &self.related
    }
    /// Format the primary message followed by each related failure message.
    #[must_use]
    pub fn message(&self) -> String {
        let mut message = self.primary.message().to_owned();
        for related in &self.related {
            message.push_str("\nAdditionally, ");
            message.push_str(related.message());
        }
        message
    }
}

/// Semantic-aware command outcome with an explicit compatibility conversion.
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticOutcome {
    inner: Box<OutcomeData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutcomeData {
    legacy: Outcome,
    semantic: SemanticDeliveryState,
    analysis: AnalysisDeliveryState,
    failure: Option<SemanticRunFailure>,
}

impl SemanticOutcome {
    fn failed(
        primary: SemanticOperationFailure,
        related: Vec<SemanticOperationFailure>,
        state: engine::RunState,
        semantic: SemanticDeliveryState,
        analysis: AnalysisDeliveryState,
    ) -> Self {
        let legacy_failure = engine::RunFailure {
            primary: primary.clone().into_legacy_failure(),
            related: related
                .iter()
                .cloned()
                .map(SemanticOperationFailure::into_legacy_failure)
                .collect(),
        };
        let legacy = Outcome {
            inner: Box::new(engine::RunOutcome::failed(legacy_failure, state)),
            output_update: None,
        };
        Self {
            inner: Box::new(OutcomeData {
                legacy,
                semantic,
                analysis,
                failure: Some(SemanticRunFailure { primary, related }),
            }),
        }
    }

    fn from_parts(
        legacy: Outcome,
        semantic: SemanticDeliveryState,
        analysis: AnalysisDeliveryState,
        mut failures: Vec<SemanticOperationFailure>,
    ) -> Self {
        if failures.is_empty() {
            if let Some(failure) = legacy.failure() {
                failures.push(failure.primary.clone().into());
                failures.extend(failure.related.iter().cloned().map(Into::into));
            }
        }
        let mut failures = failures.into_iter();
        let failure = failures.next().map(|primary| SemanticRunFailure {
            primary,
            related: failures.collect(),
        });
        Self {
            inner: Box::new(OutcomeData {
                legacy,
                semantic,
                analysis,
                failure,
            }),
        }
    }

    /// Delivery state of the optional analysis JSON file.
    #[must_use]
    pub fn analysis_delivery(&self) -> &AnalysisDeliveryState {
        &self.inner.analysis
    }

    /// Stable command exit classification, including partial manifest or analysis JSON delivery.
    #[must_use]
    pub fn exit_class(&self) -> ExitClass {
        if self.inner.failure.is_some()
            && matches!(
                self.inner.semantic,
                SemanticDeliveryState::Published(_)
                    | SemanticDeliveryState::PossiblyPublished { .. }
            )
        {
            ExitClass::PartialPublication
        } else {
            self.inner.legacy.exit_class()
        }
    }
    /// Ordered primary and related failures, if any.
    #[must_use]
    pub fn failure(&self) -> Option<&SemanticRunFailure> {
        self.inner.failure.as_ref()
    }
    /// Generation correlation, or `unavailable` before generation establishes it.
    #[must_use]
    pub fn operation_id(&self) -> &str {
        self.inner.legacy.operation_id()
    }
    /// Rust output update when known; consult failure state for synchronization errors.
    #[must_use]
    pub fn output_update(&self) -> Option<ArtifactUpdate> {
        self.inner.legacy.output_update()
    }
    /// Delivery state of the semantic manifest.
    #[must_use]
    pub fn semantic_delivery(&self) -> &SemanticDeliveryState {
        &self.inner.semantic
    }

    /// Preserve exit class and Rust/report state; omit the extra receipt and reduce its codes.
    pub fn into_legacy_outcome(self) -> engine::RunOutcome {
        let partial = self.exit_class() == ExitClass::PartialPublication;
        let outcome: engine::RunOutcome = self.inner.legacy.into();
        match (partial, outcome) {
            (true, engine::RunOutcome::Failure { failure, state }) => {
                engine::RunOutcome::PartialSuccess { failure, state }
            }
            (_, outcome) => outcome,
        }
    }

    /// Convert to the compatibility result, preserving the legacy failure message.
    ///
    /// # Errors
    ///
    /// Returns the legacy failure message when this outcome did not succeed.
    pub fn into_legacy_result(self) -> Result<(), String> {
        self.into_legacy_outcome().into_legacy_result()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_semantic_keeps_partial_classification_in_the_legacy_conversion() {
        let failure = SemanticOperationFailure::new(
            super::super::SemanticOperationCode::PublicationUncertain,
            "semantic replacement is uncertain",
        );
        let state = engine::RunState::new(
            engine::DeliveryState::NotRequested,
            engine::DeliveryState::NotRequested,
        );
        let semantic = SemanticDeliveryState::PossiblyPublished {
            path: "semantic.json".into(),
            staged_path: "retained.tmp".into(),
            message: failure.message().to_owned(),
        };
        let outcome = SemanticOutcome::failed(
            failure,
            Vec::new(),
            state,
            semantic,
            AnalysisDeliveryState::NotRequested,
        );
        assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
        assert!(matches!(
            outcome.semantic_delivery(),
            SemanticDeliveryState::PossiblyPublished { .. }
        ));
        let legacy = outcome.into_legacy_outcome();
        assert_eq!(ExitClass::from(&legacy), ExitClass::PartialPublication);
        assert_eq!(
            legacy
                .failure()
                .expect("test outcome should retain its failure")
                .primary
                .code,
            OperationCode::OutputPublicationUncertain
        );
        assert!(matches!(
            legacy.state().report,
            engine::DeliveryState::NotRequested
        ));
    }
}
