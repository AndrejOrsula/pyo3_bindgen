use serde::Serialize;
use serde_json::Value;
use std::fmt::{Display, Formatter};
use std::{error, fmt};

/// Default inclusive bound for each input and the encoded comparison output.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Resource bounds for reading and comparing two semantic documents.
#[derive(Debug, Clone)]
pub struct ComparisonOptions {
    pub(super) max_input_bytes: usize,
    pub(super) max_nodes: usize,
    pub(super) max_changes: usize,
    pub(super) max_output_bytes: usize,
}

impl Default for ComparisonOptions {
    fn default() -> Self {
        Self {
            max_input_bytes: MAX_BYTES,
            max_nodes: 1_000_000,
            max_changes: 100_000,
            max_output_bytes: MAX_BYTES,
        }
    }
}

impl ComparisonOptions {
    /// Lower the inclusive per-input byte bound; values above the default are clamped.
    #[must_use]
    pub fn with_max_input_bytes(mut self, limit: usize) -> Self {
        self.max_input_bytes = limit.min(MAX_BYTES);
        self
    }
    /// Lower the per-input JSON node bound (including object keys).
    #[must_use]
    pub fn with_max_nodes(mut self, limit: usize) -> Self {
        self.max_nodes = limit.min(1_000_000);
        self
    }
    /// Lower the maximum number of retained changes.
    #[must_use]
    pub fn with_max_changes(mut self, limit: usize) -> Self {
        self.max_changes = limit.min(100_000);
        self
    }
    /// Lower the inclusive encoded-output cap, including its final newline.
    #[must_use]
    pub fn with_max_output_bytes(mut self, limit: usize) -> Self {
        self.max_output_bytes = limit.min(MAX_BYTES);
        self
    }
    /// Returns the inclusive input-byte limit applied to each manifest.
    #[must_use]
    pub const fn max_input_bytes(&self) -> usize {
        self.max_input_bytes
    }
    /// Returns the inclusive encoded-output byte limit, including the final newline.
    #[must_use]
    pub const fn max_output_bytes(&self) -> usize {
        self.max_output_bytes
    }
}

/// Finite input/resource failures, separate from valid API changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonError {
    code: &'static str,
    message: String,
}

impl ComparisonError {
    pub(super) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    /// Returns the stable machine-readable failure code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
    /// Returns the human-readable failure explanation.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl Display for ComparisonError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}
impl error::Error for ComparisonError {}

/// Immutable validated semantic-manifest input.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub(super) value: Value,
}

impl Manifest {
    /// Read a closed semantic-manifest document with duplicate-key, shape and identity checks.
    ///
    /// # Errors
    ///
    /// The error reports an input byte or JSON-node limit, malformed JSON, duplicate
    /// keys, or a manifest that violates the closed schema.
    pub fn from_slice(bytes: &[u8], options: &ComparisonOptions) -> Result<Self, ComparisonError> {
        super::reader::read(bytes, options).map(|value| Self { value })
    }
    /// Returns the digest of the Rust artifact declared by the manifest.
    #[must_use]
    pub fn rust_sha256(&self) -> &str {
        self.value["rust"]["sha256"].as_str().unwrap_or("")
    }
}

/// Compatibility impact on one independently assessed caller surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Impact {
    /// Records no compatibility impact on this caller surface and serializes as "none".
    None,
    /// Records a compatible change on this surface (serialized as "compatible").
    Compatible,
    /// Records a change requiring review on this surface (serialized as "review").
    Review,
    /// Records a breaking impact on this caller surface (serialized as "breaking").
    Breaking,
}

impl Impact {
    /// Returns the stable serialized spelling of this impact.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Compatible => "compatible",
            Self::Review => "review",
            Self::Breaking => "breaking",
        }
    }
}

/// A deterministic observation with a stable comparison category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub(super) path: String,
    pub(super) category: &'static str,
    pub(super) detail: String,
    pub(super) rust: Impact,
    pub(super) python: Impact,
    pub(super) before: Value,
    pub(super) after: Value,
}

impl Change {
    /// Returns the stable path identifying this observation.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }
    /// Returns the category for this observation.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        self.category
    }
    /// Returns the concise explanation of the observed difference.
    #[must_use]
    pub fn detail(&self) -> &str {
        &self.detail
    }
    /// Returns the impact on the declared Rust caller surface.
    #[must_use]
    pub const fn rust_impact(&self) -> Impact {
        self.rust
    }
    /// Returns the impact on Python calling requirements.
    #[must_use]
    pub const fn python_impact(&self) -> Impact {
        self.python
    }
    /// Returns the old JSON value recorded for this observation.
    #[must_use]
    pub const fn before(&self) -> &Value {
        &self.before
    }
    /// Returns the new JSON value recorded for this observation.
    #[must_use]
    pub const fn after(&self) -> &Value {
        &self.after
    }
}

/// Policy applies only to valid, compatible, complete input pairs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailurePolicy {
    /// Rejects a comparison with a breaking impact on either surface; serializes as "breaking".
    #[default]
    Breaking,
    /// Rejects comparisons with breaking or review impacts; serializes as "review".
    Review,
    /// Rejects a comparison containing any recorded change and serializes as "any".
    Any,
    /// Never rejects a comparison based on impacts and serializes as "none".
    None,
}

impl FailurePolicy {
    /// Returns the stable serialized spelling of this policy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Breaking => "breaking",
            Self::Review => "review",
            Self::Any => "any",
            Self::None => "none",
        }
    }
    /// Whether this policy rejects the comparison based on its recorded impacts.
    ///
    /// `Breaking` rejects when either surface has a breaking impact. `Review` rejects
    /// when either surface has a breaking or review impact. `Any` rejects every
    /// comparison containing at least one change, and `None` never rejects.
    #[must_use]
    pub fn rejects(self, result: &Comparison) -> bool {
        result.changes.iter().any(|change| match self {
            Self::Breaking => [change.rust, change.python].contains(&Impact::Breaking),
            Self::Review => [change.rust, change.python]
                .iter()
                .any(|impact| matches!(impact, Impact::Breaking | Impact::Review)),
            Self::Any => true,
            Self::None => false,
        })
    }
}

/// Compared artifact identity and explicitly limited observational scope.
#[derive(Debug, Clone, Serialize)]
pub(super) struct InputIdentity {
    pub(super) operation_id: String,
    pub(super) rust_sha256: String,
    pub(super) producer_status: String,
}

impl From<&Manifest> for InputIdentity {
    fn from(manifest: &Manifest) -> Self {
        Self {
            operation_id: manifest.value["operation_id"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            rust_sha256: manifest.rust_sha256().to_owned(),
            producer_status: manifest.value["producer"]["status"]
                .as_str()
                .unwrap_or("not_supplied")
                .to_owned(),
        }
    }
}

/// Canonical API changes, without any filesystem writes or Python initialization.
#[derive(Debug, Clone)]
pub struct Comparison {
    pub(super) old: InputIdentity,
    pub(super) new: InputIdentity,
    pub(super) changes: Vec<Change>,
    pub(super) max_output_bytes: usize,
}

impl Comparison {
    /// Returns observations in deterministic comparison order.
    #[must_use]
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }
}

#[cfg(test)]
mod schema_parity_semantic_comparison;
