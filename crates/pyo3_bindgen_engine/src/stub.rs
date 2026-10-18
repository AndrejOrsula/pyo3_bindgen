//! Bounded, execution-free acquisition from Python interface stubs.
//!
//! The producer deliberately accepts only a documented subset of Python syntax. Parsing is
//! delegated to Tree-sitter; this module interprets declaration nodes and never evaluates a
//! source expression or starts a Python interpreter.

mod acquire;
mod attributes;
mod lower;
mod syntax;

use crate::{ClassIr, FunctionIr, FunctionKindIr, ModuleIr, PropertyIr, SchemaIr};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use thiserror::Error;

const SCHEMA_HASH_ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";

/// The Python and platform profile used to choose statically guarded declarations.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubTargetProfile {
    python_major: u8,
    python_minor: u8,
    platform: String,
}

impl StubTargetProfile {
    /// Create a target profile from a Python major/minor version and `sys.platform` value.
    ///
    /// # Errors
    ///
    /// Returns an error if the version or platform value is invalid.
    pub fn new(
        python_major: u8,
        python_minor: u8,
        platform: impl Into<String>,
    ) -> Result<Self, StubFailure> {
        let platform = platform.into();
        if python_major == 0
            || platform.is_empty()
            || platform.len() > 128
            || !platform
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            return Err(StubFailure::InvalidTargetProfile);
        }
        Ok(Self {
            python_major,
            python_minor,
            platform,
        })
    }

    /// Return the target's Python major version.
    #[must_use]
    pub const fn python_major(&self) -> u8 {
        self.python_major
    }

    /// Return the target's Python minor version.
    #[must_use]
    pub const fn python_minor(&self) -> u8 {
        self.python_minor
    }

    /// Return the target's `sys.platform` spelling.
    #[must_use]
    pub fn platform(&self) -> &str {
        &self.platform
    }
}

/// Independent acquisition limits for static stub inputs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubLimits {
    max_files: usize,
    max_file_bytes: usize,
    max_total_bytes: usize,
    max_syntax_nodes: usize,
    max_nesting: usize,
}

impl Default for StubLimits {
    fn default() -> Self {
        Self {
            max_files: 1_024,
            max_file_bytes: 8 * 1024 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
            max_syntax_nodes: 100_000,
            max_nesting: 64,
        }
    }
}

impl StubLimits {
    /// Set the maximum number of distinct `.pyi` files acquired.
    /// This also independently caps explicit source roots. Root handles do not count as
    /// acquired files.
    #[must_use]
    pub fn with_max_files(mut self, limit: usize) -> Self {
        self.max_files = limit;
        self
    }

    /// Set the maximum byte length of one `.pyi` file.
    #[must_use]
    pub fn with_max_file_bytes(mut self, limit: usize) -> Self {
        self.max_file_bytes = limit;
        self
    }

    /// Set the maximum combined byte length of acquired `.pyi` files.
    #[must_use]
    pub fn with_max_total_bytes(mut self, limit: usize) -> Self {
        self.max_total_bytes = limit;
        self
    }

    /// Set the maximum syntax-node count accepted for one file.
    #[must_use]
    pub fn with_max_syntax_nodes(mut self, limit: usize) -> Self {
        self.max_syntax_nodes = limit;
        self
    }

    /// Set the maximum syntax nesting depth accepted for one file.
    #[must_use]
    pub fn with_max_nesting(mut self, limit: usize) -> Self {
        self.max_nesting = limit;
        self
    }
}

/// Configuration for one static stub acquisition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StubOptions {
    profile: StubTargetProfile,
    source_roots: Vec<PathBuf>,
    module_names: Vec<String>,
    allow_partial: bool,
    limits: StubLimits,
}

impl StubOptions {
    /// Start a request with an explicit target profile.
    #[must_use]
    pub fn new(profile: StubTargetProfile) -> Self {
        Self {
            profile,
            source_roots: Vec::new(),
            module_names: Vec::new(),
            allow_partial: false,
            limits: StubLimits::default(),
        }
    }

    /// Add one explicit source root. Roots are searched in caller order and never enumerated.
    #[must_use]
    pub fn with_source_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.source_roots.push(root.into());
        self
    }

    /// Add one requested dotted module name.
    #[must_use]
    pub fn with_module_name(mut self, name: impl Into<String>) -> Self {
        self.module_names.push(name.into());
        self
    }

    /// Allow a representable subset when diagnostics report unsupported declarations.
    #[must_use]
    pub fn allow_partial(mut self, allow: bool) -> Self {
        self.allow_partial = allow;
        self
    }

    /// Replace the acquisition limits.
    #[must_use]
    pub fn with_limits(mut self, limits: StubLimits) -> Self {
        self.limits = limits;
        self
    }
}

/// A stable, source-located observation emitted by the static producer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct StubDiagnostic {
    code: String,
    message: String,
    path: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
}

impl StubDiagnostic {
    pub(crate) fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        path: Option<String>,
        line: Option<usize>,
        column: Option<usize>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            path,
            line,
            column,
        }
    }

    /// Return the stable diagnostic code.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Return the diagnostic explanation.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Return the deterministic root-relative source path, when available.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Return the one-based source line, when available.
    #[must_use]
    pub const fn line(&self) -> Option<usize> {
        self.line
    }

    /// Return the one-based source column, when available.
    #[must_use]
    pub const fn column(&self) -> Option<usize> {
        self.column
    }
}

pub(super) struct StubDiagnostics {
    items: Vec<StubDiagnostic>,
    max_items: usize,
    max_bytes: usize,
    bytes: usize,
    exceeded: bool,
}

impl StubDiagnostics {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            items: Vec::new(),
            max_items: 100_000,
            max_bytes,
            bytes: 0,
            exceeded: false,
        }
    }

    pub(super) fn push(&mut self, diagnostic: StubDiagnostic) {
        let diagnostic_bytes = diagnostic
            .code
            .len()
            .saturating_add(diagnostic.message.len())
            .saturating_add(diagnostic.path.as_ref().map_or(0, String::len));
        let Some(next_bytes) = self.bytes.checked_add(diagnostic_bytes) else {
            self.exceeded = true;
            return;
        };
        if self.items.len() >= self.max_items || next_bytes > self.max_bytes {
            self.exceeded = true;
            return;
        }
        self.bytes = next_bytes;
        self.items.push(diagnostic);
    }

    pub(super) fn sort(&mut self) {
        self.items.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then(left.line.cmp(&right.line))
                .then(left.column.cmp(&right.column))
                .then(left.code.cmp(&right.code))
                .then(left.message.cmp(&right.message))
        });
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn exceeded(&self) -> bool {
        self.exceeded
    }

    pub(super) fn into_vec(self) -> Vec<StubDiagnostic> {
        self.items
    }
}

/// Failure to acquire or represent a bounded static stub source.
#[derive(Debug, Error)]
pub enum StubFailure {
    /// The target profile is malformed.
    #[error("invalid static-stub target profile")]
    InvalidTargetProfile,
    /// A requested dotted module name is malformed.
    #[error("invalid static-stub module name '{0}'")]
    InvalidModuleName(String),
    /// No source root was supplied.
    #[error("static-stub acquisition requires at least one source root")]
    MissingSourceRoots,
    /// No requested module was supplied.
    #[error("static-stub acquisition requires at least one module name")]
    MissingModuleNames,
    /// A module could not be found as a `.pyi` file under the supplied roots.
    #[error("static-stub module '{0}' was not found under the supplied roots")]
    ModuleNotFound(String),
    /// Multiple roots provide the same module identity.
    #[error("duplicate static-stub module identity '{0}'")]
    DuplicateModule(String),
    /// A root, path component, or target is a symlink.
    #[error("static-stub path is symlinked: {0}")]
    Symlink(String),
    /// This platform cannot provide race-safe no-follow source traversal.
    #[error(
        "static-stub acquisition requires race-safe no-follow traversal, unavailable on this platform"
    )]
    SecureTraversalUnavailable,
    /// Acquisition exceeded a configured bound.
    #[error("static-stub resource limit exceeded: {0}")]
    Limit(String),
    /// A source file could not be read.
    #[error("could not read static stub '{path}': {message}")]
    Read { path: String, message: String },
    /// Source bytes were not valid UTF-8.
    #[error("static stub '{0}' is not valid UTF-8")]
    InvalidUtf8(String),
    /// Tree-sitter rejected malformed syntax.
    #[error("malformed Python stub syntax in '{path}' at {line}:{column}")]
    MalformedSyntax {
        path: String,
        line: usize,
        column: usize,
    },
    /// A strict request encountered incomplete representation.
    #[error(
        "static stub representation is incomplete ({0} diagnostic(s)); enable partial mode to retain its representable subset"
    )]
    Incomplete(usize),
    /// A schema could not be encoded as canonical JSON.
    #[error("could not encode static-stub schema identity: {0}")]
    Serialization(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct TargetDocument<'a> {
    python_major: u8,
    python_minor: u8,
    platform: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SchemaIdentity {
    algorithm: &'static str,
    sha256: String,
    bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubSource {
    path: String,
    sha256: String,
    bytes: usize,
}

impl StubSource {
    /// Return the root-relative `.pyi` path.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Return the lowercase SHA-256 digest of the exact source bytes.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Return the exact source byte count.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverload {
    path: String,
    kind: FunctionKindIr,
    signatures: Vec<StubOverloadSignature>,
}

impl StubOverload {
    /// Return the dotted Python callable path.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Return the shared callable kind for every signature in this group.
    #[must_use]
    pub const fn kind(&self) -> &FunctionKindIr {
        &self.kind
    }

    /// Return the separate correlated signatures.
    #[must_use]
    pub fn signatures(&self) -> &[StubOverloadSignature] {
        &self.signatures
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverloadSignature {
    parameters: Vec<StubOverloadParameter>,
    return_type: String,
}

impl StubOverloadSignature {
    /// Return parameters in declaration order.
    #[must_use]
    pub fn parameters(&self) -> &[StubOverloadParameter] {
        &self.parameters
    }

    /// Return the declared return annotation, or an empty string when absent.
    #[must_use]
    pub fn return_type(&self) -> &str {
        &self.return_type
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverloadParameter {
    name: String,
    kind: &'static str,
    annotation: String,
    has_default: bool,
}

impl StubOverloadParameter {
    /// Return the Python parameter name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the serialized parameter kind.
    #[must_use]
    pub fn kind(&self) -> &str {
        self.kind
    }

    /// Return the declared annotation, or an empty string when absent.
    #[must_use]
    pub fn annotation(&self) -> &str {
        &self.annotation
    }

    /// Return whether the parameter has a default expression.
    #[must_use]
    pub const fn has_default(&self) -> bool {
        self.has_default
    }
}

/// A static schema and its producer facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubOutput {
    schema: SchemaIr,
    diagnostics: Vec<StubDiagnostic>,
    complete: bool,
    target: StubTargetProfile,
    sources: Vec<StubSource>,
    overloads: Vec<StubOverload>,
}

impl StubOutput {
    /// Return the lowered IR graph.
    #[must_use]
    pub fn schema(&self) -> &SchemaIr {
        &self.schema
    }

    /// Return source, syntax, and representation diagnostics in deterministic order.
    #[must_use]
    pub fn diagnostics(&self) -> &[StubDiagnostic] {
        &self.diagnostics
    }

    /// Return sorted source provenance using root-relative `.pyi` paths.
    #[must_use]
    pub fn sources(&self) -> &[StubSource] {
        &self.sources
    }

    /// Return overload signatures retained as producer metadata.
    #[must_use]
    pub fn overloads(&self) -> &[StubOverload] {
        &self.overloads
    }

    /// Return the explicit target profile used for static branch selection.
    #[must_use]
    pub fn target_profile(&self) -> &StubTargetProfile {
        &self.target
    }

    /// Return whether the producer represented the requested stub surface completely.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Consume this result and return the ordinary schema IR.
    #[must_use]
    pub fn into_schema(self) -> SchemaIr {
        self.schema
    }

    pub(crate) fn into_codegen_parts(
        self,
    ) -> (
        SchemaIr,
        Vec<StubDiagnostic>,
        bool,
        Vec<StubSource>,
        Vec<StubOverload>,
    ) {
        (
            self.schema,
            self.diagnostics,
            self.complete,
            self.sources,
            self.overloads,
        )
    }

    /// Serialize the external IR envelope with its associated static-producer extension.
    ///
    /// # Errors
    ///
    /// Returns an error if metadata exceeds the replay format limits or serialization fails.
    pub fn to_json(&self) -> Result<String, StubFailure> {
        if crate::stub_manifest::check_module_depth(&self.schema).is_err()
            || !self.wire_metadata_valid()
        {
            return Err(StubFailure::Limit(
                "static stub metadata exceeds the replay format limits".to_owned(),
            ));
        }
        let schema_bytes = serde_json::to_vec(&self.schema)
            .map_err(|error| StubFailure::Serialization(error.to_string()))?;
        let identity = SchemaIdentity {
            algorithm: SCHEMA_HASH_ALGORITHM,
            sha256: format!("{:x}", Sha256::digest(&schema_bytes)),
            bytes: schema_bytes.len(),
        };
        let target = TargetDocument {
            python_major: self.target.python_major,
            python_minor: self.target.python_minor,
            platform: &self.target.platform,
        };
        let document = StubEnvelope {
            schema: &self.schema,
            extensions: StubExtensions {
                stub: StubManifest {
                    producer_version: env!("CARGO_PKG_VERSION"),
                    target,
                    schema_identity: identity,
                    sources: &self.sources,
                    complete: self.complete,
                    diagnostics: &self.diagnostics,
                    overloads: &self.overloads,
                },
            },
        };
        if serialized_size(&document.extensions.stub)? > crate::stub_manifest::MAX_BYTES {
            return Err(StubFailure::Limit(
                "static stub manifest exceeds its replay byte limit".to_owned(),
            ));
        }
        serde_json::to_string(&document)
            .map_err(|error| StubFailure::Serialization(error.to_string()))
    }

    fn wire_metadata_valid(&self) -> bool {
        let sources_valid = self.sources.len() <= crate::stub_manifest::MAX_SOURCES
            && self.sources.iter().all(|source| {
                u64::try_from(source.bytes).is_ok_and(|bytes| {
                    crate::stub_manifest::valid_stub_source(&source.path, &source.sha256, bytes)
                })
            })
            && self
                .sources
                .iter()
                .try_fold(0_u64, |sum, source| {
                    sum.checked_add(u64::try_from(source.bytes).ok()?)
                })
                .is_some_and(|bytes| bytes <= crate::stub_manifest::MAX_TOTAL_SOURCE_BYTES);
        let diagnostics_valid = self.diagnostics.len() <= crate::stub_manifest::MAX_DIAGNOSTICS
            && self.diagnostics.iter().all(|diagnostic| {
                crate::stub_manifest::valid_stub_diagnostic(
                    &diagnostic.code,
                    &diagnostic.message,
                    diagnostic.path.as_deref(),
                    diagnostic.line.map(|line| line as u64),
                    diagnostic.column.map(|column| column as u64),
                )
            })
            && self
                .diagnostics
                .iter()
                .try_fold(0_usize, |sum, diagnostic| {
                    sum.checked_add(diagnostic.code.len())?
                        .checked_add(diagnostic.message.len())?
                        .checked_add(diagnostic.path.as_ref().map_or(0, String::len))
                })
                .is_some_and(|bytes| bytes <= crate::stub_manifest::MAX_DIAGNOSTIC_TEXT_BYTES);
        sources_valid && diagnostics_valid
    }
}

#[derive(Serialize)]
struct StubEnvelope<'a> {
    schema: &'a SchemaIr,
    extensions: StubExtensions<'a>,
}

#[derive(Serialize)]
struct StubExtensions<'a> {
    #[serde(rename = "pyo3_bindgen.stub")]
    stub: StubManifest<'a>,
}

#[derive(Serialize)]
struct StubManifest<'a> {
    producer_version: &'static str,
    target: TargetDocument<'a>,
    schema_identity: SchemaIdentity,
    sources: &'a [StubSource],
    complete: bool,
    diagnostics: &'a [StubDiagnostic],
    overloads: &'a [StubOverload],
}

pub(super) fn serialized_size<T: Serialize>(value: &T) -> Result<usize, StubFailure> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| StubFailure::Serialization(error.to_string()))?;
    Ok(counter.0)
}

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| std::io::Error::other("serialized byte count overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Acquire explicit `.pyi` modules, lower supported declarations, and retain diagnostics.
///
/// # Errors
///
/// Returns an error if acquisition fails or the requested input exceeds its configured limits.
pub fn produce_stubs(options: StubOptions) -> Result<StubOutput, StubFailure> {
    acquire::produce(options)
}

// Kept here so lowerers can construct the schema without exposing implementation details.
pub(super) fn empty_module(name: String, is_package: bool) -> ModuleIr {
    ModuleIr {
        name,
        docstring: None,
        is_package,
        classes: Vec::<ClassIr>::new(),
        enums: Vec::new(),
        functions: Vec::<FunctionIr>::new(),
        properties: Vec::<PropertyIr>::new(),
        submodules: Vec::new(),
        prelude: Vec::new(),
        imports: Vec::new(),
        type_vars: Vec::new(),
    }
}
