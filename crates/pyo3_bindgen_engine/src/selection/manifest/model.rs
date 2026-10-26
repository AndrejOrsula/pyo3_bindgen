//! Private semantic-manifest wire model.

use crate::Config;
use crate::selection::enum_source_facts::EnumSourceFacts;
use crate::selection::precision::SelectionPrecision;
use serde::Serialize;
use std::collections::BTreeMap;

/// The private result attached to the winning selected emission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SemanticManifest {
    pub(crate) generator_version: &'static str,
    pub(crate) requested: SelectionProfile,
    pub(crate) selected_model: String,
    pub(crate) effective_features: Vec<String>,
    pub(crate) acquisition: AcquisitionCompleteness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) producer: Option<super::super::ProducerAssessment>,
    pub(crate) source: SourceIdentity,
    pub(crate) operation_id: Option<String>,
    pub(crate) rust: RustArtifactIdentity,
    pub(crate) interfaces: Vec<RustInterface>,
    pub(crate) wrappers: Vec<WrapperSurface>,
    pub(crate) enums: Vec<EnumSurface>,
    pub(crate) properties: Vec<PropertySurface>,
    pub(crate) callables: Vec<PythonCallable>,
    pub(crate) builders: Vec<BuilderSurface>,
    pub(crate) exports: Vec<ExportSurface>,
    pub(crate) aliases: Vec<TypeAliasSurface>,
    pub(crate) selection: SelectionSurface,
    /// Precision is owned by the separate selection precision module. It remains typed inside
    /// this private artifact so its finite reason vocabulary cannot grow an unmetered JSON hole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) precision: Option<SelectionPrecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionProfile {
    pub(crate) roots: Vec<String>,
    pub(crate) referenced_types: String,
    pub(crate) config: Config,
    pub(crate) call_builders: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) type_families: Option<BTreeMap<&'static str, u32>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct AcquisitionCompleteness {
    pub(crate) complete: bool,
    pub(crate) source_kind: String,
    pub(crate) provenance: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SourceIdentity {
    pub(crate) input_hashes: Vec<SourceInputHash>,
    pub(crate) transport_sha256: Option<String>,
    pub(crate) transport_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SourceInputHash {
    pub(crate) path: String,
    pub(crate) hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustArtifactIdentity {
    pub(crate) sha256: String,
    pub(crate) bytes: usize,
}

/// One actual Rust declaration or implementation member.  `signature` deliberately excludes
/// bodies.  `docs` is kept separately so documentation changes are visible without contaminating
/// the callable signature contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustInterface {
    pub(crate) path: String,
    pub(crate) kind: String,
    pub(crate) visibility: String,
    pub(crate) signature: Option<String>,
    pub(crate) docs: Vec<String>,
    pub(crate) exposure: Vec<String>,
    pub(crate) fields: Vec<RustField>,
    pub(crate) tuple_shape: Option<String>,
    pub(crate) value: Option<String>,
    pub(crate) variants: Vec<RustVariant>,
    pub(crate) derives: Vec<String>,
    pub(crate) repr: Option<String>,
    pub(crate) impl_self: Option<String>,
    pub(crate) impl_trait: Option<String>,
    pub(crate) supertraits: Vec<String>,
    pub(crate) target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustField {
    pub(crate) name: Option<String>,
    pub(crate) visibility: String,
    pub(crate) ty: String,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RustVariant {
    pub(crate) name: String,
    pub(crate) discriminant: Option<String>,
    pub(crate) fields: Vec<RustField>,
    pub(crate) tuple_shape: Option<String>,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WrapperSurface {
    pub(crate) python_path: String,
    pub(crate) rust_path: Option<String>,
    pub(crate) direct_bases: Vec<String>,
    pub(crate) ancestors: Vec<String>,
    pub(crate) hierarchy_complete: Option<bool>,
    pub(crate) actual_supertraits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumSurface {
    pub(crate) python_path: String,
    pub(crate) rust_path: Option<String>,
    pub(crate) kind: String,
    pub(crate) string_backed: Option<bool>,
    pub(crate) variants: Vec<EnumVariantSurface>,
    pub(crate) aliases: Vec<EnumAliasSurface>,
    pub(crate) value_semantics: String,
    pub(crate) repr: Option<String>,
    pub(crate) ordered: bool,
    pub(crate) source: Option<EnumSourceFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumVariantSurface {
    pub(crate) python_name: String,
    pub(crate) rust_name: String,
    pub(crate) value_repr: String,
    pub(crate) discriminant: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EnumAliasSurface {
    pub(crate) python_name: String,
    pub(crate) rust_name: String,
    pub(crate) target_python_name: String,
    pub(crate) target_rust_name: String,
    pub(crate) value_repr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PropertySurface {
    pub(crate) python_path: String,
    pub(crate) getters: Vec<String>,
    pub(crate) setters: Vec<String>,
    pub(crate) mutable: bool,
    pub(crate) exposures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PythonCallable {
    pub(crate) python_path: String,
    pub(crate) kind: String,
    pub(crate) signature_readable: Option<bool>,
    pub(crate) parameters: Vec<PythonParameter>,
    pub(crate) rust_paths: Vec<String>,
    pub(crate) source_member: Option<String>,
    pub(crate) exposures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PythonParameter {
    pub(crate) ordinal: usize,
    pub(crate) original_ordinal: Option<usize>,
    pub(crate) python_name: String,
    pub(crate) rust_name: Option<String>,
    pub(crate) kind: String,
    pub(crate) has_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BuilderSurface {
    pub(crate) rust_type: String,
    pub(crate) path: String,
    pub(crate) visibility: String,
    pub(crate) entry_functions: Vec<String>,
    pub(crate) setters: Vec<String>,
    pub(crate) call: Option<String>,
    pub(crate) exposures: Vec<String>,
    pub(crate) python_path: String,
    pub(crate) source_member: String,
    pub(crate) class: Option<String>,
    pub(crate) dispatcher: String,
    pub(crate) parameters: Vec<BuilderParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BuilderParameter {
    pub(crate) python_name: String,
    pub(crate) kind: String,
    pub(crate) has_default: bool,
    pub(crate) required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExportSurface {
    pub(crate) origin: String,
    pub(crate) target: String,
    pub(crate) kind: String,
    pub(crate) rust_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TypeAliasSurface {
    pub(crate) python_path: Option<String>,
    pub(crate) path: String,
    pub(crate) visibility: String,
    pub(crate) target: String,
    pub(crate) docs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionSurface {
    pub(crate) retained: Vec<RetainedSymbol>,
    pub(crate) causes: Vec<SelectionCause>,
    pub(crate) fallbacks: Vec<SelectionFallback>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RetainedSymbol {
    pub(crate) symbol: String,
    pub(crate) extent: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionCause {
    pub(crate) symbol: String,
    pub(crate) extent: String,
    pub(crate) cause: String,
    pub(crate) from: Option<String>,
    pub(crate) from_extent: Option<String>,
    pub(crate) edge: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct SelectionFallback {
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) reason: String,
}
