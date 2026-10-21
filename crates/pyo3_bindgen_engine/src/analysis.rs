//! Observed explanations of the selected generated Rust surface.
//!
//! Analysis consumes observations already made by acquisition and emission. It does not
//! inspect Python again or resolve annotations a second time. Precision rejection is a
//! separate opt-in operation over the same selected observations.
//! Positions cover source parameters, results, properties and aliases. Generated Python
//! tokens, receivers, result shells, storage and support helpers are not source positions.
//! Public enums are extensible; this in-memory API has no serialization contract.

mod output;
mod precision;
mod projection;
mod wire;

pub(crate) use projection::canonical_member;

pub use output::{
    AnalysisByteLimitExceeded, AnalysisOutput, AnalysisOutputFailure, AnalysisOutputFailureKind,
    AnalysisOutputOptions,
};
pub(crate) use wire::{AnalysisSource, SerializationFailure, serialize_analysis};

pub use precision::{
    PrecisionArtifact, PrecisionAssessment, PrecisionConfigError, PrecisionFailure,
    PrecisionFailureKind, PrecisionPolicy,
};
pub(crate) use precision::{PrecisionIdentity, SymbolSelection};

pub(crate) struct ProjectedAnalysis {
    pub(crate) analysis: GenerationAnalysis,
    pub(crate) unmatched_symbols: Vec<String>,
}

/// Canonical Rust and its ordinary report, with explanations of the selected mappings.
#[derive(Debug, Clone)]
pub struct AnalyzedArtifact {
    generated: crate::GeneratedArtifact,
    analysis: GenerationAnalysis,
}

impl AnalyzedArtifact {
    pub(crate) const fn new(
        generated: crate::GeneratedArtifact,
        analysis: GenerationAnalysis,
    ) -> Self {
        Self {
            generated,
            analysis,
        }
    }

    /// The ordinary artifact, report and generation work counters.
    pub const fn generated(&self) -> &crate::GeneratedArtifact {
        &self.generated
    }

    /// Explanations derived once from the selected candidate.
    pub const fn analysis(&self) -> &GenerationAnalysis {
        &self.analysis
    }

    /// Take ownership of both results without regenerating or reformatting Rust.
    pub fn into_parts(self) -> (crate::GeneratedArtifact, GenerationAnalysis) {
        (self.generated, self.analysis)
    }
}

/// Immutable, deterministically ordered explanations for one observed operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationAnalysis {
    operation_id: String,
    selected_model: &'static str,
    effective_features: Vec<&'static str>,
    positions: Vec<TypePosition>,
    exports: Vec<Export>,
    overloads: Option<Vec<AnalyzedOverloadGroup>>,
    enum_mappings: Option<Vec<AnalyzedEnumMapping>>,
    model_nodes: usize,
}

impl GenerationAnalysis {
    /// The same correlation ID as the ordinary report and generation traces.
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    /// `single`, `flat` or `deduplicated`, as selected by existing emission.
    pub const fn selected_model(&self) -> &'static str {
        self.selected_model
    }
    /// Enabled compilation flags relevant to acquisition and generated mappings.
    pub fn effective_features(&self) -> &[&'static str] {
        &self.effective_features
    }
    /// Positions in source-symbol, member-kind and position-kind order.
    pub fn positions(&self) -> &[TypePosition] {
        &self.positions
    }
    /// Finite explicit emitted import/prelude edges; module aliases are not expanded.
    pub fn exports(&self) -> &[Export] {
        &self.exports
    }
    /// Correlated overload declarations when the overload family was enabled.
    pub fn overloads(&self) -> Option<&[AnalyzedOverloadGroup]> {
        self.overloads.as_deref()
    }
    /// Flag/open enum mappings retained by the enabled enum-value families.
    pub fn enum_mappings(&self) -> Option<&[AnalyzedEnumMapping]> {
        self.enum_mappings.as_deref()
    }
    /// Derived graph nodes checked independently against `GenerationBudget::max_model_nodes`.
    pub const fn model_nodes(&self) -> usize {
        self.model_nodes
    }
}

/// Kind of source member, separate from its spelling and emitted Rust scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum SymbolKind {
    Function,
    Method,
    Closure,
    Property,
    TypeAlias,
}

/// Semantic slot of a source member. Original ordinals include removed receivers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum PositionKind {
    Parameter {
        ordinal: usize,
    },
    SyntheticParameter {
        ordinal: usize,
    },
    Return,
    Getter,
    Setter,
    SetterResult,
    /// Successful value returned inside an emitted async Task helper.
    AwaitedReturn,
    TypeAlias,
}

/// Stable source identity; display names and Rust locations are deliberately separate.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PositionIdentity {
    symbol: String,
    symbol_kind: SymbolKind,
    kind: PositionKind,
    signature_ordinal: Option<usize>,
}

impl PositionIdentity {
    /// Observed declaring source member, shared by aliases and inherited locations.
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Source member category.
    pub const fn symbol_kind(&self) -> SymbolKind {
        self.symbol_kind
    }
    /// Original source slot or generated structural result.
    pub const fn kind(&self) -> &PositionKind {
        &self.kind
    }
    /// One-based source overload ordinal; absent for ordinary callable positions.
    pub const fn signature_ordinal(&self) -> Option<usize> {
        self.signature_ordinal
    }
}

/// One source callable and its retained correlated overload signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadGroup {
    symbol: String,
    symbol_kind: SymbolKind,
    signatures: Vec<AnalyzedOverloadSignature>,
}

impl AnalyzedOverloadGroup {
    /// Canonical Python callable identity.
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Source callable category.
    pub const fn symbol_kind(&self) -> SymbolKind {
        self.symbol_kind
    }
    /// Retained signatures in source order.
    pub fn signatures(&self) -> &[AnalyzedOverloadSignature] {
        &self.signatures
    }
}

/// One correlated overload declaration and its actually emitted Rust locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadSignature {
    ordinal: usize,
    parameters: Vec<AnalyzedOverloadParameter>,
    return_annotation: Option<String>,
    rust_locations: Vec<AnalyzedOverloadLocation>,
}

impl AnalyzedOverloadSignature {
    /// One-based source signature ordinal.
    pub const fn ordinal(&self) -> usize {
        self.ordinal
    }
    /// Ordered source parameter declarations.
    pub fn parameters(&self) -> &[AnalyzedOverloadParameter] {
        &self.parameters
    }
    /// Declared return spelling; absent annotations remain `None`.
    pub fn return_annotation(&self) -> Option<&str> {
        self.return_annotation.as_deref()
    }
    /// Distinct final Rust declaration locations.
    pub fn rust_locations(&self) -> &[AnalyzedOverloadLocation] {
        &self.rust_locations
    }
}

/// Source declaration for one overload parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadParameter {
    name: String,
    kind: &'static str,
    annotation: Option<String>,
    has_default: bool,
}

impl AnalyzedOverloadParameter {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub const fn kind(&self) -> &'static str {
        self.kind
    }
    pub fn annotation(&self) -> Option<&str> {
        self.annotation.as_deref()
    }
    pub const fn has_default(&self) -> bool {
        self.has_default
    }
}

/// Final Rust binding location associated with one overload signature.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AnalyzedOverloadLocation {
    bound_symbol: String,
    rust_module: String,
    scope: RustScope,
    member: String,
}

/// Enum family whose value semantics were requested for generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum AnalyzedEnumFamily {
    FlagBits,
    OpenInteger,
    OpenString,
}

impl AnalyzedEnumFamily {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::FlagBits => "flag_bits",
            Self::OpenInteger => "open_integer",
            Self::OpenString => "open_string",
        }
    }
}

/// Outcome for a selected enum declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum AnalyzedEnumOutcome {
    Mapped,
    Fallback,
    Omitted,
}

impl AnalyzedEnumOutcome {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::Fallback => "fallback",
            Self::Omitted => "omitted",
        }
    }
}

/// Stable explanation for one enum declaration outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum AnalyzedEnumReason {
    Mapped,
    MetadataAbsent,
    MetadataUnavailable,
    UnsupportedPolicy,
    UnsupportedValue,
    ConfigurationDisabled,
    ClassFallback,
    MirrorFallback,
}

impl AnalyzedEnumReason {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::MetadataAbsent => "metadata_absent",
            Self::MetadataUnavailable => "metadata_unavailable",
            Self::UnsupportedPolicy => "unsupported_policy",
            Self::UnsupportedValue => "unsupported_value",
            Self::ConfigurationDisabled => "configuration_disabled",
            Self::ClassFallback => "class_fallback",
            Self::MirrorFallback => "mirror_fallback",
        }
    }
}

/// Selected enum declaration and its actual emitted wrapper/member identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedEnumMapping {
    symbol: String,
    family: AnalyzedEnumFamily,
    outcome: AnalyzedEnumOutcome,
    reason: AnalyzedEnumReason,
    rust_locations: Vec<AnalyzedOverloadLocation>,
}

impl AnalyzedEnumMapping {
    /// Canonical Python enum definition path.
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    pub const fn family(&self) -> AnalyzedEnumFamily {
        self.family
    }
    pub const fn outcome(&self) -> AnalyzedEnumOutcome {
        self.outcome
    }
    pub const fn reason(&self) -> AnalyzedEnumReason {
        self.reason
    }
    /// Final selected Rust wrapper, constants and alias identifiers.
    pub fn rust_locations(&self) -> &[AnalyzedOverloadLocation] {
        &self.rust_locations
    }
}

impl AnalyzedOverloadLocation {
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }
    pub fn rust_module(&self) -> &str {
        &self.rust_module
    }
    pub const fn scope(&self) -> &RustScope {
        &self.scope
    }
    pub fn member(&self) -> &str {
        &self.member
    }
}

/// One canonical source position, potentially emitted in several Rust contexts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypePosition {
    identity: PositionIdentity,
    mappings: Vec<PositionMapping>,
}

impl TypePosition {
    /// Canonical source key, independent of generated Rust names.
    pub const fn identity(&self) -> &PositionIdentity {
        &self.identity
    }
    /// Actual contextual mappings; no discarded candidate contributes to this list.
    pub fn mappings(&self) -> &[PositionMapping] {
        &self.mappings
    }
    /// Whether an actually emitted direction has any fallback reason.
    ///
    /// Nested reasons and multiple locations still describe one position. This predicate
    /// is descriptive, not a rejection policy or a discovery-completeness judgment.
    pub fn has_fallback(&self) -> bool {
        self.mappings.iter().any(|mapping| {
            mapping.components.iter().any(|component| {
                component
                    .reasons(mapping.direction)
                    .iter()
                    .any(|reason| reason.is_fallback())
            })
        })
    }
}

/// Conversion direction used at this emitted position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Direction {
    Owned,
    Parameter,
}

/// Type tokens and observed provenance in one actual Rust module/scope context.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PositionMapping {
    bound_symbol: String,
    declaring_member: Option<String>,
    rust_module: String,
    python_parameter: Option<String>,
    owned_type: String,
    parameter_type: String,
    emitted_type: String,
    direction: Direction,
    annotation: AnnotationInfo,
    effective_annotation: AnnotationInfo,
    annotation_source: Option<String>,
    origin: TypeOrigin,
    components: Vec<TypeComponent>,
    enum_references: Vec<EnumReference>,
    locations: Vec<RustLocation>,
}

impl PositionMapping {
    /// Python member path bound in this generated context, before canonical ownership.
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }

    /// Proven declaring member when owner acquisition or the IR declaration supplies it.
    /// `None` means unavailable; canonical grouping then conservatively retains the
    /// acquired bound source member rather than inferring equivalence.
    pub fn declaring_member(&self) -> Option<&str> {
        self.declaring_member.as_deref()
    }
    /// Actual sanitized Rust module path, relative to the generated root.
    pub fn rust_module(&self) -> &str {
        &self.rust_module
    }
    /// Original Python parameter spelling when this is a callable parameter.
    pub fn python_parameter(&self) -> Option<&str> {
        self.python_parameter.as_deref()
    }
    /// Exact retained owned type tokens (without the `PyResult` shell).
    pub fn owned_type(&self) -> &str {
        &self.owned_type
    }
    /// Exact retained parameter type tokens.
    pub fn parameter_type(&self) -> &str {
        &self.parameter_type
    }
    /// Actual selected type tokens at the locations below.
    pub fn emitted_type(&self) -> &str {
        &self.emitted_type
    }
    /// Direction actually emitted at this position.
    pub const fn direction(&self) -> Direction {
        self.direction
    }
    /// Direct input status, retained even when a property uses another observation.
    pub const fn annotation(&self) -> &AnnotationInfo {
        &self.annotation
    }
    /// Observation used by acquisition to select the lowered type.
    pub const fn effective_annotation(&self) -> &AnnotationInfo {
        &self.effective_annotation
    }
    /// Source member of that effective observation, when known.
    pub fn annotation_source(&self) -> Option<&str> {
        self.annotation_source.as_deref()
    }
    /// How acquisition obtained the effective type.
    pub const fn origin(&self) -> TypeOrigin {
        self.origin
    }
    /// Root and retained nested lowering decisions, in depth-first order.
    pub fn components(&self) -> &[TypeComponent] {
        &self.components
    }
    /// Canonical enum owners reached through actual source lookup aliases.
    pub fn enum_references(&self) -> &[EnumReference] {
        &self.enum_references
    }
    /// Actual emitted declarations, implementations or forwarders.
    pub fn locations(&self) -> &[RustLocation] {
        &self.locations
    }
}

/// Canonical target of one enum type reference in an annotation tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EnumReference {
    path: Vec<usize>,
    bound_symbol: String,
    symbol: String,
}

impl EnumReference {
    /// Component path in the retained lowering tree; empty for a root enum reference.
    pub fn path(&self) -> &[usize] {
        &self.path
    }
    /// Actual source lookup address used by the selected resolver.
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }
    /// Canonical enum definition path.
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
}

/// What acquisition actually observed, without formatting arbitrary Python objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationStatus {
    Absent,
    Inferred,
    Text,
    NoneValue,
    RuntimeObject,
    Unreadable,
    Uninspected,
}

/// Result of the existing parser, distinct from the eventual Rust mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationOutcome {
    Parsed,
    Unmapped,
    ParseFailed,
    UntrustedSource,
    NotLowered,
}

/// Why there was deliberately no annotation inspection for this slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum UninspectedReason {
    Variadic,
    AsyncResult,
    AsyncSetter,
    NoAccessor,
    SyntheticParameter,
    TypeAlias,
    Structural,
}

/// Whole-annotation parser branch flags. These do not identify individual components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationCause {
    ExplicitAny,
    Mapping,
    Sequence,
    Iterable,
    Iterator,
    Callable,
    ForbiddenName,
}

impl AnnotationCause {
    /// Stable machine-readable name of the observed parser branch.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ExplicitAny => "explicit_any",
            Self::Mapping => "mapping",
            Self::Sequence => "sequence",
            Self::Iterable => "iterable",
            Self::Iterator => "iterator",
            Self::Callable => "callable",
            Self::ForbiddenName => "forbidden_name",
        }
    }
}

/// Bounded status/flags plus an already-observed textual spelling, when available.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AnnotationInfo {
    status: AnnotationStatus,
    spelling: Option<String>,
    outcome: Option<AnnotationOutcome>,
    uninspected_reason: Option<UninspectedReason>,
    causes: Vec<AnnotationCause>,
}

impl AnnotationInfo {
    /// Distinguishes absent, inferred, declared, unreadable and deliberately skipped data.
    pub const fn status(&self) -> AnnotationStatus {
        self.status
    }
    /// Text already captured by acquisition; runtime objects may have no spelling.
    pub fn spelling(&self) -> Option<&str> {
        self.spelling.as_deref()
    }
    /// Existing parse outcome, only for a declared input.
    pub const fn outcome(&self) -> Option<AnnotationOutcome> {
        self.outcome
    }
    /// Reason for deliberately omitted metadata inspection.
    pub const fn uninspected_reason(&self) -> Option<UninspectedReason> {
        self.uninspected_reason
    }
    /// Sorted bounded parser flags for this entire annotation.
    pub fn causes(&self) -> &[AnnotationCause] {
        &self.causes
    }
}

/// Origin of the type chosen during acquisition; not a second resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum TypeOrigin {
    Annotation,
    ClassDeclaration,
    RuntimeValue,
    Getter,
    Unknown,
    AsyncHandle,
    Structural,
}

/// Actual Rust scope containing an emitted signature or type alias.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RustScope {
    Module,
    Inherent {
        class: String,
        delegate: Option<String>,
    },
    Trait {
        name: String,
    },
    TraitImplementation {
        class: String,
        trait_name: String,
    },
    TypeAlias,
}

/// One final Rust location, relative to its mapping's Rust module.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RustLocation {
    scope: RustScope,
    member: String,
    parameter: Option<String>,
}

impl RustLocation {
    /// Declaration/implementation scope, retaining actual forwarder delegates.
    pub const fn scope(&self) -> &RustScope {
        &self.scope
    }
    /// Final allocated function or alias identifier, including raw-identifier escaping.
    pub fn member(&self) -> &str {
        &self.member
    }
    /// Final parameter identifier; absent for results and aliases.
    pub fn parameter(&self) -> Option<&str> {
        self.parameter.as_deref()
    }
}

/// A retained component of the selected lowering tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeComponent {
    path: Vec<usize>,
    owned_reasons: Vec<Reason>,
    parameter_reasons: Vec<Reason>,
}

impl TypeComponent {
    /// Zero-based child indices; empty for the root. Erased children have no components.
    pub fn path(&self) -> &[usize] {
        &self.path
    }
    /// Reasons when the entire position uses its owned mapping.
    pub fn owned_reasons(&self) -> &[Reason] {
        &self.owned_reasons
    }
    /// Reasons when the entire position uses its parameter mapping.
    /// Nested container elements use their owned mapping in either direction.
    pub fn parameter_reasons(&self) -> &[Reason] {
        &self.parameter_reasons
    }
    /// Reasons for a selected direction.
    pub fn reasons(&self, direction: Direction) -> &[Reason] {
        match direction {
            Direction::Owned => &self.owned_reasons,
            Direction::Parameter => &self.parameter_reasons,
        }
    }
}

/// Stable reason taxonomy derived from observed input and actual lowering branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Reason {
    Mapped,
    ExplicitAny,
    MissingAnnotation,
    UnreadableAnnotation,
    UninspectedAnnotation,
    UntrustedAnnotation,
    InvalidAnnotation,
    MissingTypeInformation,
    DynamicAnnotation,
    UnresolvedReference,
    KnownTypeUnavailable,
    TypeVariable,
    NonRuntimeProtocol,
    UnsupportedUnion,
    NoneDynamic,
    UnsupportedBuiltin,
    AsyncHandle,
    DictionaryUnhashableKey,
    DictionaryDynamicValue,
    SetElementErased,
    FrozenSetElementErased,
    TupleElementsErased,
    CollectionWrapperUnavailable,
    NumpyUntyped,
    LocalArgumentsErased,
    CallableSignatureErased,
    IpAddressWidened,
    ConstructorSelf,
    SetterUnit,
    LiteralUnionAmbiguous,
    LiteralUnionLimit,
    LiteralUnionUnsupported,
}

impl Reason {
    /// Stable machine-readable code; Debug spelling and prose are not machine interfaces.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::ExplicitAny => "explicit_any",
            Self::MissingAnnotation => "missing_annotation",
            Self::UnreadableAnnotation => "unreadable_annotation",
            Self::UninspectedAnnotation => "uninspected_annotation",
            Self::UntrustedAnnotation => "untrusted_annotation",
            Self::InvalidAnnotation => "invalid_annotation",
            Self::MissingTypeInformation => "missing_type_information",
            Self::DynamicAnnotation => "dynamic_annotation",
            Self::UnresolvedReference => "unresolved_reference",
            Self::KnownTypeUnavailable => "known_type_unavailable",
            Self::TypeVariable => "type_variable",
            Self::NonRuntimeProtocol => "non_runtime_protocol",
            Self::UnsupportedUnion => "unsupported_union",
            Self::NoneDynamic => "none_dynamic",
            Self::UnsupportedBuiltin => "unsupported_builtin",
            Self::AsyncHandle => "async_handle",
            Self::DictionaryUnhashableKey => "dictionary_unhashable_key",
            Self::DictionaryDynamicValue => "dictionary_dynamic_value",
            Self::SetElementErased => "set_element_erased",
            Self::FrozenSetElementErased => "frozen_set_element_erased",
            Self::TupleElementsErased => "tuple_elements_erased",
            Self::CollectionWrapperUnavailable => "collection_wrapper_unavailable",
            Self::NumpyUntyped => "numpy_untyped",
            Self::LocalArgumentsErased => "local_arguments_erased",
            Self::CallableSignatureErased => "callable_signature_erased",
            Self::IpAddressWidened => "ip_address_widened",
            Self::ConstructorSelf => "constructor_self",
            Self::SetterUnit => "setter_unit",
            Self::LiteralUnionAmbiguous => "literal_union_ambiguous",
            Self::LiteralUnionLimit => "literal_union_limit",
            Self::LiteralUnionUnsupported => "literal_union_unsupported",
        }
    }

    /// Whether this code describes erased, widened or unavailable type information.
    pub const fn is_fallback(self) -> bool {
        !matches!(
            self,
            Self::Mapped | Self::ExplicitAny | Self::ConstructorSelf | Self::SetterUnit
        )
    }
}

/// Source of an explicit generated Rust export edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum ExportKind {
    Import,
    Prelude,
}

/// One emitted `pub use` edge in final absolute Rust paths.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Export {
    origin: String,
    target: String,
    kind: ExportKind,
}

impl Export {
    /// Actual Rust item/module being exported.
    pub fn origin(&self) -> &str {
        &self.origin
    }
    /// Final allocated Rust alias path.
    pub fn target(&self) -> &str {
        &self.target
    }
    /// Whether this edge comes from import or prelude emission.
    pub const fn kind(&self) -> ExportKind {
        self.kind
    }
}

/// Ordered compile-time feature projection; no Python access or ambient environment reads.
pub(crate) fn effective_features() -> Vec<&'static str> {
    [
        ("numpy", cfg!(feature = "numpy")),
        ("num-complex", cfg!(feature = "num-complex")),
        ("limited-api", cfg!(Py_LIMITED_API)),
        ("pypy", cfg!(PyPy)),
        ("graalpy", cfg!(GraalPy)),
        ("free-threaded", cfg!(Py_GIL_DISABLED)),
        // PyO3 0.30 requires Python 3.9 and no longer emits `Py_3_8`; every supported
        // interpreter satisfies this historical feature, which manifests still record.
        ("python>=3.8", true),
        ("python>=3.9", cfg!(Py_3_9)),
        ("python>=3.10", cfg!(Py_3_10)),
        ("python>=3.11", cfg!(Py_3_11)),
        ("python>=3.12", cfg!(Py_3_12)),
        ("python>=3.13", cfg!(Py_3_13)),
        ("python>=3.14", cfg!(Py_3_14)),
    ]
    .into_iter()
    .filter_map(|(name, enabled)| enabled.then_some(name))
    .collect()
}
