//! Scoped test observations of real candidate results before adaptive selection.
//! No candidate is forced, altered, or exposed through an ordinary generation result.

use super::EmittedBindings;
use crate::selection::source::SourceSelection;
use std::cell::RefCell;

pub(crate) struct CandidateOutput {
    pub(crate) artifact: crate::RustArtifact,
    pub(crate) report: crate::GenerationReport,
    pub(crate) selection: Option<SourceSelection>,
}

pub(crate) struct CandidateObservation {
    pub(crate) model: &'static str,
    pub(crate) result: Result<CandidateOutput, String>,
}

thread_local! {
    static OBSERVATIONS: RefCell<Option<Vec<CandidateObservation>>> = const { RefCell::new(None) };
}

pub(crate) fn observe<T>(body: impl FnOnce() -> T) -> (T, Vec<CandidateObservation>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            OBSERVATIONS.with(|observations| observations.borrow_mut().take());
        }
    }
    OBSERVATIONS.with(|observations| {
        assert!(
            observations.borrow().is_none(),
            "candidate observation cannot nest"
        );
        *observations.borrow_mut() = Some(Vec::new());
    });
    let _reset = Reset;
    let result = body();
    let observations = OBSERVATIONS.with(|observations| {
        observations
            .borrow_mut()
            .take()
            .expect("candidate observations remain active until the body returns")
    });
    (result, observations)
}

pub(super) fn record(model: &'static str, result: &crate::Result<EmittedBindings>) {
    OBSERVATIONS.with(|observations| {
        let mut observations = observations.borrow_mut();
        let Some(observations) = observations.as_mut() else {
            return;
        };
        observations.push(CandidateObservation {
            model,
            result: result
                .as_ref()
                .map(|emitted| CandidateOutput {
                    artifact: emitted.artifact.clone(),
                    report: emitted.generated.report.clone(),
                    selection: emitted.selection.clone(),
                })
                .map_err(ToString::to_string),
        });
    });
}
