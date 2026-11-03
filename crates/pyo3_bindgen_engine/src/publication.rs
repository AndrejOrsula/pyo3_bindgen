//! Engine-owned artifact publication.
//!
//! This module keeps the stable publication identities explicit while its mechanics live in
//! private implementation modules.

mod analysis;
mod deliver;
mod identity;
#[cfg(test)]
mod interface_tests;
mod lock_set;
mod locking;
mod outcome;
mod semantic;
mod session;
mod writers;

#[cfg(windows)]
pub(crate) use identity::opened_file_identity;

pub use analysis::{
    AnalysisDeliveryReceipt, AnalysisDeliveryState, AnalysisOperationCode,
    AnalysisOperationFailure, AnalysisPublicationAttempt,
};
pub use lock_set::ArtifactLockSet;
pub use semantic::{
    SemanticDeliveryReceipt, SemanticDeliveryState, SemanticOperationCode,
    SemanticOperationFailure, SemanticPublicationAttempt,
};

pub use deliver::{IrArtifactOpenError, open_ir_artifact_file, publish_report};
pub use outcome::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, OperationCode,
    OperationFailure, RunFailure, RunOutcome, RunState,
};
pub use session::{
    PublicationAttempt, PublicationPlan, PublicationPolicy, PublicationSession, PublicationTarget,
    PublicationTargets, ReportWriteAttempt,
};

pub use identity::{
    ArtifactPath, ArtifactPathKind, ArtifactPaths, CurrentArtifactIdentity, artifact_identity_key,
    artifact_identity_path, artifact_revalidation_identity_matches,
    conservative_casefold_identity_key, existing_file_identity,
    validate_windows_artifact_component,
};

pub use locking::{artifact_lock_keys, artifact_lock_path, open_artifact_lock};

#[cfg(feature = "__internal-test-hooks")]
pub use locking::LOCK_OWNER_COUNTER;

#[cfg(windows)]
pub use identity::{
    validate_windows_artifact_path, windows_file_id_identity,
    windows_legacy_file_identity_is_sound, windows_lexically_normalized_absolute_path,
};

#[cfg(feature = "__internal-test-hooks")]
pub use writers::{
    TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};
