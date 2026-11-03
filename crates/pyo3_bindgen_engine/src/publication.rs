//! Engine-owned artifact publication.
//!
//! This module keeps the stable publication identities explicit while its mechanics live in
//! private implementation modules.

mod analysis;
mod deliver;
mod identity;
#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod interface_tests;
mod lock_set;
mod locking;
mod outcome;
mod semantic;
mod session;
mod writers;

#[cfg(windows)]
pub(crate) use identity::{existing_file_identity, opened_file_identity};

pub use analysis::{
    AnalysisDeliveryReceipt, AnalysisDeliveryState, AnalysisOperationCode,
    AnalysisOperationFailure, AnalysisPublicationAttempt,
};
pub use semantic::{
    SemanticDeliveryReceipt, SemanticDeliveryState, SemanticOperationCode,
    SemanticOperationFailure, SemanticPublicationAttempt,
};

pub use deliver::IrArtifactOpenError;
pub use outcome::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, OperationCode,
    OperationFailure, RunFailure, RunOutcome, RunState,
};
pub use session::{
    PublicationAttempt, PublicationPlan, PublicationPolicy, PublicationSession, PublicationTarget,
    PublicationTargets, ReportWriteAttempt,
};

#[cfg(feature = "__internal-test-hooks")]
pub use locking::LOCK_OWNER_COUNTER;

#[cfg(feature = "__internal-test-hooks")]
pub use writers::{
    TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};
