//! Versioned semantic projection of one selected, finalized emission.
//!
//! This module is deliberately downstream of token generation.  It never resolves a Python
//! annotation, rebuilds a namespace, or uses formatted Rust as an input to lowering.  Source
//! identity and Python calling facts come from the acquired graph/annotation table; the Rust
//! surface comes from the already-finalized token AST.  The latter is a contract collector only:
//! method bodies are discarded, except that public constant expressions are retained as values.

use crate::Config;
use crate::emission::EmittedBindings;
use crate::normalized::NormalizedGraph;
use crate::resource::BudgetTracker;
use crate::selection::Request;
use crate::selection::enum_source_facts::EnumSourceFacts;
use crate::selection::precision::SelectionPrecision;

mod encoding;
#[cfg(test)]
pub(super) mod fixtures;
mod model;
mod projection;

use crate::emission::EmissionPolicy;
pub(crate) use model::{
    AcquisitionCompleteness, BuilderParameter, BuilderSurface, EnumAliasSurface, EnumSurface,
    EnumVariantSurface, ExportSurface, PropertySurface, PythonCallable, PythonParameter,
    RetainedSymbol, RustArtifactIdentity, RustField, RustInterface, RustVariant, SelectionCause,
    SelectionFallback, SelectionProfile, SelectionSurface, SemanticManifest, SourceIdentity,
    SourceInputHash, TypeAliasSurface, WrapperSurface,
};

/// Independent bound for the deterministic wire encoding.  The ordinary artifact budget is
/// intentionally not reused as the manifest's byte cap: semantic qualification has its own
/// derived-resource boundary while sharing the operation's wall/RSS tracker.
const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;
const CHECKPOINT_BYTES: usize = 64 * 1024;

impl SemanticManifest {
    /// Construct the manifest for one already selected and emitted candidate.
    ///
    /// The caller must invoke this only after adaptive winner selection.  `EmittedBindings`
    /// carries the source selection and the exact final decisions from that candidate; no
    /// candidate-local state is inferred from the other adaptive model.
    pub(crate) fn from_selected(
        emitted: &EmittedBindings,
        request: &Request,
        config: &Config,
        graph: &NormalizedGraph,
        enum_sources: &[EnumSourceFacts],
        policy: &EmissionPolicy,
        budget: &BudgetTracker,
    ) -> crate::Result<Self> {
        projection::from_selected(
            emitted,
            request,
            config,
            graph,
            enum_sources,
            policy,
            budget,
        )
    }

    /// Attach the separately qualified precision projection without changing any legacy
    /// analysis/report DTO.  The value is produced by the selection precision module.
    pub(crate) fn with_precision(mut self, value: SelectionPrecision) -> Self {
        self.precision = Some(value);
        self
    }
}
