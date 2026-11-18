use super::StubTargetProfile;
use crate::{ClassIr, FunctionIr, FunctionKindIr, ModuleIr, PropertyIr, SchemaIr, stub_manifest};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io;
use std::io::Write;
use thiserror::Error;

const SCHEMA_HASH_ALGORITHM: &str = "pyo3_bindgen.schema_ir.serde_json";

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

fn serialized_size<T: Serialize>(value: &T) -> Result<usize, StubFailure> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| StubFailure::Serialization(error.to_string()))?;
    Ok(counter.0)
}

struct ByteCounter(usize);

impl Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::other("serialized byte count overflow"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// Kept private to the static-stub implementation so lowerers can construct a schema module
// without exposing another public construction API.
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

/// A stable, source-located observation emitted by the static producer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct StubDiagnostic {
    pub(super) code: String,
    pub(super) message: String,
    pub(super) path: Option<String>,
    pub(super) line: Option<usize>,
    pub(super) column: Option<usize>,
}

impl StubDiagnostic {
    pub(super) fn new(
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

/// Failure to acquire or represent a bounded static stub source.
#[derive(Debug, Error)]
#[non_exhaustive]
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
    Read {
        /// Identifies the source path associated with the failed read.
        path: String,
        /// Stores the display text of the underlying read error.
        message: String,
    },
    /// Source bytes were not valid UTF-8.
    #[error("static stub '{0}' is not valid UTF-8")]
    InvalidUtf8(String),
    /// Tree-sitter rejected malformed syntax.
    #[error("malformed Python stub syntax in '{path}' at {line}:{column}")]
    MalformedSyntax {
        /// Identifies the source file containing malformed syntax.
        path: String,
        /// Identifies the one-based source line where malformed syntax was reported.
        line: usize,
        /// Identifies the one-based source column where malformed syntax was reported.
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

/// Provenance for one exact `.pyi` file acquired by the producer.
///
/// The path is relative to a supplied source root, and the digest and byte count describe the
/// source bytes that were parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubSource {
    pub(super) path: String,
    pub(super) sha256: String,
    pub(super) bytes: usize,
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

/// The overload signatures collected for one dotted Python callable.
///
/// Signatures retain their declared parameter and return annotations separately; they are
/// producer metadata and do not replace the callable's lowered schema representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverload {
    pub(super) path: String,
    pub(super) kind: FunctionKindIr,
    pub(super) signatures: Vec<StubOverloadSignature>,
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

/// One correlated declaration of an overloaded callable.
///
/// Parameters stay grouped with the return annotation from the same declaration so callers can
/// inspect each overload without combining unrelated parameter and return types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverloadSignature {
    pub(super) parameters: Vec<StubOverloadParameter>,
    pub(super) return_type: String,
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

/// One parameter retained from an overload signature.
///
/// `kind` uses the stable serialized spellings `positional_only`, `positional_or_keyword`,
/// `var_positional`, `keyword_only`, or `var_keyword`. The annotation is the declared text, and
/// `has_default` records presence without retaining or evaluating the default expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StubOverloadParameter {
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) annotation: String,
    pub(super) has_default: bool,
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
    pub(super) schema: SchemaIr,
    pub(super) diagnostics: Vec<StubDiagnostic>,
    pub(super) complete: bool,
    pub(super) target: StubTargetProfile,
    pub(super) sources: Vec<StubSource>,
    pub(super) overloads: Vec<StubOverload>,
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
        if stub_manifest::check_module_depth(&self.schema).is_err() || !self.wire_metadata_valid() {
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
        if serialized_size(&document.extensions.stub)? > stub_manifest::MAX_BYTES {
            return Err(StubFailure::Limit(
                "static stub manifest exceeds its replay byte limit".to_owned(),
            ));
        }
        serde_json::to_string(&document)
            .map_err(|error| StubFailure::Serialization(error.to_string()))
    }

    fn wire_metadata_valid(&self) -> bool {
        let sources_valid = self.sources.len() <= stub_manifest::MAX_SOURCES
            && self.sources.iter().all(|source| {
                u64::try_from(source.bytes).is_ok_and(|bytes| {
                    stub_manifest::valid_stub_source(&source.path, &source.sha256, bytes)
                })
            })
            && self
                .sources
                .iter()
                .try_fold(0_u64, |sum, source| {
                    sum.checked_add(u64::try_from(source.bytes).ok()?)
                })
                .is_some_and(|bytes| bytes <= stub_manifest::MAX_TOTAL_SOURCE_BYTES);
        let diagnostics_valid = self.diagnostics.len() <= stub_manifest::MAX_DIAGNOSTICS
            && self.diagnostics.iter().all(|diagnostic| {
                stub_manifest::valid_stub_diagnostic(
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
                .is_some_and(|bytes| bytes <= stub_manifest::MAX_DIAGNOSTIC_TEXT_BYTES);
        sources_valid && diagnostics_valid
    }
}

#[cfg(test)]
mod schema_parity_stub;
