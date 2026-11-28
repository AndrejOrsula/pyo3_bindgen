//! Coordinate CLI publication of Rust artifacts, analysis JSON, and semantic manifests. The
//! facade adds CLI durability policy; direct writers and `Codegen::build` keep their behavior.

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
