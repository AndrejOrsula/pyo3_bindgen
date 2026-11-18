//! Shared token/report result, independent of generation orchestration.

use crate::report::GenerationReport;

/// Rust bindings and the report describing the selected generated output.
///
/// The token stream is the canonical generated source before formatting. The report
/// records generation diagnostics, provenance, output identity, and selected policy.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GeneratedBindings {
    /// Generated Rust tokens. Use [`crate::GeneratedArtifact`] when canonical source text is needed.
    pub tokens: proc_macro2::TokenStream,
    /// Structured facts and diagnostics for these generated tokens.
    pub report: GenerationReport,
}
