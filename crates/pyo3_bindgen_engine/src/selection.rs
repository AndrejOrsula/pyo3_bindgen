//! Opt-in exact Python symbol selection and its semantic result.

pub(crate) mod acquisition;
#[cfg(test)]
mod budget_tests;
pub(crate) mod emission;
pub(crate) mod enum_source_facts;
#[cfg(test)]
mod live_acquisition_tests;
#[cfg(test)]
mod live_candidate_tests;
#[cfg(test)]
mod live_tests;
pub(crate) mod manifest;
pub(crate) mod meter;
mod output;
pub use output::{
    ProducerAssessment, SelectionOutput, SelectionOutputFailure, SelectionOutputOptions,
};
pub(crate) mod precision;
mod public;
#[cfg(test)]
mod render_tests;
pub use public::{SelectedArtifact, SelectionOptions, SemanticManifest};
#[cfg(test)]
mod semantic_tests;
pub(crate) mod source;
#[cfg(test)]
mod tests;

/// How selected signatures treat references to other local definitions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReferencedTypes {
    /// Retain referenced definitions and their required structural dependencies.
    #[default]
    Include,
    /// Use dynamic mappings for references whose targets are not otherwise retained.
    Dynamic,
}

/// Internal request, preserving raw roots until the terminal meters and canonicalizes them.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) roots: Vec<String>,
    pub(crate) referenced_types: ReferencedTypes,
}

mod graph;
use graph::{
    Cause, Edge, EdgeKind, Extent, FallbackReason, Graph, Node, Selection, SelectionError,
};
#[cfg(test)]
use graph::{Fallback, Visit};
