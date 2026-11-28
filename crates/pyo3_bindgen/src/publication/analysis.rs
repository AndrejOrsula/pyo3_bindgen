//! Coordinate Rust output and analysis JSON delivery in one session.

use super::{
    AnalysisDeliveryState, AnalysisOperationFailure, ArtifactStatus, ArtifactUpdate, ExitClass,
    GenerationReport, IrArtifactOpenError, IrTarget, OperationCode, OperationFailure, Outcome,
    Request, Session, engine,
};
use crate::analysis::AnalysisOutput;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A command request extended with a required analysis-file destination.
#[derive(Debug)]
pub struct AnalysisRequest {
    base: Request,
    analysis: PathBuf,
}

impl AnalysisRequest {
    pub(super) fn new(base: Request, analysis: PathBuf) -> Self {
        Self { base, analysis }
    }

    fn pending_analysis(&self) -> AnalysisDeliveryState {
        AnalysisDeliveryState::NotPublished {
            path: self.analysis.clone(),
        }
    }

    fn snapshot(&self) -> Result<engine::PublicationPlan, String> {
        engine::PublicationPlan::snapshot_with_analysis(
            engine::PublicationPolicy::cli(),
            self.base.ir.as_deref(),
            self.base.output.as_deref(),
            self.base.report.as_deref(),
            &self.analysis,
        )
    }

    /// Validate the request, secure its four destinations, and start a session.
    ///
    /// # Errors
    ///
    /// Returns an outcome if the request is invalid, an artifact path is unsafe, or lock
    /// acquisition fails.
    pub fn start(self) -> Result<AnalysisSession, AnalysisOutcome> {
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
        let analysis = match frozen_analysis(&plan) {
            Ok(state) => state,
            Err(failure) => return Err(self.reject(failure.into())),
        };
        let state = super::frozen_state(&plan, self.base.check);
        match plan.acquire() {
            Ok(inner) => Ok(AnalysisSession::new(
                Session::new(inner, state, self.base.check, self.base.write_if_changed),
                analysis,
            )),
            Err(message) => Err(AnalysisOutcome::failed(
                OperationFailure::new(OperationCode::ArtifactLockFailed, message).into(),
                Vec::new(),
                state,
                analysis,
            )),
        }
    }

    /// Reject without writing and retain the requested targets.
    pub fn reject(self, primary: AnalysisOperationFailure) -> AnalysisOutcome {
        AnalysisOutcome::failed(
            primary,
            Vec::new(),
            self.base.provisional_state(),
            self.pending_analysis(),
        )
    }

    /// Attempt a recovery report only when the complete four-target plan is independently safe.
    pub fn reject_with_report(
        self,
        primary: AnalysisOperationFailure,
        report: GenerationReport,
    ) -> AnalysisOutcome {
        let mut provisional = self.base.provisional_state();
        provisional.set_operation_id(report.operation_id.as_deref());
        let pending = self.pending_analysis();
        if self.base.report.is_none() {
            return AnalysisOutcome::failed(primary, Vec::new(), provisional, pending);
        }
        let Ok(plan) = self.snapshot() else {
            return AnalysisOutcome::failed(primary, Vec::new(), provisional, pending);
        };
        let Ok(analysis) = frozen_analysis(&plan) else {
            return AnalysisOutcome::failed(primary, Vec::new(), provisional, pending);
        };
        let mut state = super::frozen_state(&plan, self.base.check);
        state.set_operation_id(report.operation_id.as_deref());
        match plan.acquire() {
            Ok(inner) => AnalysisSession::new(
                Session::new(inner, state, self.base.check, self.base.write_if_changed),
                analysis,
            )
            .finish_failure(primary, report),
            Err(message) => AnalysisOutcome::failed(
                primary,
                vec![OperationFailure::new(OperationCode::ArtifactLockFailed, message).into()],
                state,
                analysis,
            ),
        }
    }
}

fn frozen_analysis(
    plan: &engine::PublicationPlan,
) -> Result<AnalysisDeliveryState, OperationFailure> {
    plan.targets()
        .analysis()
        .map(|path| AnalysisDeliveryState::NotPublished {
            path: path.to_owned(),
        })
        .ok_or_else(|| {
            OperationFailure::new(
                OperationCode::InvalidArguments,
                "analysis plan omitted its requested destination",
            )
        })
}

/// Separate comparison results for the canonical Rust and analysis artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalysisCheck {
    output: ArtifactStatus,
    analysis: ArtifactStatus,
}

impl AnalysisCheck {
    /// Status of the generated Rust artifact.
    #[must_use]
    pub const fn output(&self) -> ArtifactStatus {
        self.output
    }
    /// Status of the generated analysis JSON file.
    #[must_use]
    pub const fn analysis(&self) -> ArtifactStatus {
        self.analysis
    }
}

/// Holds the engine lock set for a paired delivery or check. Repeated calls and wrong-mode
/// calls preserve the last failed attempt.
#[derive(Debug)]
pub struct AnalysisSession {
    base: Session,
    analysis: AnalysisDeliveryState,
    attempted: bool,
    attempt_failure: Option<AnalysisOperationFailure>,
}

impl AnalysisSession {
    fn new(base: Session, analysis: AnalysisDeliveryState) -> Self {
        Self {
            base,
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
    /// Copy the frozen destination path for the analysis JSON file.
    pub fn analysis_path(&self) -> Option<PathBuf> {
        self.base.inner.targets().analysis().map(Path::to_owned)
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

    fn begin(&mut self, check: bool, file: bool) -> Result<(), AnalysisOperationFailure> {
        if self.base.check != check || self.base.output_path().is_some() != file {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "analysis publication session does not permit this output operation",
            )
            .into());
        }
        if self.attempted {
            return Err(OperationFailure::new(
                OperationCode::InvalidArguments,
                "analysis publication session already attempted its output operation",
            )
            .into());
        }
        self.attempted = true;
        Ok(())
    }

    fn remember<T>(
        &mut self,
        result: Result<T, AnalysisOperationFailure>,
    ) -> Result<T, AnalysisOperationFailure> {
        if let Err(failure) = &result {
            self.attempt_failure = Some(failure.clone());
        }
        result
    }

    fn publish_sidecar(&mut self, output: &AnalysisOutput) -> Result<(), AnalysisOperationFailure> {
        let (state, failure) = self
            .base
            .inner
            .publish_analysis(output.sidecar())
            .into_parts();
        self.analysis = state;
        self.remember(failure.map_or(Ok(()), Err))
    }

    /// Deliver canonical Rust first, using the requested replacement/unchanged policy, then the analysis JSON file.
    /// Any primary failure prevents writing the analysis JSON file; reports remain independently recoverable.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects publication or delivery fails.
    pub fn publish_output(
        &mut self,
        output: &AnalysisOutput,
    ) -> Result<(), AnalysisOperationFailure> {
        self.begin(false, true)?;
        self.base
            .observe_report(&output.analyzed().generated().report);
        let artifact = &output.analyzed().generated().artifact;
        let result = if self.base.write_if_changed {
            self.base.publish_output_if_changed(artifact).map(|_| ())
        } else {
            self.base.publish_output(artifact)
        };
        self.remember(result.map_err(Into::into))?;
        self.publish_sidecar(output)
    }

    /// Deliver Rust to the supplied writer, then the separately requested analysis file.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects output, revalidation fails, or
    /// writing fails (possibly after writing a prefix).
    pub fn write_stdout<W: Write>(
        &mut self,
        output: &AnalysisOutput,
        writer: &mut W,
    ) -> Result<(), AnalysisOperationFailure> {
        self.begin(false, false)?;
        self.base
            .observe_report(&output.analyzed().generated().report);
        let result = self
            .base
            .write_stdout(&output.analyzed().generated().artifact, writer);
        self.remember(result.map_err(Into::into))?;
        self.publish_sidecar(output)
    }

    /// Compare both artifacts; caller acceptance and two current files are required for verification.
    /// Missing/unreadable files retain the existing typed check-error behavior.
    ///
    /// # Errors
    ///
    /// Returns an operation failure if this session rejects the check or comparing either
    /// artifact fails.
    pub fn check_output(
        &mut self,
        output: &AnalysisOutput,
        accepted: bool,
    ) -> Result<AnalysisCheck, AnalysisOperationFailure> {
        self.begin(true, true)?;
        self.base
            .observe_report(&output.analyzed().generated().report);
        let artifact = &output.analyzed().generated().artifact;
        let result = self.base.check_output(artifact, false);
        let rust = self.remember(result.map_err(Into::into))?;
        let result = self.base.inner.check_analysis(
            output.sidecar(),
            accepted && rust == ArtifactStatus::Current,
        );
        let (analysis, state) = self.remember(result)?;
        self.analysis = state;
        if accepted && rust == ArtifactStatus::Current && analysis == ArtifactStatus::Current {
            self.base.state.output = engine::DeliveryState::Verified(super::receipt(
                artifact,
                engine::DeliveryKind::OutputFile,
                self.base.output_path(),
            ));
        }
        Ok(AnalysisCheck {
            output: rust,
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
    ) -> Option<AnalysisOperationFailure> {
        self.base.publish_report(report).map(Into::into)
    }

    /// Attempt report recovery under the independently safe report-target policy.
    ///
    /// Replaces the retained report attempt and returns its failure, if recovery failed.
    /// Returns `None` when the attempt succeeds or no report target was configured.
    pub fn publish_report_recovery(
        &mut self,
        report: &GenerationReport,
    ) -> Option<AnalysisOperationFailure> {
        self.base.publish_report_recovery(report).map(Into::into)
    }

    /// Finalize retained attempt/report failures. Incomplete requested deliveries cannot succeed.
    pub fn finish(self) -> AnalysisOutcome {
        self.complete(None)
    }

    /// Preserve a caller's rejection first, attempt its recovery report, and finalize all evidence.
    pub fn finish_failure(
        mut self,
        primary: AnalysisOperationFailure,
        report: GenerationReport,
    ) -> AnalysisOutcome {
        self.base.publish_report_recovery(&report);
        self.complete(Some(primary))
    }

    fn complete(mut self, primary: Option<AnalysisOperationFailure>) -> AnalysisOutcome {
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
            && !matches!(
                self.analysis,
                AnalysisDeliveryState::Published(_) | AnalysisDeliveryState::Verified(_)
            )
        {
            failures.push(
                OperationFailure::new(
                    OperationCode::InvalidArguments,
                    "analysis publication session finished before requested delivery completed",
                )
                .into(),
            );
        }
        let legacy = self.base.finish(
            failures
                .iter()
                .cloned()
                .map(AnalysisOperationFailure::into_legacy_failure)
                .collect(),
        );
        AnalysisOutcome::from_parts(legacy, self.analysis, failures)
    }
}

/// Ordered failures without reducing analysis-specific categories to legacy output codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisRunFailure {
    primary: AnalysisOperationFailure,
    related: Vec<AnalysisOperationFailure>,
}

impl AnalysisRunFailure {
    /// The primary failure that determined the run's exit classification.
    #[must_use]
    pub const fn primary(&self) -> &AnalysisOperationFailure {
        &self.primary
    }
    /// Recovery or follow-up failures, in occurrence order.
    #[must_use]
    pub fn related(&self) -> &[AnalysisOperationFailure] {
        &self.related
    }
    /// Primary message followed by each related failure message.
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

/// Analysis-aware command outcome with an explicit compatibility conversion.
#[must_use = "inspect the failure and analysis delivery state"]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisOutcome {
    inner: Box<OutcomeData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OutcomeData {
    legacy: Outcome,
    analysis: AnalysisDeliveryState,
    failure: Option<AnalysisRunFailure>,
}

impl AnalysisOutcome {
    fn failed(
        primary: AnalysisOperationFailure,
        related: Vec<AnalysisOperationFailure>,
        state: engine::RunState,
        analysis: AnalysisDeliveryState,
    ) -> Self {
        let legacy_failure = engine::RunFailure {
            primary: primary.clone().into_legacy_failure(),
            related: related
                .iter()
                .cloned()
                .map(AnalysisOperationFailure::into_legacy_failure)
                .collect(),
        };
        let legacy = Outcome {
            inner: Box::new(engine::RunOutcome::failed(legacy_failure, state)),
            output_update: None,
        };
        Self {
            inner: Box::new(OutcomeData {
                legacy,
                analysis,
                failure: Some(AnalysisRunFailure { primary, related }),
            }),
        }
    }

    fn from_parts(
        legacy: Outcome,
        analysis: AnalysisDeliveryState,
        mut failures: Vec<AnalysisOperationFailure>,
    ) -> Self {
        if failures.is_empty() {
            if let Some(failure) = legacy.failure() {
                failures.push(failure.primary.clone().into());
                failures.extend(failure.related.iter().cloned().map(Into::into));
            }
        }
        let mut failures = failures.into_iter();
        let failure = failures.next().map(|primary| AnalysisRunFailure {
            primary,
            related: failures.collect(),
        });
        Self {
            inner: Box::new(OutcomeData {
                legacy,
                analysis,
                failure,
            }),
        }
    }

    /// Stable command exit classification, including partial delivery of the analysis JSON file.
    #[must_use]
    pub fn exit_class(&self) -> ExitClass {
        if self.inner.failure.is_some()
            && matches!(
                self.inner.analysis,
                AnalysisDeliveryState::Published(_)
                    | AnalysisDeliveryState::PossiblyPublished { .. }
            )
        {
            ExitClass::PartialPublication
        } else {
            self.inner.legacy.exit_class()
        }
    }
    /// Ordered primary and related failures, if any.
    #[must_use]
    pub fn failure(&self) -> Option<&AnalysisRunFailure> {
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
    /// Delivery state of the requested analysis JSON file.
    #[must_use]
    pub fn analysis_delivery(&self) -> &AnalysisDeliveryState {
        &self.inner.analysis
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
    fn uncertain_analysis_keeps_partial_classification_in_the_legacy_conversion() {
        let failure = AnalysisOperationFailure::new(
            super::super::AnalysisOperationCode::PublicationUncertain,
            "analysis replacement is uncertain",
        );
        let state = engine::RunState::new(
            engine::DeliveryState::NotRequested,
            engine::DeliveryState::NotRequested,
        );
        let analysis = AnalysisDeliveryState::PossiblyPublished {
            path: "analysis.json".into(),
            staged_path: "retained.tmp".into(),
            message: failure.message().to_owned(),
        };
        let outcome = AnalysisOutcome::failed(failure, Vec::new(), state, analysis);
        assert_eq!(outcome.exit_class(), ExitClass::PartialPublication);
        assert!(matches!(
            outcome.analysis_delivery(),
            AnalysisDeliveryState::PossiblyPublished { .. }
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
