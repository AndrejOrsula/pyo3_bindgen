//! Bounded comparison of observed semantic APIs, independent of Python execution.
//!
//! This compares declared Rust surfaces and Python calling requirements. It cannot
//! establish equivalent runtime behavior or authenticate producer completeness.

mod diff;
mod reader;

use crate::TextArtifact;
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};

/// Default inclusive bound for each input and the encoded comparison output.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Resource bounds for reading and comparing two semantic documents.
#[derive(Debug, Clone)]
pub struct ComparisonOptions {
    max_input_bytes: usize,
    max_nodes: usize,
    max_changes: usize,
    max_output_bytes: usize,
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
    pub const fn max_input_bytes(&self) -> usize {
        self.max_input_bytes
    }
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
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
    pub const fn code(&self) -> &'static str {
        self.code
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}
impl std::fmt::Display for ComparisonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for ComparisonError {}

/// Immutable validated semantic-manifest input.
#[derive(Debug, Clone)]
pub struct Manifest {
    value: Value,
}

impl Manifest {
    /// Read a closed semantic-manifest document with duplicate-key, shape and identity checks.
    ///
    /// # Errors
    ///
    /// The error reports invalid input, incompatible policies, or bounded output failure.
    pub fn from_slice(bytes: &[u8], options: &ComparisonOptions) -> Result<Self, ComparisonError> {
        reader::read(bytes, options).map(|value| Self { value })
    }
    pub fn rust_sha256(&self) -> &str {
        self.value["rust"]["sha256"].as_str().unwrap_or("")
    }
}

/// Compatibility impact on one independently assessed caller surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Impact {
    None,
    Compatible,
    Review,
    Breaking,
}

impl Impact {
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
    path: String,
    category: &'static str,
    detail: String,
    rust: Impact,
    python: Impact,
    before: Value,
    after: Value,
}

impl Change {
    pub fn path(&self) -> &str {
        &self.path
    }
    pub const fn category(&self) -> &'static str {
        self.category
    }
    pub fn detail(&self) -> &str {
        &self.detail
    }
    pub const fn rust_impact(&self) -> Impact {
        self.rust
    }
    pub const fn python_impact(&self) -> Impact {
        self.python
    }
    pub const fn before(&self) -> &Value {
        &self.before
    }
    pub const fn after(&self) -> &Value {
        &self.after
    }
}

/// Policy applies only to valid, compatible, complete input pairs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailurePolicy {
    #[default]
    Breaking,
    Review,
    Any,
    None,
}

impl FailurePolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Breaking => "breaking",
            Self::Review => "review",
            Self::Any => "any",
            Self::None => "none",
        }
    }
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
struct InputIdentity {
    operation_id: String,
    rust_sha256: String,
    producer_status: String,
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
    old: InputIdentity,
    new: InputIdentity,
    changes: Vec<Change>,
    max_output_bytes: usize,
}

impl Comparison {
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Closed comparison JSON, with a final newline and an inclusive byte cap.
    ///
    /// # Errors
    ///
    /// The error reports invalid input, incompatible policies, or bounded output failure.
    pub fn json(&self, policy: FailurePolicy) -> Result<TextArtifact, ComparisonError> {
        #[derive(Serialize)]
        struct Document<'a> {
            status: &'static str,
            code: Option<&'static str>,
            policy: FailurePolicy,
            scope: &'static str,
            old: &'a InputIdentity,
            new: &'a InputIdentity,
            changes: &'a [Change],
        }
        let rejected = policy.rejects(self);
        let document = Document {
            status: if rejected { "rejected" } else { "accepted" },
            code: rejected.then_some("comparison_policy_rejected"),
            policy,
            scope: "observed_api_only",
            old: &self.old,
            new: &self.new,
            changes: &self.changes,
        };
        let mut sink = BoundedWriter::new(self.max_output_bytes);
        serde_json::to_writer(&mut sink, &document).map_err(|_| output_limit())?;
        sink.write_all(b"\n").map_err(|_| output_limit())?;
        sink.artifact()
    }

    /// Human text escapes document-controlled paths and values onto single lines.
    ///
    /// # Errors
    ///
    /// The error reports invalid input, incompatible policies, or bounded output failure.
    pub fn human(&self, policy: FailurePolicy) -> Result<TextArtifact, ComparisonError> {
        let mut sink = BoundedWriter::new(self.max_output_bytes);
        writeln!(
            sink,
            "Observed API comparison: {}; {} change(s).",
            if policy.rejects(self) {
                "rejected"
            } else {
                "accepted"
            },
            self.changes.len()
        )
        .map_err(|_| output_limit())?;
        writeln!(
            sink,
            "Producer assessments: old={}, new={}. Runtime behavior is outside this comparison.",
            self.old.producer_status, self.new.producer_status
        )
        .map_err(|_| output_limit())?;
        for change in &self.changes {
            writeln!(
                sink,
                "{} {:?}: {:?} (Rust: {}, Python: {})",
                change.category,
                change.path,
                change.detail,
                change.rust.as_str(),
                change.python.as_str()
            )
            .map_err(|_| output_limit())?;
            // Values are JSON escaped, including embedded newlines and terminal controls.
            sink.write_all(b"  before: ").map_err(|_| output_limit())?;
            serde_json::to_writer(&mut sink, &change.before).map_err(|_| output_limit())?;
            sink.write_all(b"\n  after: ").map_err(|_| output_limit())?;
            serde_json::to_writer(&mut sink, &change.after).map_err(|_| output_limit())?;
            sink.write_all(b"\n").map_err(|_| output_limit())?;
        }
        sink.artifact()
    }
}

/// Compare equal-policy manifests, rejecting explicitly incomplete or incompatible inputs.
///
/// # Errors
///
/// The error reports invalid input, incompatible policies, or bounded output failure.
pub fn compare(
    old: &Manifest,
    new: &Manifest,
    options: &ComparisonOptions,
) -> Result<Comparison, ComparisonError> {
    for input in [old, new] {
        if input.value["acquisition"]["complete"] == false
            || input.value["producer"]["source_complete"] == false
            || input.value["producer"]["representation_complete"] == false
        {
            return Err(ComparisonError::new(
                "comparison_incomplete",
                "explicitly incomplete acquisition or producer assessment cannot establish an API comparison",
            ));
        }
    }
    for field in ["requested", "effective_features"] {
        if old.value[field] != new.value[field] {
            return Err(ComparisonError::new(
                "comparison_incompatible",
                format!("semantic inputs have different {field}"),
            ));
        }
    }
    if old.value["acquisition"]["source_kind"] != new.value["acquisition"]["source_kind"] {
        return Err(ComparisonError::new(
            "comparison_incompatible",
            "semantic inputs have different source kinds",
        ));
    }
    let changes = diff::compare(&old.value, &new.value, options)?;
    let result = Comparison {
        old: old.into(),
        new: new.into(),
        changes,
        max_output_bytes: options.max_output_bytes,
    };
    // A successful comparison always has a publishable machine representation.
    result.json(FailurePolicy::Breaking)?;
    Ok(result)
}

fn output_limit() -> ComparisonError {
    ComparisonError::new(
        "comparison_output_limit",
        "comparison output exceeds its inclusive byte limit",
    )
}

struct BoundedWriter {
    bytes: Vec<u8>,
    maximum: usize,
}
impl BoundedWriter {
    fn new(maximum: usize) -> Self {
        Self {
            bytes: Vec::new(),
            maximum,
        }
    }
    fn artifact(self) -> Result<TextArtifact, ComparisonError> {
        String::from_utf8(self.bytes)
            .map(TextArtifact::new)
            .map_err(|_| {
                ComparisonError::new("comparison_encoding", "comparison encoding is not UTF-8")
            })
    }
}
impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("comparison byte limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
