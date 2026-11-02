//! Engine for automatic generation of Rust FFI bindings to Python modules.

#![warn(clippy::panic, clippy::unreachable)]

pub mod analysis;
mod annotation;
mod artifact;
mod async_metadata;
#[cfg(test)]
#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
pub mod capture;
mod codegen;
pub mod comparison;
mod config;
mod emission;
mod enum_metadata;
pub mod environment;
mod extension_metadata;
mod external_ir;
mod hierarchy;
mod lexical;
mod live_enum_values;
mod live_operation;
mod live_overloads;
mod nested_metadata;
mod normalized;
mod operation;
mod overload;
mod planning;
mod publication;
mod raw_json_number;
mod report;
mod resource;
mod runtime_sentinels;
mod schema;
mod schema_identity;
mod schema_validation;
pub mod selection;
mod source;
#[cfg(feature = "stubs")]
mod stub;
mod stub_manifest;
mod syntax;
mod typing;
mod utils;

// Internal re-exports for convenience
use utils::io as io_utils;
use utils::result::Result;

// Public API re-exports
pub use artifact::{
    ArtifactDurability, ArtifactStatus, ArtifactUpdate, ArtifactWriteFailure, ArtifactWriteReceipt,
    RustArtifact, TextArtifact,
};
pub use codegen::{
    BuildUpdate, Codegen, GeneratedArtifact, GeneratedArtifactFailure, GeneratedBindings,
    GenerationOptions, GenerationWork,
};
pub use config::Config;
#[doc(hidden)]
pub use extension_metadata::{ExternalIrMetadata, MetadataFamily, MetadataStatus};
pub use publication::{
    AnalysisDeliveryReceipt, AnalysisDeliveryState, AnalysisOperationCode,
    AnalysisOperationFailure, AnalysisPublicationAttempt, SemanticDeliveryReceipt,
    SemanticDeliveryState, SemanticOperationCode, SemanticOperationFailure,
    SemanticPublicationAttempt,
};

pub use syntax::naming::EnumVariantPlan;

/// Convert one Python enum member name to its owned Rust variant spelling.
#[must_use]
pub fn enum_variant_ident(python_name: &str) -> Option<String> {
    syntax::naming::enum_variant_ident_string(python_name)
}

/// Plan representable enum variants in input order, keeping the first Rust-name occurrence.
#[must_use]
pub fn plan_enum_variants(python_names: &[String]) -> Vec<EnumVariantPlan> {
    syntax::naming::plan_enum_variants(python_names)
}

#[doc(hidden)]
pub use publication::{
    ArtifactLockSet, ArtifactPath, ArtifactPathKind, ArtifactPaths, CurrentArtifactIdentity,
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, ExitClass,
    IrArtifactOpenError, OperationCode, OperationFailure, PublicationAttempt, PublicationPlan,
    PublicationPolicy, PublicationSession, PublicationTarget, PublicationTargets,
    ReportWriteAttempt, RunFailure, RunOutcome, RunState, artifact_identity_key,
    artifact_identity_path, artifact_lock_keys, artifact_lock_path,
    artifact_revalidation_identity_matches, conservative_casefold_identity_key,
    existing_file_identity, open_artifact_lock, open_ir_artifact_file, publish_report,
    validate_windows_artifact_component,
};

/// Publication fault injection and lock-owner instrumentation for this workspace's own tests.
///
/// These items are deliberately absent from a default build: exporting them would let any
/// downstream caller fail a real publication. The CLI enables `__internal-test-hooks` as a
/// dev-dependency feature, keeping them out of its normal binary. Explicitly enabling that
/// feature (including through `--all-features`) also exposes them in a downstream build;
/// this is unsupported for consumers.
#[cfg(feature = "__internal-test-hooks")]
#[doc(hidden)]
pub use publication::{
    LOCK_OWNER_COUNTER, TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};
#[cfg(windows)]
#[doc(hidden)]
pub use publication::{
    validate_windows_artifact_path, windows_file_id_identity,
    windows_legacy_file_identity_is_sound, windows_lexically_normalized_absolute_path,
};
pub use report::{
    DiagnosticSeverity, EnumAliasReport, EnumReport, EnumVariantReport, GeneratedCounts,
    GenerationDiagnostic, GenerationReport, GenerationReportDocument, GeneratorMetadata,
    ModuleReport, OutputMetadata, PythonMetadata, stable_hash,
};
pub use resource::{
    GenerationBudget, ResourceKind, ResourceLimitExceeded, ResourceMeasurementUnavailable,
    ResourcePhase,
};
pub use schema::{
    ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
    MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
};
#[doc(hidden)]
pub use source::ExternalIrSourceContext;
pub use source::{BindingSource, LiveModules, SchemaSource};
#[cfg(feature = "stubs")]
pub use stub::{
    StubDiagnostic, StubFailure, StubLimits, StubOptions, StubOutput, StubOverload,
    StubOverloadParameter, StubOverloadSignature, StubSource, StubTargetProfile, produce_stubs,
};
#[doc(hidden)]
pub use stub_manifest::{StubManifestError, StubManifestFacts, read_stub_manifest};
pub use utils::error::PyBindgenError;
pub use utils::result::PyBindgenResult;
