use super::{ReferencedTypes, Request};
use crate::{GeneratedArtifact, TextArtifact};

/// Exact Python roots and referenced-type policy, independent of [`crate::Config`].
///
/// Modules and classes request their available surface. Properties and enums are
/// atomic. Required owners, ancestors, aliases and shadows remain available.
/// Selection follows acquisition and does not avoid Python imports or side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionOptions {
    roots: Vec<String>,
    referenced_types: ReferencedTypes,
}

impl SelectionOptions {
    /// Request exact qualified Python spellings, with referenced types included.
    ///
    /// Validation, canonicalization and resource checks occur during generation.
    /// Duplicate roots are equivalent; an explicit empty set fails. Wildcards and
    /// generated Rust names are not roots. Missing means absent from acquired input.
    #[must_use = "apply these options with Codegen::with_selection"]
    pub fn new(roots: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            roots: roots.into_iter().map(Into::into).collect(),
            referenced_types: ReferencedTypes::Include,
        }
    }

    /// Select inclusion or explained dynamic fallback for referenced local types.
    #[must_use]
    pub const fn with_referenced_types(mut self, policy: ReferencedTypes) -> Self {
        self.referenced_types = policy;
        self
    }

    /// Requested spellings in caller order, before terminal canonicalization.
    #[must_use]
    pub fn roots(&self) -> &[String] {
        &self.roots
    }

    /// Requested handling of optional type dependencies.
    #[must_use]
    pub const fn referenced_types(&self) -> ReferencedTypes {
        self.referenced_types
    }
}

impl From<SelectionOptions> for Request {
    fn from(options: SelectionOptions) -> Self {
        Self {
            roots: options.roots,
            referenced_types: options.referenced_types,
        }
    }
}

/// Semantic description of the actual selected Rust artifact.
///
/// The complete surface is available as JSON through
/// [`SelectedArtifact::manifest_artifact`]. Summary accessors avoid exposing the
/// internal emission model or creating public struct-literal requirements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticManifest(pub(crate) super::manifest::SemanticManifest);

impl SemanticManifest {
    /// Canonical sorted, deduplicated roots.
    #[must_use]
    pub fn roots(&self) -> &[String] {
        &self.0.requested.roots
    }

    /// Requested handling of optional type dependencies.
    #[must_use]
    pub fn referenced_types(&self) -> ReferencedTypes {
        match self.0.requested.referenced_types.as_str() {
            "dynamic" => ReferencedTypes::Dynamic,
            _ => ReferencedTypes::Include,
        }
    }

    /// Actual adaptive winner; distinct from requested policy.
    #[must_use]
    pub fn selected_model(&self) -> &str {
        &self.0.selected_model
    }

    /// Effective generator features which influence the generated interface.
    #[must_use]
    pub fn effective_features(&self) -> &[String] {
        &self.0.effective_features
    }

    /// Whether acquisition reported complete discovery, independent of output selection.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.0.acquisition.complete
    }

    /// Advisory producer facts carried by this manifest, when present.
    #[must_use]
    pub const fn producer(&self) -> Option<&super::ProducerAssessment> {
        self.0.producer.as_ref()
    }

    /// Operation identity shared with the ordinary generation report.
    /// Returns `None` when the generation report has no operation identity.
    #[must_use]
    pub fn operation_id(&self) -> Option<&str> {
        self.0.operation_id.as_deref()
    }

    /// SHA-256 of the exact canonical generated Rust bytes.
    #[must_use]
    pub fn rust_sha256(&self) -> &str {
        &self.0.rust.sha256
    }

    /// Length of the exact canonical generated Rust bytes.
    #[must_use]
    pub const fn rust_bytes(&self) -> usize {
        self.0.rust.bytes
    }

    /// Canonical Python symbols retained by the winning closure, in sorted order.
    pub fn retained_symbols(&self) -> impl Iterator<Item = &str> {
        self.0
            .selection
            .retained
            .iter()
            .map(|value| value.symbol.as_str())
    }

    /// Distinct canonical type positions affected by selection-induced fallback.
    pub fn affected_positions(&self) -> usize {
        self.0
            .precision
            .as_ref()
            .map_or(0, super::precision::SelectionPrecision::affected_positions)
    }

    /// Distinct omitted or disabled type targets causing those fallbacks.
    pub fn omitted_targets(&self) -> usize {
        self.0
            .precision
            .as_ref()
            .map_or(0, super::precision::SelectionPrecision::omitted_targets)
    }
}

/// Canonical Rust, its report, and a semantic manifest in memory.
#[derive(Debug, Clone)]
pub struct SelectedArtifact {
    pub(crate) generated: GeneratedArtifact,
    pub(crate) manifest: SemanticManifest,
    pub(crate) manifest_artifact: TextArtifact,
}

impl SelectedArtifact {
    /// Generated Rust and the unchanged ordinary report shape.
    #[must_use]
    pub const fn generated(&self) -> &GeneratedArtifact {
        &self.generated
    }

    /// Semantic summary associated with this exact artifact.
    #[must_use]
    pub const fn manifest(&self) -> &SemanticManifest {
        &self.manifest
    }

    /// Compact UTF-8 semantic-manifest JSON, without a trailing newline.
    ///
    /// Encoding has an inclusive 64 MiB limit independent of the Rust-output cap,
    /// and shares the operation's wall-time and resident-memory limits. Returning
    /// this artifact does not publish any file or provide coordinated delivery.
    #[must_use]
    pub const fn manifest_artifact(&self) -> &TextArtifact {
        &self.manifest_artifact
    }

    /// Consume the result without cloning either artifact.
    #[must_use]
    pub fn into_parts(self) -> (GeneratedArtifact, SemanticManifest, TextArtifact) {
        (self.generated, self.manifest, self.manifest_artifact)
    }
}
