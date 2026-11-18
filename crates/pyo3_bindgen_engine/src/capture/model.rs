use std::collections::BTreeMap;

use crate::{Config, PyBindgenError, SchemaIr, TextArtifact, analysis};
use std::fmt::{Display, Formatter};
use std::{error, fmt};

/// Capture policy and bounded, explicitly selected portable metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct CaptureOptions {
    allow_partial: bool,
    pub(super) max_bytes: usize,
    distributions: Vec<String>,
    pub(super) provenance: BTreeMap<String, String>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            allow_partial: false,
            max_bytes: 64 * 1024 * 1024,
            distributions: Vec::new(),
            provenance: BTreeMap::new(),
        }
    }
}

impl CaptureOptions {
    /// Accept a validated partial schema with explicit discovery/representation losses.
    pub const fn with_allow_partial(mut self, enabled: bool) -> Self {
        self.allow_partial = enabled;
        self
    }
    /// Replace the inclusive envelope-byte maximum, including its final newline.
    pub const fn with_max_bytes(mut self, maximum: usize) -> Self {
        self.max_bytes = maximum;
        self
    }
    /// Select at most 256 distribution names, each at most 256 ASCII bytes.
    ///
    /// Names must begin/end with an ASCII letter/digit and contain only letters,
    /// digits, `-`, `_` or `.`. Case and separator runs are normalized before
    /// sorting/deduplication. These are distribution names, not module names.
    /// Unavailable versions remain unknown; no packages are selected by default.
    ///
    /// # Errors
    ///
    /// The error reports a capture option or provenance validation failure.
    pub fn with_distributions<I, S>(mut self, names: I) -> crate::PyBindgenResult<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut selected = Vec::new();
        for (index, name) in names.into_iter().enumerate() {
            let name = name.as_ref();
            if index >= 256
                || name.is_empty()
                || name.len() > 256
                || !name.as_bytes()[0].is_ascii_alphanumeric()
                || !name.as_bytes()[name.len() - 1].is_ascii_alphanumeric()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            {
                return Err(PyBindgenError::CodegenError(
                    "invalid capture distribution selection".into(),
                ));
            }
            let mut normalized = String::new();
            for byte in name.bytes() {
                if b"-_.".contains(&byte) {
                    if !normalized.ends_with('-') {
                        normalized.push('-');
                    }
                } else {
                    normalized.push(char::from(byte.to_ascii_lowercase()));
                }
            }
            selected.push(normalized);
        }
        selected.sort();
        selected.dedup();
        self.distributions = selected;
        Ok(self)
    }
    /// Include caller-selected provenance; no ambient Git/path/environment discovery.
    ///
    /// At most 256 entries, with nonempty keys up to 256 UTF-8 bytes and values up
    /// to 4,096 bytes. Values are explicit caller data, not verified provenance.
    ///
    /// # Errors
    ///
    /// The error reports a capture option or provenance validation failure.
    pub fn with_provenance(
        mut self,
        provenance: BTreeMap<String, String>,
    ) -> crate::PyBindgenResult<Self> {
        if provenance.len() > 256
            || provenance
                .iter()
                .any(|(key, value)| key.is_empty() || key.len() > 256 || value.len() > 4096)
        {
            return Err(PyBindgenError::CodegenError(
                "invalid capture provenance size".into(),
            ));
        }
        self.provenance = provenance;
        Ok(self)
    }
    /// Whether partial capture is explicitly accepted.
    #[must_use]
    pub const fn allow_partial(&self) -> bool {
        self.allow_partial
    }
    /// Inclusive envelope-byte maximum.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }
    /// Canonical, sorted distribution names selected for version lookup.
    #[must_use]
    pub fn distributions(&self) -> &[String] {
        &self.distributions
    }
    /// Explicit, sorted caller provenance.
    #[must_use]
    pub const fn provenance(&self) -> &BTreeMap<String, String> {
        &self.provenance
    }
}

/// Location of a representational loss within the acquired Python surface.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
#[non_exhaustive]
pub enum CapturePosition {
    /// Loss applies to a definition as a whole.
    Definition,
    /// Loss applies to the parameter at this zero-based index.
    Parameter(usize),
    /// Loss applies to a callable's return value.
    Return,
    /// Loss applies to a property getter.
    Getter,
    /// Loss applies to a property setter.
    Setter,
    /// Loss applies to the named base class edge.
    Base(String),
    /// Loss applies to the named import edge.
    Import(String),
    /// Loss applies to module prelude information.
    Prelude,
    /// Loss applies to the named acquisition diagnostic.
    Diagnostic(String),
}

/// Stable reason the retained surface cannot be faithfully represented by IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CaptureLossReason {
    /// The acquisition did not observe required information.
    MissingObservation,
    /// A callable signature could not be inspected.
    SignatureUnavailable,
    /// Python rewrote a parameter in a way the IR cannot preserve.
    ParameterRewritten,
    /// The callable's asynchronous behavior is not represented by base IR.
    AsyncSemantics,
    /// An annotation could not be acquired.
    AnnotationUnavailable,
    /// An annotation cannot be expressed in the IR.
    AnnotationNotRepresentable,
    /// Evaluating or retaining an annotation changed its context.
    AnnotationContextChanged,
    /// Flag enum semantics cannot be represented by the base IR.
    FlagEnum,
    /// A property getter could not be acquired.
    GetterUnavailable,
    /// A referenced base class is unavailable.
    MissingBase,
    /// Type-variable behavior cannot be preserved.
    TypeVariableSemantics,
    /// Nested class ownership cannot be preserved.
    NestedOwnership,
    /// Ownership information could not be acquired.
    OwnershipUnavailable,
    /// Overload information is absent from the base IR.
    Overloads,
    /// Overload metadata could not be acquired.
    OverloadsUnavailable,
    /// Overload metadata could not be read.
    OverloadsUnreadable,
    /// A required import is unavailable.
    MissingImport,
    /// A required prelude is unavailable.
    MissingPrelude,
    /// Acquisition recorded a diagnostic that may indicate omitted information.
    AcquisitionDiagnostic,
}

/// One deterministic, deduplicated loss. No exception messages are retained.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct CaptureLoss {
    pub(crate) symbol: String,
    pub(crate) position: CapturePosition,
    pub(crate) reason: CaptureLossReason,
}
impl CaptureLoss {
    /// Python symbol affected by this loss.
    #[must_use]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Position within that symbol or an omitted graph edge.
    #[must_use]
    pub const fn position(&self) -> &CapturePosition {
        &self.position
    }
    /// Stable loss category.
    #[must_use]
    pub const fn reason(&self) -> CaptureLossReason {
        self.reason
    }
}

/// Stable acquisition code, Python paths and grouped occurrence count.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CaptureObservation {
    pub(crate) code: String,
    pub(crate) path: Option<String>,
    pub(crate) owner: Option<String>,
    pub(crate) occurrences: u64,
}
impl CaptureObservation {
    /// Engine-owned diagnostic code; unknown codes use a fixed marker.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }
    /// Affected bound Python path, when available.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }
    /// Original declaration owner, when available.
    #[must_use]
    pub fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }
    /// Number of matching retained observations.
    #[must_use]
    pub const fn occurrences(&self) -> u64 {
        self.occurrences
    }
}

/// Discovery of the selected acquisition scope, independent of IR representation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CaptureDiscovery {
    pub(crate) complete: bool,
    pub(crate) observations: Vec<CaptureObservation>,
}
impl CaptureDiscovery {
    /// Whether discovery had no known omitted or uncertain scopes.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }
    /// Deterministically grouped acquisition observations, without messages.
    #[must_use]
    pub fn observations(&self) -> &[CaptureObservation] {
        &self.observations
    }
}

/// Separate source-discovery and representation facts for one projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureAssessment {
    discovery: CaptureDiscovery,
    losses: Vec<CaptureLoss>,
}
impl CaptureAssessment {
    pub(super) fn new(discovery: CaptureDiscovery, losses: Vec<CaptureLoss>) -> Self {
        Self { discovery, losses }
    }
    /// Source discovery status for the selected acquisition scope.
    #[must_use]
    pub const fn discovery(&self) -> &CaptureDiscovery {
        &self.discovery
    }
    /// Known representation losses in deterministic order.
    #[must_use]
    pub fn losses(&self) -> &[CaptureLoss] {
        &self.losses
    }
    /// Whether every acquired surface is representable without a known loss.
    #[must_use]
    pub fn representation_complete(&self) -> bool {
        self.losses.is_empty()
    }
    /// Both source discovery and representation are complete.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.discovery.complete && self.representation_complete()
    }
}

/// Portable runtime facts; full build banners and executable paths are excluded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CaptureRuntime {
    pub(crate) implementation: &'static str,
    pub(crate) version: (u8, u8, u8),
    pub(crate) suffix: Option<String>,
    pub(crate) free_threaded_build: bool,
}
impl CaptureRuntime {
    /// Interpreter implementation selected by the compiled `PyO3` configuration.
    #[must_use]
    pub const fn implementation(&self) -> &'static str {
        self.implementation
    }
    /// Running interpreter's major, minor and patch version.
    #[must_use]
    pub const fn version(&self) -> (u8, u8, u8) {
        self.version
    }
    /// Version-token suffix, or unknown if absent/unsupported/oversized.
    #[must_use]
    pub fn suffix(&self) -> Option<&str> {
        self.suffix.as_deref()
    }
    /// Whether the engine was compiled against a free-threaded interpreter.
    #[must_use]
    pub const fn free_threaded_build(&self) -> bool {
        self.free_threaded_build
    }
}

/// Version lookup for one explicitly selected installed distribution.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CapturePackage {
    pub(crate) distribution: String,
    pub(crate) version: Option<String>,
}
impl CapturePackage {
    /// Canonical requested distribution name.
    #[must_use]
    pub fn distribution(&self) -> &str {
        &self.distribution
    }
    /// Bounded version string, or unknown when lookup/validation failed.
    #[must_use]
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct CapturePolicy {
    acquisition: Config,
    allow_partial: bool,
}
impl CapturePolicy {
    pub(super) fn new(acquisition: Config, allow_partial: bool) -> Self {
        Self {
            acquisition,
            allow_partial,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct SchemaIdentity {
    algorithm: &'static str,
    sha256: String,
    bytes: usize,
}
impl SchemaIdentity {
    pub(super) fn new(algorithm: &'static str, sha256: String, bytes: usize) -> Self {
        Self {
            algorithm,
            sha256,
            bytes,
        }
    }
}

/// Provenance associated with one validated `SchemaIr`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CaptureManifest {
    generator_version: &'static str,
    effective_features: Vec<&'static str>,
    runtime: CaptureRuntime,
    packages: Vec<CapturePackage>,
    options: CapturePolicy,
    schema: SchemaIdentity,
    assessment: CaptureAssessment,
    provenance: BTreeMap<String, String>,
}
impl CaptureManifest {
    pub(super) fn new(
        runtime: CaptureRuntime,
        packages: Vec<CapturePackage>,
        options: CapturePolicy,
        schema: SchemaIdentity,
        assessment: CaptureAssessment,
        provenance: BTreeMap<String, String>,
    ) -> Self {
        Self {
            generator_version: env!("CARGO_PKG_VERSION"),
            effective_features: analysis::effective_features(),
            runtime,
            packages,
            options,
            schema,
            assessment,
            provenance,
        }
    }
    pub(super) fn schema_identity(&self) -> &SchemaIdentity {
        &self.schema
    }
    pub(super) fn into_assessment(self) -> CaptureAssessment {
        self.assessment
    }
    /// Generator package version.
    #[must_use]
    pub const fn generator_version(&self) -> &'static str {
        self.generator_version
    }
    /// Ordered compile-time acquisition/lowering feature facts.
    #[must_use]
    pub fn effective_features(&self) -> &[&'static str] {
        &self.effective_features
    }
    /// Portable runtime facts from the live session.
    #[must_use]
    pub const fn runtime(&self) -> &CaptureRuntime {
        &self.runtime
    }
    /// Selected package facts; empty means no distributions were requested.
    #[must_use]
    pub fn packages(&self) -> &[CapturePackage] {
        &self.packages
    }
    /// Canonicalized configuration recorded for provenance, never replay policy.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.options.acquisition
    }
    /// Explicit partial-capture policy used by the producer.
    #[must_use]
    pub const fn allow_partial(&self) -> bool {
        self.options.allow_partial
    }
    /// SHA-256 of compact `SchemaIr` JSON with no newline.
    #[must_use]
    pub fn schema_sha256(&self) -> &str {
        &self.schema.sha256
    }
    /// Exact byte length of that canonical `SchemaIr` projection.
    #[must_use]
    pub const fn schema_bytes(&self) -> usize {
        self.schema.bytes
    }
    /// Discovery and representation assessment.
    #[must_use]
    pub const fn assessment(&self) -> &CaptureAssessment {
        &self.assessment
    }
    /// Optional explicit caller data, not verified provenance.
    #[must_use]
    pub const fn provenance(&self) -> &BTreeMap<String, String> {
        &self.provenance
    }
}

/// Immutable checked schema, manifest and complete envelope, before filesystem delivery.
#[derive(Debug, Clone)]
#[must_use]
pub struct CaptureOutput {
    schema: SchemaIr,
    manifest: CaptureManifest,
    artifact: TextArtifact,
    raw_sha256: String,
}
impl CaptureOutput {
    pub(super) fn new(
        schema: SchemaIr,
        manifest: CaptureManifest,
        artifact: TextArtifact,
        raw_sha256: String,
    ) -> Self {
        Self {
            schema,
            manifest,
            artifact,
            raw_sha256,
        }
    }
    /// Validated external IR; replay does not require live Python acquisition.
    #[must_use]
    pub const fn schema(&self) -> &SchemaIr {
        &self.schema
    }
    /// Portable capture metadata associated with this schema.
    #[must_use]
    pub const fn manifest(&self) -> &CaptureManifest {
        &self.manifest
    }
    /// Compact UTF-8 capture envelope with one final newline.
    #[must_use]
    pub const fn artifact(&self) -> &TextArtifact {
        &self.artifact
    }
    /// SHA-256 of the exact envelope, including its newline.
    #[must_use]
    pub fn raw_sha256(&self) -> &str {
        &self.raw_sha256
    }
    /// Take the checked data without repeating acquisition or serialization.
    #[must_use]
    pub fn into_parts(self) -> (SchemaIr, CaptureManifest, TextArtifact) {
        (self.schema, self.manifest, self.artifact)
    }
}

/// A rejected append exceeded the independent capture envelope limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("capture byte limit exceeded: attempted {observed} bytes, limit {limit}")]
pub struct CaptureByteLimitExceeded {
    pub(crate) observed: u128,
    pub(crate) limit: usize,
}
impl CaptureByteLimitExceeded {
    /// Retained prefix plus rejected append, not the eventual document length.
    #[must_use]
    pub const fn observed(&self) -> u128 {
        self.observed
    }
    /// Inclusive configured maximum.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }
}

/// Capture failure category. Every failure returns no schema or artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureFailureKind {
    /// Acquisition, projection, resource, or serialization failure.
    Engine,
    /// Strict capture rejected incomplete discovery or representation.
    Incomplete,
    /// The configured inclusive envelope-byte maximum was exceeded.
    ByteLimit,
}

#[derive(Debug)]
pub(super) enum FailureData {
    Engine(PyBindgenError),
    Incomplete,
    ByteLimit(CaptureByteLimitExceeded),
}

/// Typed capture failure retaining the assessment when projection completed.
#[derive(Debug)]
#[must_use]
pub struct CaptureFailure {
    inner: FailureData,
    assessment: Option<Box<CaptureAssessment>>,
}
impl CaptureFailure {
    pub(super) fn with_assessment(
        inner: FailureData,
        assessment: Option<CaptureAssessment>,
    ) -> Self {
        Self {
            inner,
            assessment: assessment.map(Box::new),
        }
    }
    pub(super) fn incomplete(assessment: CaptureAssessment) -> Self {
        Self {
            inner: FailureData::Incomplete,
            assessment: Some(Box::new(assessment)),
        }
    }
    /// Broad failure category.
    #[must_use]
    pub const fn kind(&self) -> CaptureFailureKind {
        match self.inner {
            FailureData::Engine(_) => CaptureFailureKind::Engine,
            FailureData::Incomplete => CaptureFailureKind::Incomplete,
            FailureData::ByteLimit(_) => CaptureFailureKind::ByteLimit,
        }
    }
    /// Stable machine-readable error code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.inner {
            FailureData::Engine(PyBindgenError::ResourceLimitExceeded(_)) => {
                "resource_limit_exceeded"
            }
            FailureData::Engine(PyBindgenError::ResourceMeasurementUnavailable(_)) => {
                "resource_measurement_unavailable"
            }
            FailureData::Engine(_) => "capture_failed",
            FailureData::Incomplete => "capture_incomplete",
            FailureData::ByteLimit(_) => "capture_byte_limit_exceeded",
        }
    }
    /// Underlying engine/resource failure, if applicable.
    #[must_use]
    pub const fn error(&self) -> Option<&PyBindgenError> {
        if let FailureData::Engine(error) = &self.inner {
            Some(error)
        } else {
            None
        }
    }
    /// Independent serialization-limit receipt, if applicable.
    #[must_use]
    pub const fn byte_limit(&self) -> Option<&CaptureByteLimitExceeded> {
        if let FailureData::ByteLimit(error) = &self.inner {
            Some(error)
        } else {
            None
        }
    }
    /// Available completeness facts; absence never means complete.
    #[must_use]
    pub fn assessment(&self) -> Option<&CaptureAssessment> {
        self.assessment.as_deref()
    }
}
impl From<PyBindgenError> for CaptureFailure {
    fn from(error: PyBindgenError) -> Self {
        Self {
            inner: FailureData::Engine(error),
            assessment: None,
        }
    }
}
impl Display for CaptureFailure {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.inner {
            FailureData::Engine(error) => error.fmt(f),
            FailureData::Incomplete => {
                f.write_str("capture is incomplete; inspect discovery and representation losses")
            }
            FailureData::ByteLimit(error) => error.fmt(f),
        }
    }
}
impl error::Error for CaptureFailure {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match &self.inner {
            FailureData::Engine(error) => Some(error),
            FailureData::Incomplete => None,
            FailureData::ByteLimit(error) => Some(error),
        }
    }
}

#[cfg(test)]
mod schema_parity_capture;
