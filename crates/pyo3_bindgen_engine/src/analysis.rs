//! Observed explanations of the selected generated Rust surface.
//!
//! Analysis consumes observations already made by acquisition and emission. It does not
//! inspect Python again or resolve annotations a second time. Precision rejection is a
//! separate opt-in operation over the same selected observations.
//! Positions cover source parameters, results, properties and aliases. Generated Python
//! tokens, receivers, result shells, storage and support helpers are not source positions.
//! Public enums are extensible; this in-memory API has no serialization contract.

mod model;
mod output;
mod precision;
mod projection;
mod wire;

pub use model::{
    AnalyzedArtifact, AnalyzedEnumFamily, AnalyzedEnumMapping, AnalyzedEnumOutcome,
    AnalyzedEnumReason, AnalyzedOverloadGroup, AnalyzedOverloadLocation, AnalyzedOverloadParameter,
    AnalyzedOverloadSignature, AnnotationCause, AnnotationInfo, AnnotationOutcome,
    AnnotationStatus, Direction, EnumReference, Export, ExportKind, GenerationAnalysis,
    PositionIdentity, PositionKind, PositionMapping, Reason, RustLocation, RustScope, SymbolKind,
    TypeComponent, TypeOrigin, TypePosition, UninspectedReason,
};

pub(crate) use projection::canonical_member;

pub use output::{
    AnalysisByteLimitExceeded, AnalysisOutput, AnalysisOutputFailure, AnalysisOutputFailureKind,
    AnalysisOutputOptions,
};
pub(crate) use wire::{AnalysisSource, SerializationFailure, serialize_analysis};

pub use precision::{
    PrecisionArtifact, PrecisionAssessment, PrecisionConfigError, PrecisionFailure,
    PrecisionFailureKind, PrecisionPolicy,
};
pub(crate) use precision::{PrecisionIdentity, SymbolSelection};

pub(crate) struct ProjectedAnalysis {
    pub(crate) analysis: GenerationAnalysis,
    pub(crate) unmatched_symbols: Vec<String>,
}

/// Ordered compile-time feature projection; no Python access or ambient environment reads.
#[must_use]
pub(crate) fn effective_features() -> Vec<&'static str> {
    [
        ("numpy", cfg!(feature = "numpy")),
        ("num-complex", cfg!(feature = "num-complex")),
        ("limited-api", cfg!(Py_LIMITED_API)),
        ("pypy", cfg!(PyPy)),
        ("graalpy", cfg!(GraalPy)),
        ("free-threaded", cfg!(Py_GIL_DISABLED)),
        // PyO3 0.30 requires Python 3.9 and no longer emits `Py_3_8`; every supported
        // interpreter satisfies this historical feature, which manifests still record.
        ("python>=3.8", true),
        ("python>=3.9", cfg!(Py_3_9)),
        ("python>=3.10", cfg!(Py_3_10)),
        ("python>=3.11", cfg!(Py_3_11)),
        ("python>=3.12", cfg!(Py_3_12)),
        ("python>=3.13", cfg!(Py_3_13)),
        ("python>=3.14", cfg!(Py_3_14)),
    ]
    .into_iter()
    .filter_map(|(name, enabled)| enabled.then_some(name))
    .collect()
}
