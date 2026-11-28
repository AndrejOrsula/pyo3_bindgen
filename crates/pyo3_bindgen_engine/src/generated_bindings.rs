//! Token-based generation results.

use crate::report::GenerationReport;

/// Generated Rust tokens and their report.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GeneratedBindings {
    /// Canonical Rust before formatting. Use [`crate::GeneratedArtifact`] for source text.
    pub tokens: proc_macro2::TokenStream,
    /// Diagnostics, provenance, output identity, and selected policy.
    pub report: GenerationReport,
}
