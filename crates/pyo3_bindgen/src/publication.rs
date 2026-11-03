//! Command publication facade with request, analysis, and semantic delivery APIs.
//!
//! The engine retains path identity, ordered locks, revalidation, atomic replacement, and
//! durability policy. Callers retain generation, diagnostics, and command policy. This interface
//! uses CLI durability semantics; it does not change direct artifact writers or `Codegen::build`.

pub use engine::{
    AnalysisDeliveryReceipt, AnalysisDeliveryState, AnalysisOperationCode,
    AnalysisOperationFailure, IrArtifactOpenError, OperationCode, OperationFailure, RunFailure,
    SemanticDeliveryReceipt, SemanticDeliveryState, SemanticOperationCode,
    SemanticOperationFailure,
};
pub(super) use engine::{ArtifactStatus, ArtifactUpdate, GenerationReport};
pub(super) use pyo3_bindgen_engine as engine;

mod exit;
pub use exit::ExitClass;

mod analysis;
mod semantic;
pub use analysis::{
    AnalysisCheck, AnalysisOutcome, AnalysisRequest, AnalysisRunFailure, AnalysisSession,
};
pub use semantic::{
    SemanticCheck, SemanticOutcome, SemanticRequest, SemanticRunFailure, SemanticSession,
};

mod request;
pub use request::{IrTarget, Outcome, Request, Session};
use request::{frozen_state, receipt};
