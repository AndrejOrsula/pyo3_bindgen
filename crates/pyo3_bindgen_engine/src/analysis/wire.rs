//! Borrowed wire views and bounded serialization.

use super::{
    AnalysisByteLimitExceeded, AnalyzedEnumFamily, AnalyzedEnumMapping, AnalyzedEnumOutcome,
    AnalyzedEnumReason, AnalyzedOverloadGroup, AnalyzedOverloadLocation, AnalyzedOverloadParameter,
    AnalyzedOverloadSignature, AnnotationCause, AnnotationInfo, AnnotationOutcome,
    AnnotationStatus, Direction, EnumReference, Export, ExportKind, GenerationAnalysis,
    PositionIdentity, PositionKind, PositionMapping, PrecisionAssessment, PrecisionIdentity,
    Reason, RustLocation, RustScope, SymbolKind, TypeComponent, TypeOrigin, TypePosition,
    UninspectedReason,
};
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::{Config, PyBindgenError, RustArtifact, TextArtifact};
use serde::ser::SerializeSeq;
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::io::Write;

#[derive(Serialize)]
struct Document<'a> {
    operation_id: &'a str,
    generator_version: &'static str,
    source_kind: &'a str,
    selected_model: &'a str,
    effective_features: &'a [&'static str],
    options: Options<'a>,
    rust: RustIdentity,
    model_nodes: usize,
    positions: WireSlice<'a, TypePosition>,
    exports: WireSlice<'a, Export>,
    #[serde(skip_serializing_if = "Option::is_none")]
    overloads: Option<WireSlice<'a, AnalyzedOverloadGroup>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enum_mappings: Option<WireSlice<'a, AnalyzedEnumMapping>>,
    precision: Option<Assessment<'a>>,
}

#[derive(Serialize)]
struct Options<'a> {
    mode: &'static str,
    capture_ownership: bool,
    generation: &'a Config,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_builders: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    type_families: Option<std::collections::BTreeMap<&'static str, u32>>,
}

/// Source options already retained by the operation's identity projection.
pub(crate) struct AnalysisSource<'a> {
    pub(crate) config: &'a Config,
    pub(crate) kind: &'a str,
    pub(crate) capture_ownership: bool,
    pub(crate) call_builders: bool,
    pub(crate) type_families: std::collections::BTreeMap<&'static str, u32>,
}

#[derive(Serialize)]
struct RustIdentity {
    sha256: String,
    bytes: usize,
}

#[derive(Serialize)]
struct Assessment<'a> {
    policy: PrecisionIdentity<'a>,
    positions: usize,
    fallback_positions: usize,
    explicit_any_positions: usize,
    matching_positions: usize,
}

struct Wire<'a, T>(&'a T);
struct WireSlice<'a, T>(&'a [T]);

impl<'a, T> Serialize for WireSlice<'a, T>
where
    Wire<'a, T>: Serialize,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.0.len()))?;
        for value in self.0 {
            sequence.serialize_element(&Wire(value))?;
        }
        sequence.end()
    }
}

macro_rules! wire_string {
    ($kind:ty, $value:ident, $code:expr) => {
        impl Serialize for Wire<'_, $kind> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let $value = self.0;
                serializer.serialize_str($code)
            }
        }
    };
}

wire_string!(Reason, value, value.code());
wire_string!(AnnotationCause, value, value.code());
wire_string!(AnalyzedEnumFamily, value, value.code());
wire_string!(AnalyzedEnumOutcome, value, value.code());
wire_string!(AnalyzedEnumReason, value, value.code());
wire_string!(
    SymbolKind,
    value,
    match value {
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        SymbolKind::Closure => "closure",
        SymbolKind::Property => "property",
        SymbolKind::TypeAlias => "type_alias",
    }
);
wire_string!(
    Direction,
    value,
    match value {
        Direction::Owned => "owned",
        Direction::Parameter => "parameter",
    }
);
wire_string!(
    AnnotationStatus,
    value,
    match value {
        AnnotationStatus::Absent => "absent",
        AnnotationStatus::Inferred => "inferred",
        AnnotationStatus::Text => "text",
        AnnotationStatus::NoneValue => "none_value",
        AnnotationStatus::RuntimeObject => "runtime_object",
        AnnotationStatus::Unreadable => "unreadable",
        AnnotationStatus::Uninspected => "uninspected",
    }
);
wire_string!(
    AnnotationOutcome,
    value,
    match value {
        AnnotationOutcome::Parsed => "parsed",
        AnnotationOutcome::Unmapped => "unmapped",
        AnnotationOutcome::ParseFailed => "parse_failed",
        AnnotationOutcome::UntrustedSource => "untrusted_source",
        AnnotationOutcome::NotLowered => "not_lowered",
    }
);
wire_string!(
    UninspectedReason,
    value,
    match value {
        UninspectedReason::Variadic => "variadic",
        UninspectedReason::AsyncResult => "async_result",
        UninspectedReason::AsyncSetter => "async_setter",
        UninspectedReason::NoAccessor => "no_accessor",
        UninspectedReason::SyntheticParameter => "synthetic_parameter",
        UninspectedReason::TypeAlias => "type_alias",
        UninspectedReason::Structural => "structural",
    }
);
wire_string!(
    TypeOrigin,
    value,
    match value {
        TypeOrigin::Annotation => "annotation",
        TypeOrigin::ClassDeclaration => "class_declaration",
        TypeOrigin::RuntimeValue => "runtime_value",
        TypeOrigin::Getter => "getter",
        TypeOrigin::Unknown => "unknown",
        TypeOrigin::AsyncHandle => "async_handle",
        TypeOrigin::Structural => "structural",
    }
);
wire_string!(
    ExportKind,
    value,
    match value {
        ExportKind::Import => "import",
        ExportKind::Prelude => "prelude",
    }
);

impl Serialize for Wire<'_, PositionKind> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Position {
            Parameter { ordinal: usize },
            SyntheticParameter { ordinal: usize },
            Return,
            Getter,
            Setter,
            SetterResult,
            AwaitedReturn,
            TypeAlias,
        }
        match *self.0 {
            PositionKind::Parameter { ordinal } => Position::Parameter { ordinal },
            PositionKind::SyntheticParameter { ordinal } => {
                Position::SyntheticParameter { ordinal }
            }
            PositionKind::Return => Position::Return,
            PositionKind::Getter => Position::Getter,
            PositionKind::Setter => Position::Setter,
            PositionKind::SetterResult => Position::SetterResult,
            PositionKind::AwaitedReturn => Position::AwaitedReturn,
            PositionKind::TypeAlias => Position::TypeAlias,
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, RustScope> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Scope<'a> {
            Module,
            Inherent {
                class: &'a str,
                delegate: Option<&'a str>,
            },
            Trait {
                name: &'a str,
            },
            TraitImplementation {
                class: &'a str,
                trait_name: &'a str,
            },
            TypeAlias,
        }
        match self.0 {
            RustScope::Module => Scope::Module,
            RustScope::Inherent { class, delegate } => Scope::Inherent {
                class,
                delegate: delegate.as_deref(),
            },
            RustScope::Trait { name } => Scope::Trait { name },
            RustScope::TraitImplementation { class, trait_name } => {
                Scope::TraitImplementation { class, trait_name }
            }
            RustScope::TypeAlias => Scope::TypeAlias,
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, TypePosition> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Position<'a> {
            identity: Wire<'a, PositionIdentity>,
            mappings: WireSlice<'a, PositionMapping>,
        }
        Position {
            identity: Wire(&self.0.identity),
            mappings: WireSlice(&self.0.mappings),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, PositionIdentity> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Identity<'a> {
            symbol: &'a str,
            symbol_kind: Wire<'a, SymbolKind>,
            position: Wire<'a, PositionKind>,
            #[serde(skip_serializing_if = "Option::is_none")]
            signature_ordinal: Option<usize>,
        }
        Identity {
            symbol: &self.0.symbol,
            symbol_kind: Wire(&self.0.symbol_kind),
            position: Wire(&self.0.kind),
            signature_ordinal: self.0.signature_ordinal,
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, PositionMapping> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Mapping<'a> {
            bound_symbol: &'a str,
            declaring_member: Option<&'a str>,
            rust_module: &'a str,
            python_parameter: Option<&'a str>,
            owned_type: &'a str,
            parameter_type: &'a str,
            emitted_type: &'a str,
            direction: Wire<'a, Direction>,
            annotation: Wire<'a, AnnotationInfo>,
            effective_annotation: Wire<'a, AnnotationInfo>,
            annotation_source: Option<&'a str>,
            origin: Wire<'a, TypeOrigin>,
            components: WireSlice<'a, TypeComponent>,
            #[serde(skip_serializing_if = "Option::is_none")]
            enum_references: Option<WireSlice<'a, EnumReference>>,
            locations: WireSlice<'a, RustLocation>,
        }
        let value = self.0;
        Mapping {
            bound_symbol: &value.bound_symbol,
            declaring_member: value.declaring_member.as_deref(),
            rust_module: &value.rust_module,
            python_parameter: value.python_parameter.as_deref(),
            owned_type: &value.owned_type,
            parameter_type: &value.parameter_type,
            emitted_type: &value.emitted_type,
            direction: Wire(&value.direction),
            annotation: Wire(&value.annotation),
            effective_annotation: Wire(&value.effective_annotation),
            annotation_source: value.annotation_source.as_deref(),
            origin: Wire(&value.origin),
            components: WireSlice(&value.components),
            enum_references: (!value.enum_references.is_empty())
                .then_some(WireSlice(&value.enum_references)),
            locations: WireSlice(&value.locations),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnnotationInfo> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Annotation<'a> {
            status: Wire<'a, AnnotationStatus>,
            spelling: Option<&'a str>,
            outcome: Option<Wire<'a, AnnotationOutcome>>,
            uninspected_reason: Option<Wire<'a, UninspectedReason>>,
            causes: WireSlice<'a, AnnotationCause>,
        }
        Annotation {
            status: Wire(&self.0.status),
            spelling: self.0.spelling.as_deref(),
            outcome: self.0.outcome.as_ref().map(Wire),
            uninspected_reason: self.0.uninspected_reason.as_ref().map(Wire),
            causes: WireSlice(&self.0.causes),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, TypeComponent> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Component<'a> {
            path: &'a [usize],
            owned_reasons: WireSlice<'a, Reason>,
            parameter_reasons: WireSlice<'a, Reason>,
        }
        Component {
            path: &self.0.path,
            owned_reasons: WireSlice(&self.0.owned_reasons),
            parameter_reasons: WireSlice(&self.0.parameter_reasons),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, RustLocation> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Location<'a> {
            scope: Wire<'a, RustScope>,
            member: &'a str,
            parameter: Option<&'a str>,
        }
        Location {
            scope: Wire(&self.0.scope),
            member: &self.0.member,
            parameter: self.0.parameter.as_deref(),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, Export> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Edge<'a> {
            origin: &'a str,
            target: &'a str,
            kind: Wire<'a, ExportKind>,
        }
        Edge {
            origin: &self.0.origin,
            target: &self.0.target,
            kind: Wire(&self.0.kind),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnalyzedOverloadGroup> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Group<'a> {
            symbol: &'a str,
            symbol_kind: Wire<'a, SymbolKind>,
            signatures: WireSlice<'a, AnalyzedOverloadSignature>,
        }
        Group {
            symbol: self.0.symbol(),
            symbol_kind: Wire(&self.0.symbol_kind),
            signatures: WireSlice(self.0.signatures()),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnalyzedOverloadSignature> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Signature<'a> {
            ordinal: usize,
            parameters: WireSlice<'a, AnalyzedOverloadParameter>,
            return_annotation: Option<&'a str>,
            rust_locations: WireSlice<'a, AnalyzedOverloadLocation>,
        }
        Signature {
            ordinal: self.0.ordinal(),
            parameters: WireSlice(self.0.parameters()),
            return_annotation: self.0.return_annotation(),
            rust_locations: WireSlice(self.0.rust_locations()),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnalyzedOverloadParameter> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Parameter<'a> {
            name: &'a str,
            kind: &'static str,
            annotation: Option<&'a str>,
            has_default: bool,
        }
        Parameter {
            name: self.0.name(),
            kind: self.0.kind(),
            annotation: self.0.annotation(),
            has_default: self.0.has_default(),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnalyzedOverloadLocation> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Location<'a> {
            bound_symbol: &'a str,
            rust_module: &'a str,
            scope: Wire<'a, RustScope>,
            member: &'a str,
        }
        Location {
            bound_symbol: self.0.bound_symbol(),
            rust_module: self.0.rust_module(),
            scope: Wire(self.0.scope()),
            member: self.0.member(),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, AnalyzedEnumMapping> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct EnumMapping<'a> {
            symbol: &'a str,
            family: Wire<'a, AnalyzedEnumFamily>,
            outcome: Wire<'a, AnalyzedEnumOutcome>,
            reason: Wire<'a, AnalyzedEnumReason>,
            rust_locations: WireSlice<'a, AnalyzedOverloadLocation>,
        }
        let mapping = self.0;
        EnumMapping {
            symbol: &mapping.symbol,
            family: Wire(&mapping.family),
            outcome: Wire(&mapping.outcome),
            reason: Wire(&mapping.reason),
            rust_locations: WireSlice(&mapping.rust_locations),
        }
        .serialize(serializer)
    }
}

impl Serialize for Wire<'_, EnumReference> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Reference<'a> {
            path: &'a [usize],
            bound_symbol: &'a str,
            symbol: &'a str,
        }
        Reference {
            path: &self.0.path,
            bound_symbol: &self.0.bound_symbol,
            symbol: &self.0.symbol,
        }
        .serialize(serializer)
    }
}

#[derive(Debug)]
pub(crate) enum SerializationFailure {
    ByteLimit(AnalysisByteLimitExceeded),
    Generation(PyBindgenError),
}

impl From<PyBindgenError> for SerializationFailure {
    fn from(error: PyBindgenError) -> Self {
        Self::Generation(error)
    }
}

fn checkpoint(budget: &BudgetTracker) -> crate::Result<()> {
    budget.checkpoint_wall(ResourcePhase::Emission)?;
    budget.checkpoint_peak_rss_delta(ResourcePhase::Emission)
}

fn rust_sha256(bytes: &[u8], budget: &BudgetTracker) -> crate::Result<String> {
    checkpoint(budget)?;
    let mut hash = Sha256::new();
    for chunk in bytes.chunks(65_536) {
        hash.update(chunk);
        checkpoint(budget)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

struct Sink<'a> {
    bytes: Vec<u8>,
    maximum: usize,
    budget: &'a BudgetTracker,
    since_checkpoint: usize,
    failure: Option<SerializationFailure>,
}

impl Write for Sink<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let observed = self.bytes.len() as u128 + bytes.len() as u128;
        if observed > self.maximum as u128 {
            self.failure = Some(SerializationFailure::ByteLimit(
                AnalysisByteLimitExceeded::new(observed, self.maximum),
            ));
            return Err(std::io::Error::other("analysis byte limit exceeded"));
        }
        let mut remaining = bytes;
        while !remaining.is_empty() {
            let count = remaining.len().min(65_536 - self.since_checkpoint);
            self.bytes.extend_from_slice(&remaining[..count]);
            remaining = &remaining[count..];
            self.since_checkpoint += count;
            if self.since_checkpoint == 65_536 {
                if let Err(error) = checkpoint(self.budget) {
                    self.failure = Some(SerializationFailure::Generation(error));
                    return Err(std::io::Error::other("analysis resource check failed"));
                }
                self.since_checkpoint = 0;
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn serialize_analysis(
    analysis: &GenerationAnalysis,
    assessment: Option<&PrecisionAssessment>,
    artifact: &RustArtifact,
    source: AnalysisSource<'_>,
    maximum: usize,
    budget: &BudgetTracker,
) -> Result<TextArtifact, SerializationFailure> {
    checkpoint(budget)?;
    let mut canonical_config = source.config.clone();
    canonical_config.enum_raw_fallback_paths.sort();
    canonical_config.enum_raw_fallback_paths.dedup();
    canonical_config.blocklist_names.sort();
    canonical_config.blocklist_names.dedup();
    let enum_values_enabled = source.type_families.contains_key("flag_enum_values")
        || source.type_families.contains_key("open_enum_values");
    if enum_values_enabled != analysis.enum_mappings.is_some() {
        return Err(PyBindgenError::CodegenError(
            "selected enum analysis does not match enabled enum-value families".into(),
        )
        .into());
    }
    let enum_alias_identity_enabled = source.type_families.contains_key("enum_alias_identity");
    let has_enum_references = analysis.positions.iter().any(|position| {
        position
            .mappings
            .iter()
            .any(|mapping| !mapping.enum_references.is_empty())
    });
    if has_enum_references && !enum_alias_identity_enabled {
        return Err(PyBindgenError::CodegenError(
            "selected enum alias references exist without the enum alias identity family".into(),
        )
        .into());
    }
    let document = Document {
        operation_id: analysis.operation_id(),
        generator_version: env!("CARGO_PKG_VERSION"),
        source_kind: source.kind,
        selected_model: analysis.selected_model(),
        effective_features: analysis.effective_features(),
        options: Options {
            mode: "observed",
            capture_ownership: source.capture_ownership,
            generation: &canonical_config,
            call_builders: source.call_builders.then_some(true),
            type_families: (!source.type_families.is_empty()).then_some(source.type_families),
        },
        rust: RustIdentity {
            sha256: rust_sha256(artifact.bytes(), budget)?,
            bytes: artifact.len(),
        },
        model_nodes: analysis.model_nodes(),
        positions: WireSlice(analysis.positions()),
        exports: WireSlice(analysis.exports()),
        overloads: analysis.overloads().map(WireSlice),
        enum_mappings: analysis.enum_mappings().map(WireSlice),
        precision: assessment.map(|value| Assessment {
            policy: value.policy().identity(),
            positions: value.positions(),
            fallback_positions: value.fallback_positions(),
            explicit_any_positions: value.explicit_any_positions(),
            matching_positions: value.matching_positions(),
        }),
    };
    let mut sink = Sink {
        bytes: Vec::new(),
        maximum,
        budget,
        since_checkpoint: 0,
        failure: None,
    };
    let serialized = serde_json::to_writer(&mut sink, &document)
        .and_then(|()| sink.write_all(b"\n").map_err(serde_json::Error::io));
    if let Some(error) = sink.failure {
        return Err(error);
    }
    serialized.map_err(|error| {
        PyBindgenError::CodegenError(format!("failed to serialize analysis: {error}"))
    })?;
    let contents = String::from_utf8(sink.bytes).map_err(|error| {
        PyBindgenError::CodegenError(format!("invalid serialized analysis UTF-8: {error}"))
    })?;
    checkpoint(budget)?;
    Ok(TextArtifact::new(contents))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_sidecar_has_fixed_field_order_and_canonical_bytes() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "single",
            effective_features: Vec::new(),
            positions: Vec::new(),
            exports: Vec::new(),
            overloads: None,
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let result = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::new(),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let expected = concat!(
            "{\"operation_id\":\"op:fnv1a64:0000000000000000\",\"generator_version\":\"",
            env!("CARGO_PKG_VERSION"),
            "\",\"source_kind\":\"external_ir\",\"selected_model\":\"single\",\"effective_features\":[],",
            "\"options\":{\"mode\":\"observed\",\"capture_ownership\":false,\"generation\":{",
            "\"traverse_submodules\":true,\"generate_preludes\":true,\"generate_imports\":true,",
            "\"generate_classes\":true,\"generate_enums\":true,\"enum_raw_fallback_paths\":[],",
            "\"enum_ir_class_fallback\":false,\"enum_ir_string_backed\":false,\"generate_type_vars\":true,",
            "\"generate_functions\":true,\"generate_properties\":true,\"generate_docs\":true,",
            "\"generate_provenance\":true,\"blocklist_names\":[\"builtins\",\"test\",\"testing\",\"tests\"],",
            "\"include_private\":false,\"deduplicate_inherited_members\":true,\"generate_inherent_forwarders\":true,",
            "\"lenient_external_ir\":false,\"generate_dependencies\":false,\"strict_completeness\":false,",
            "\"suppress_python_stdout\":true,\"suppress_python_stderr\":true}},",
            "\"rust\":{\"sha256\":\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\",\"bytes\":0},",
            "\"model_nodes\":0,\"positions\":[],\"exports\":[],\"precision\":null}\n",
        );
        assert_eq!(result.contents(), expected);
    }

    #[test]
    fn enabled_overload_family_serializes_correlated_signatures_and_ordinal_identity() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "single",
            effective_features: Vec::new(),
            positions: vec![TypePosition {
                identity: PositionIdentity {
                    symbol: "pkg.call".into(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::Return,
                    signature_ordinal: Some(1),
                },
                mappings: Vec::new(),
            }],
            exports: Vec::new(),
            overloads: Some(vec![AnalyzedOverloadGroup {
                symbol: "pkg.call".into(),
                symbol_kind: SymbolKind::Function,
                signatures: vec![AnalyzedOverloadSignature {
                    ordinal: 1,
                    parameters: vec![AnalyzedOverloadParameter {
                        name: "x".into(),
                        kind: "positional_or_keyword",
                        annotation: None,
                        has_default: false,
                    }],
                    return_annotation: Some("int".into()),
                    rust_locations: vec![AnalyzedOverloadLocation {
                        bound_symbol: "pkg.call".into(),
                        rust_module: "pkg".into(),
                        scope: RustScope::Module,
                        member: "call_overload_1".into(),
                    }],
                }],
            }]),
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let families = std::collections::BTreeMap::from([("overloads", 1)]);
        let result = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: families,
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_str(result.contents()).unwrap();
        assert_eq!(document["overloads"][0]["symbol"], "pkg.call");
        assert_eq!(
            document["overloads"][0]["signatures"][0]["return_annotation"],
            "int"
        );
        assert_eq!(
            document["overloads"][0]["signatures"][0]["parameters"][0]["annotation"],
            serde_json::Value::Null
        );
        assert_eq!(document["positions"][0]["identity"]["signature_ordinal"], 1);
        assert_eq!(
            document["overloads"][0]["signatures"][0]["rust_locations"][0]["member"],
            "call_overload_1"
        );
    }

    #[test]
    fn enabled_overload_family_with_no_groups_keeps_an_empty_array() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "single",
            effective_features: Vec::new(),
            positions: Vec::new(),
            exports: Vec::new(),
            overloads: Some(Vec::new()),
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let result = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::from([("overloads", 1)]),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_str(result.contents()).unwrap();
        assert_eq!(document["overloads"], serde_json::json!([]));
    }

    #[test]
    fn async_task_family_serializes_awaited_result_without_overload_correlation() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "single",
            effective_features: Vec::new(),
            positions: vec![TypePosition {
                identity: PositionIdentity {
                    symbol: "pkg.call".into(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::AwaitedReturn,
                    signature_ordinal: None,
                },
                mappings: Vec::new(),
            }],
            exports: Vec::new(),
            overloads: None,
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let result = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::from([("async_tasks", 1)]),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_str(result.contents()).unwrap();
        assert_eq!(
            document["positions"][0]["identity"]["position"]["kind"],
            "awaited_return"
        );
        assert!(
            document["positions"][0]["identity"]
                .get("signature_ordinal")
                .is_none()
        );
        assert_eq!(document["options"]["type_families"]["async_tasks"], 1);
        let schema: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schemas/analysis.json"
        )))
        .unwrap();
        let validator = jsonschema::draft202012::new(&schema).unwrap();
        assert!(validator.is_valid(&document));

        let disabled = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::new(),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let disabled: serde_json::Value = serde_json::from_str(disabled.contents()).unwrap();
        assert!(!validator.is_valid(&disabled));
    }

    #[test]
    fn enabled_enum_value_family_serializes_selected_outcomes_and_locations() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "deduplicated",
            effective_features: Vec::new(),
            positions: Vec::new(),
            exports: Vec::new(),
            overloads: None,
            enum_mappings: Some(vec![
                AnalyzedEnumMapping {
                    symbol: "pkg.Permissions".into(),
                    family: AnalyzedEnumFamily::FlagBits,
                    outcome: AnalyzedEnumOutcome::Mapped,
                    reason: AnalyzedEnumReason::Mapped,
                    rust_locations: vec![AnalyzedOverloadLocation {
                        bound_symbol: "pkg.Permissions".into(),
                        rust_module: "pkg".into(),
                        scope: RustScope::Module,
                        member: "Permissions".into(),
                    }],
                },
                AnalyzedEnumMapping {
                    symbol: "pkg.Status".into(),
                    family: AnalyzedEnumFamily::OpenInteger,
                    outcome: AnalyzedEnumOutcome::Fallback,
                    reason: AnalyzedEnumReason::MetadataAbsent,
                    rust_locations: Vec::new(),
                },
            ]),
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let document = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::from([("flag_enum_values", 1)]),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_str(document.contents()).unwrap();
        assert_analysis_schema(&document);
        assert_eq!(document["enum_mappings"][0]["symbol"], "pkg.Permissions");
        assert_eq!(document["enum_mappings"][0]["outcome"], "mapped");
        assert_eq!(document["enum_mappings"][0]["reason"], "mapped");
        assert_eq!(
            document["enum_mappings"][0]["rust_locations"][0]["member"],
            "Permissions"
        );
        assert_eq!(document["enum_mappings"][1]["outcome"], "fallback");
        assert_eq!(document["enum_mappings"][1]["reason"], "metadata_absent");
        assert_eq!(
            document["enum_mappings"][1]["rust_locations"],
            serde_json::json!([])
        );
    }

    #[test]
    fn enum_family_requires_enum_mapping_observations() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "single",
            effective_features: Vec::new(),
            positions: Vec::new(),
            exports: Vec::new(),
            overloads: None,
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        assert!(
            serialize_analysis(
                &analysis,
                None,
                &artifact,
                AnalysisSource {
                    config: &Config::default(),
                    kind: "external_ir",
                    capture_ownership: false,
                    call_builders: false,
                    type_families: std::collections::BTreeMap::from([("open_enum_values", 1)]),
                },
                usize::MAX,
                &budget,
            )
            .is_err()
        );
    }

    #[test]
    fn enum_alias_identity_is_attached_to_its_source_position() {
        let analysis = GenerationAnalysis {
            operation_id: "op:fnv1a64:0000000000000000".into(),
            selected_model: "deduplicated",
            effective_features: Vec::new(),
            positions: vec![TypePosition {
                identity: PositionIdentity {
                    symbol: "pkg.consume".into(),
                    symbol_kind: SymbolKind::Function,
                    kind: PositionKind::Parameter { ordinal: 0 },
                    signature_ordinal: None,
                },
                mappings: vec![PositionMapping {
                    bound_symbol: "pkg.consume".into(),
                    declaring_member: None,
                    rust_module: "pkg".into(),
                    python_parameter: Some("value".into()),
                    owned_type: "RealEnum".into(),
                    parameter_type: "& RealEnum".into(),
                    emitted_type: "& RealEnum".into(),
                    direction: Direction::Parameter,
                    annotation: AnnotationInfo {
                        status: AnnotationStatus::Text,
                        spelling: Some("PublicEnum".into()),
                        outcome: Some(AnnotationOutcome::Parsed),
                        uninspected_reason: None,
                        causes: Vec::new(),
                    },
                    effective_annotation: AnnotationInfo {
                        status: AnnotationStatus::Text,
                        spelling: Some("PublicEnum".into()),
                        outcome: Some(AnnotationOutcome::Parsed),
                        uninspected_reason: None,
                        causes: Vec::new(),
                    },
                    annotation_source: Some("pkg.consume".into()),
                    origin: TypeOrigin::Annotation,
                    components: Vec::new(),
                    enum_references: vec![EnumReference {
                        path: Vec::new(),
                        bound_symbol: "pkg.PublicEnum".into(),
                        symbol: "pkg.types.RealEnum".into(),
                    }],
                    locations: vec![RustLocation {
                        scope: RustScope::Module,
                        member: "consume".into(),
                        parameter: Some("value".into()),
                    }],
                }],
            }],
            exports: Vec::new(),
            overloads: None,
            enum_mappings: None,
            model_nodes: 0,
        };
        let artifact = RustArtifact::from_tokens(proc_macro2::TokenStream::new()).unwrap();
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let document = serialize_analysis(
            &analysis,
            None,
            &artifact,
            AnalysisSource {
                config: &Config::default(),
                kind: "external_ir",
                capture_ownership: false,
                call_builders: false,
                type_families: std::collections::BTreeMap::from([("enum_alias_identity", 1)]),
            },
            usize::MAX,
            &budget,
        )
        .unwrap();
        let document: serde_json::Value = serde_json::from_str(document.contents()).unwrap();
        assert_analysis_schema(&document);
        assert_eq!(
            document["positions"][0]["mappings"][0]["enum_references"][0]["bound_symbol"],
            "pkg.PublicEnum"
        );
        assert_eq!(
            document["positions"][0]["mappings"][0]["enum_references"][0]["symbol"],
            "pkg.types.RealEnum"
        );
    }

    fn assert_analysis_schema(document: &serde_json::Value) {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../../../schemas/analysis.json")).unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        assert!(validator.is_valid(document), "invalid analysis: {document}");
    }

    #[test]
    fn rust_digest_matches_the_standard_known_answer() {
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        assert_eq!(
            rust_sha256(b"abc", &budget).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn escaped_unicode_crosses_writer_checkpoints_without_changing_json() {
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let value = "λ\n\"".repeat(40_000);
        let mut sink = Sink {
            bytes: Vec::new(),
            maximum: 1_000_000,
            budget: &budget,
            since_checkpoint: 0,
            failure: None,
        };
        serde_json::to_writer(&mut sink, &value).unwrap();
        assert!(sink.bytes.len() > 65_536);
        assert_eq!(
            serde_json::from_slice::<String>(&sink.bytes).unwrap(),
            value
        );
        assert!(sink.failure.is_none());
    }

    #[test]
    fn bounded_sink_rejects_before_appending_and_keeps_typed_resource_errors() {
        let budget = BudgetTracker::new(crate::GenerationBudget::default());
        let mut sink = Sink {
            bytes: Vec::new(),
            maximum: 3,
            budget: &budget,
            since_checkpoint: 0,
            failure: None,
        };
        sink.write_all(b"abc").unwrap();
        assert!(sink.write_all(b"d").is_err());
        assert_eq!(sink.bytes, b"abc");
        assert!(
            matches!(sink.failure, Some(SerializationFailure::ByteLimit(error)) if error.observed() == 4 && error.limit() == 3)
        );
        let budget = BudgetTracker::new(crate::GenerationBudget {
            max_wall_time: std::time::Duration::ZERO,
            ..crate::GenerationBudget::default()
        });
        let mut sink = Sink {
            bytes: Vec::new(),
            maximum: usize::MAX,
            budget: &budget,
            since_checkpoint: 0,
            failure: None,
        };
        assert!(sink.write_all(&vec![b'x'; 65_537]).is_err());
        assert_eq!(sink.bytes.len(), 65_536);
        assert!(
            matches!(sink.failure, Some(SerializationFailure::Generation(PyBindgenError::ResourceLimitExceeded(error))) if error.kind == crate::ResourceKind::WallTime && error.phase == ResourcePhase::Emission)
        );
    }
}

#[cfg(test)]
mod schema_parity_analysis;
