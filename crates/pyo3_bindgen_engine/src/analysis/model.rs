//! Public immutable data model for observed generation analysis.

/// Canonical Rust and its ordinary report, with explanations of the selected mappings.
#[derive(Debug, Clone)]
pub struct AnalyzedArtifact {
    pub(super) generated: crate::GeneratedArtifact,
    pub(super) analysis: GenerationAnalysis,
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
    #[must_use]
    pub const fn generated(&self) -> &crate::GeneratedArtifact {
        &self.generated
    }

    /// Explanations derived once from the selected candidate.
    #[must_use]
    pub const fn analysis(&self) -> &GenerationAnalysis {
        &self.analysis
    }

    /// Take ownership of both results without regenerating or reformatting Rust.
    #[must_use]
    pub fn into_parts(self) -> (crate::GeneratedArtifact, GenerationAnalysis) {
        (self.generated, self.analysis)
    }
}

/// Immutable, deterministically ordered explanations for one observed operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationAnalysis {
    pub(super) operation_id: String,
    pub(super) selected_model: &'static str,
    pub(super) effective_features: Vec<&'static str>,
    pub(super) positions: Vec<TypePosition>,
    pub(super) exports: Vec<Export>,
    pub(super) overloads: Option<Vec<AnalyzedOverloadGroup>>,
    pub(super) enum_mappings: Option<Vec<AnalyzedEnumMapping>>,
    pub(super) model_nodes: usize,
}

impl GenerationAnalysis {
    /// The same correlation ID as the ordinary report and generation traces.
    #[must_use]
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    /// `single`, `flat` or `deduplicated`, as selected by existing emission.
    #[must_use]
    pub const fn selected_model(&self) -> &'static str {
        self.selected_model
    }
    /// Enabled compilation flags relevant to acquisition and generated mappings.
    #[must_use]
    pub fn effective_features(&self) -> &[&'static str] {
        &self.effective_features
    }
    /// Positions in source-symbol, member-kind and position-kind order.
    #[must_use]
    pub fn positions(&self) -> &[TypePosition] {
        &self.positions
    }
    /// Finite explicit emitted import/prelude edges; module aliases are not expanded.
    #[must_use]
    pub fn exports(&self) -> &[Export] {
        &self.exports
    }
    /// Correlated overload declarations when the overload family was enabled.
    #[must_use]
    pub fn overloads(&self) -> Option<&[AnalyzedOverloadGroup]> {
        self.overloads.as_deref()
    }
    /// Flag/open enum mappings retained by the enabled enum-value families.
    #[must_use]
    pub fn enum_mappings(&self) -> Option<&[AnalyzedEnumMapping]> {
        self.enum_mappings.as_deref()
    }
    /// Derived graph nodes checked independently against `GenerationBudget::max_model_nodes`.
    #[must_use]
    pub const fn model_nodes(&self) -> usize {
        self.model_nodes
    }
}

/// Kind of source member, separate from its spelling and emitted Rust scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum SymbolKind {
    /// A function exposed at module scope.
    Function,
    /// A callable exposed as a class method.
    Method,
    /// A source callable classified as a closure.
    Closure,
    /// A property accessor exposed as a getter or setter.
    Property,
    /// A source type declaration emitted as a Rust type alias.
    TypeAlias,
}

/// Semantic slot of a source member. Original ordinals include removed receivers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum PositionKind {
    /// A declared callable parameter; `ordinal` is its zero-based original signature index.
    Parameter {
        /// Stores the zero-based index in the original callable signature.
        ordinal: usize,
    },
    /// A finalized Rust parameter with no source slot; `ordinal` is its zero-based finalized index.
    SyntheticParameter {
        /// Stores the zero-based index in the finalized Rust parameter list.
        ordinal: usize,
    },
    /// The immediate result of a callable.
    Return,
    /// The value produced by reading a property.
    Getter,
    /// The value supplied when writing a property.
    Setter,
    /// The setter's structural result, rather than its input value.
    SetterResult,
    /// Successful value returned inside an emitted async Task helper.
    AwaitedReturn,
    /// A source type declaration represented by a Rust type alias.
    TypeAlias,
}

/// Stable source identity; display names and Rust locations are deliberately separate.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PositionIdentity {
    pub(super) symbol: String,
    pub(super) symbol_kind: SymbolKind,
    pub(super) kind: PositionKind,
    pub(super) signature_ordinal: Option<usize>,
}

impl PositionIdentity {
    /// Observed declaring source member, shared by aliases and inherited locations.
    #[must_use]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Source member category.
    #[must_use]
    pub const fn symbol_kind(&self) -> SymbolKind {
        self.symbol_kind
    }
    /// Original source slot or generated structural result.
    #[must_use]
    pub const fn kind(&self) -> &PositionKind {
        &self.kind
    }
    /// One-based source overload ordinal; absent for ordinary callable positions.
    #[must_use]
    pub const fn signature_ordinal(&self) -> Option<usize> {
        self.signature_ordinal
    }
}

/// One source callable and its retained correlated overload signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadGroup {
    pub(super) symbol: String,
    pub(super) symbol_kind: SymbolKind,
    pub(super) signatures: Vec<AnalyzedOverloadSignature>,
}

impl AnalyzedOverloadGroup {
    /// Canonical Python callable identity.
    #[must_use]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Source callable category.
    #[must_use]
    pub const fn symbol_kind(&self) -> SymbolKind {
        self.symbol_kind
    }
    /// Retained signatures in source order.
    #[must_use]
    pub fn signatures(&self) -> &[AnalyzedOverloadSignature] {
        &self.signatures
    }
}

/// One correlated overload declaration and its actually emitted Rust locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadSignature {
    pub(super) ordinal: usize,
    pub(super) parameters: Vec<AnalyzedOverloadParameter>,
    pub(super) return_annotation: Option<String>,
    pub(super) rust_locations: Vec<AnalyzedOverloadLocation>,
}

impl AnalyzedOverloadSignature {
    /// One-based source signature ordinal.
    #[must_use]
    pub const fn ordinal(&self) -> usize {
        self.ordinal
    }
    /// Ordered source parameter declarations.
    #[must_use]
    pub fn parameters(&self) -> &[AnalyzedOverloadParameter] {
        &self.parameters
    }
    /// Declared return spelling; absent annotations remain `None`.
    #[must_use]
    pub fn return_annotation(&self) -> Option<&str> {
        self.return_annotation.as_deref()
    }
    /// Distinct final Rust declaration locations.
    #[must_use]
    pub fn rust_locations(&self) -> &[AnalyzedOverloadLocation] {
        &self.rust_locations
    }
}

/// Source declaration for one overload parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalyzedOverloadParameter {
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) annotation: Option<String>,
    pub(super) has_default: bool,
}

impl AnalyzedOverloadParameter {
    /// Source parameter name, before Rust identifier allocation.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Source parameter category, such as `positional_only` or `var_keyword`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        self.kind
    }
    /// Captured source annotation spelling; absent when no spelling was retained.
    #[must_use]
    pub fn annotation(&self) -> Option<&str> {
        self.annotation.as_deref()
    }
    /// Whether the source declaration supplied a default value.
    #[must_use]
    pub const fn has_default(&self) -> bool {
        self.has_default
    }
}

/// Final Rust binding location associated with an overload signature or enum mapping.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AnalyzedOverloadLocation {
    pub(super) bound_symbol: String,
    pub(super) rust_module: String,
    pub(super) scope: RustScope,
    pub(super) member: String,
}

/// Enum family whose value semantics were requested for generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum AnalyzedEnumFamily {
    /// A flag enum whose values represent combinations of bits.
    FlagBits,
    /// Integer values that remain open to values outside the declared members.
    OpenInteger,
    /// String values that remain open to values outside the declared members.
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
    /// The requested value family was represented by its selected Rust mapping.
    Mapped,
    /// Generation used a less specific representation for the selected declaration.
    Fallback,
    /// No Rust location was emitted for this enum value mapping.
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
    /// The requested family was represented without a fallback.
    Mapped,
    /// Live enum metadata was absent.
    MetadataAbsent,
    /// Enum metadata could not be read or exceeded its inspection limit.
    MetadataUnavailable,
    /// The observed enum shape or policy did not permit the requested mapping.
    UnsupportedPolicy,
    /// Observed values could not be represented by the requested Rust mapping.
    UnsupportedValue,
    /// Configuration disabled this enum-value mapping.
    ConfigurationDisabled,
    /// An enum that could not be mirrored was emitted through a class wrapper.
    ClassFallback,
    /// A plain mirror enum was selected instead of the requested flag/open mapping.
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
    pub(super) symbol: String,
    pub(super) family: AnalyzedEnumFamily,
    pub(super) outcome: AnalyzedEnumOutcome,
    pub(super) reason: AnalyzedEnumReason,
    pub(super) rust_locations: Vec<AnalyzedOverloadLocation>,
}

impl AnalyzedEnumMapping {
    /// Canonical Python enum definition path.
    #[must_use]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
    /// Requested enum value family recorded for this declaration.
    #[must_use]
    pub const fn family(&self) -> AnalyzedEnumFamily {
        self.family
    }
    /// Whether generation mapped the family, used a fallback, or omitted it.
    #[must_use]
    pub const fn outcome(&self) -> AnalyzedEnumOutcome {
        self.outcome
    }
    /// Recorded cause of the selected enum mapping outcome.
    #[must_use]
    pub const fn reason(&self) -> AnalyzedEnumReason {
        self.reason
    }
    /// Final selected Rust wrapper, constants and alias identifiers.
    #[must_use]
    pub fn rust_locations(&self) -> &[AnalyzedOverloadLocation] {
        &self.rust_locations
    }
}

impl AnalyzedOverloadLocation {
    /// Source lookup path used by the generated binding at this location.
    #[must_use]
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }
    /// Generated Rust module path, relative to the generated root.
    #[must_use]
    pub fn rust_module(&self) -> &str {
        &self.rust_module
    }
    /// Scope containing the emitted declaration or implementation.
    #[must_use]
    pub const fn scope(&self) -> &RustScope {
        &self.scope
    }
    /// Final allocated Rust member identifier.
    #[must_use]
    pub fn member(&self) -> &str {
        &self.member
    }
}

/// One canonical source position, potentially emitted in several Rust contexts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypePosition {
    pub(super) identity: PositionIdentity,
    pub(super) mappings: Vec<PositionMapping>,
}

impl TypePosition {
    /// Canonical source key, independent of generated Rust names.
    #[must_use]
    pub const fn identity(&self) -> &PositionIdentity {
        &self.identity
    }
    /// Actual contextual mappings; no discarded candidate contributes to this list.
    #[must_use]
    pub fn mappings(&self) -> &[PositionMapping] {
        &self.mappings
    }
    /// Whether an actually emitted direction has any fallback reason.
    ///
    /// Nested reasons and multiple locations still describe one position. This predicate
    /// is descriptive, not a rejection policy or a discovery-completeness judgment.
    #[must_use]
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
    /// Use the owned type form, as for results and other value positions.
    Owned,
    /// Use the parameter type form, which may borrow from the caller.
    Parameter,
}

/// Type tokens and observed provenance in one actual Rust module/scope context.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PositionMapping {
    pub(super) bound_symbol: String,
    pub(super) declaring_member: Option<String>,
    pub(super) rust_module: String,
    pub(super) python_parameter: Option<String>,
    pub(super) owned_type: String,
    pub(super) parameter_type: String,
    pub(super) emitted_type: String,
    pub(super) direction: Direction,
    pub(super) annotation: AnnotationInfo,
    pub(super) effective_annotation: AnnotationInfo,
    pub(super) annotation_source: Option<String>,
    pub(super) origin: TypeOrigin,
    pub(super) components: Vec<TypeComponent>,
    pub(super) enum_references: Vec<EnumReference>,
    pub(super) locations: Vec<RustLocation>,
}

impl PositionMapping {
    /// Python member path bound in this generated context, before canonical ownership.
    #[must_use]
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }

    /// Proven declaring member when owner acquisition or the IR declaration supplies it.
    /// `None` means unavailable; canonical grouping then conservatively retains the
    /// acquired bound source member rather than inferring equivalence.
    #[must_use]
    pub fn declaring_member(&self) -> Option<&str> {
        self.declaring_member.as_deref()
    }
    /// Actual sanitized Rust module path, relative to the generated root.
    #[must_use]
    pub fn rust_module(&self) -> &str {
        &self.rust_module
    }
    /// Original Python parameter spelling when this is a callable parameter.
    #[must_use]
    pub fn python_parameter(&self) -> Option<&str> {
        self.python_parameter.as_deref()
    }
    /// Exact retained owned type tokens (without the `PyResult` shell).
    #[must_use]
    pub fn owned_type(&self) -> &str {
        &self.owned_type
    }
    /// Exact retained parameter type tokens.
    #[must_use]
    pub fn parameter_type(&self) -> &str {
        &self.parameter_type
    }
    /// Actual selected type tokens at the locations below.
    #[must_use]
    pub fn emitted_type(&self) -> &str {
        &self.emitted_type
    }
    /// Direction actually emitted at this position.
    #[must_use]
    pub const fn direction(&self) -> Direction {
        self.direction
    }
    /// Direct input status, retained even when a property uses another observation.
    #[must_use]
    pub const fn annotation(&self) -> &AnnotationInfo {
        &self.annotation
    }
    /// Observation used by acquisition to select the lowered type.
    #[must_use]
    pub const fn effective_annotation(&self) -> &AnnotationInfo {
        &self.effective_annotation
    }
    /// Source member of that effective observation, when known.
    #[must_use]
    pub fn annotation_source(&self) -> Option<&str> {
        self.annotation_source.as_deref()
    }
    /// How acquisition obtained the effective type.
    #[must_use]
    pub const fn origin(&self) -> TypeOrigin {
        self.origin
    }
    /// Root and retained nested lowering decisions, in depth-first order.
    #[must_use]
    pub fn components(&self) -> &[TypeComponent] {
        &self.components
    }
    /// Canonical enum owners reached through actual source lookup aliases.
    #[must_use]
    pub fn enum_references(&self) -> &[EnumReference] {
        &self.enum_references
    }
    /// Actual emitted declarations, implementations or forwarders.
    #[must_use]
    pub fn locations(&self) -> &[RustLocation] {
        &self.locations
    }
}

/// Canonical target of one enum type reference in an annotation tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EnumReference {
    pub(super) path: Vec<usize>,
    pub(super) bound_symbol: String,
    pub(super) symbol: String,
}

impl EnumReference {
    /// Component path in the retained lowering tree; empty for a root enum reference.
    #[must_use]
    pub fn path(&self) -> &[usize] {
        &self.path
    }
    /// Actual source lookup address used by the selected resolver.
    #[must_use]
    pub fn bound_symbol(&self) -> &str {
        &self.bound_symbol
    }
    /// Canonical enum definition path.
    #[must_use]
    pub fn symbol(&self) -> &str {
        &self.symbol
    }
}

/// What acquisition actually observed, without formatting arbitrary Python objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationStatus {
    /// No annotation was declared for the observed slot.
    Absent,
    /// The existing parser inferred a type from a runtime value.
    Inferred,
    /// The declaration was text-form; its spelling may be unavailable.
    Text,
    /// The declared annotation value was Python `None`.
    NoneValue,
    /// The declaration held a runtime object instead of captured text.
    RuntimeObject,
    /// Reading the annotation failed.
    Unreadable,
    /// Annotation inspection was deliberately skipped.
    Uninspected,
}

/// Result of the existing parser, distinct from the eventual Rust mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationOutcome {
    /// The existing parser produced a type-model value.
    Parsed,
    /// The source spelling was not recognized by the existing parser.
    Unmapped,
    /// Parsing the captured annotation failed.
    ParseFailed,
    /// The annotation source was not trusted for resolution.
    UntrustedSource,
    /// The annotation was intentionally left outside parsing/lowering.
    NotLowered,
}

/// Why there was deliberately no annotation inspection for this slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum UninspectedReason {
    /// Variadic parameter metadata was not inspected.
    Variadic,
    /// The immediate async handle was observed; its awaited result is tracked separately.
    AsyncResult,
    /// An async setter's annotation was not inspected.
    AsyncSetter,
    /// No property accessor existed for the slot.
    NoAccessor,
    /// The finalized parameter has no corresponding source parameter.
    SyntheticParameter,
    /// The slot belongs to a type alias rather than an annotation-bearing value.
    TypeAlias,
    /// The slot is a structural result supplied by generation.
    Structural,
}

/// Whole-annotation parser branch flags. These do not identify individual components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AnnotationCause {
    /// The annotation explicitly names `Any`.
    ExplicitAny,
    /// The parser followed a mapping-annotation branch.
    Mapping,
    /// The parser followed a sequence-annotation branch.
    Sequence,
    /// The parser followed an iterable-annotation branch.
    Iterable,
    /// The parser followed an iterator-annotation branch.
    Iterator,
    /// The parser followed a callable-annotation branch.
    Callable,
    /// The parser encountered a name disallowed by its annotation rules.
    ForbiddenName,
}

impl AnnotationCause {
    /// Stable machine-readable name of the observed parser branch.
    #[must_use]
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
    pub(super) status: AnnotationStatus,
    pub(super) spelling: Option<String>,
    pub(super) outcome: Option<AnnotationOutcome>,
    pub(super) uninspected_reason: Option<UninspectedReason>,
    pub(super) causes: Vec<AnnotationCause>,
}

impl AnnotationInfo {
    /// Distinguishes absent, inferred, declared, unreadable and deliberately skipped data.
    #[must_use]
    pub const fn status(&self) -> AnnotationStatus {
        self.status
    }
    /// Text already captured by acquisition; runtime objects may have no spelling.
    #[must_use]
    pub fn spelling(&self) -> Option<&str> {
        self.spelling.as_deref()
    }
    /// Existing parse outcome, only for a declared input.
    #[must_use]
    pub const fn outcome(&self) -> Option<AnnotationOutcome> {
        self.outcome
    }
    /// Reason for deliberately omitted metadata inspection.
    #[must_use]
    pub const fn uninspected_reason(&self) -> Option<UninspectedReason> {
        self.uninspected_reason
    }
    /// Sorted bounded parser flags for this entire annotation.
    #[must_use]
    pub fn causes(&self) -> &[AnnotationCause] {
        &self.causes
    }
}

/// Origin of the type chosen during acquisition; not a second resolver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum TypeOrigin {
    /// The selected type came from a declared annotation.
    Annotation,
    /// The selected type came from a class-level field declaration.
    ClassDeclaration,
    /// The selected type came from the runtime value used for inference.
    RuntimeValue,
    /// A setter's effective type came from observing its getter.
    Getter,
    /// Acquisition did not establish a more specific source for the type.
    Unknown,
    /// The selected type is the immediate Python async handle.
    AsyncHandle,
    /// Generation supplied a structural type in place of an annotation mapping.
    Structural,
}

/// Actual Rust scope containing an emitted signature or type alias.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RustScope {
    /// A declaration emitted directly in a Rust module.
    Module,
    /// Identifies an inherent declaration on a class, optionally forwarding a trait member.
    Inherent {
        /// Class receiving the inherent declaration or forwarder.
        class: String,
        /// Trait-provided member forwarded by this inherent method, when present.
        delegate: Option<String>,
    },
    /// Identifies the generated trait containing the declaration.
    Trait {
        /// Generated trait containing the declaration.
        name: String,
    },
    /// Identifies a generated trait implementation for a class.
    TraitImplementation {
        /// Class receiving the implementation.
        class: String,
        /// Generated trait implemented for `class`.
        trait_name: String,
    },
    /// A type alias declaration in the containing Rust module.
    TypeAlias,
}

/// One final Rust location, relative to its mapping's Rust module.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RustLocation {
    pub(super) scope: RustScope,
    pub(super) member: String,
    pub(super) parameter: Option<String>,
}

impl RustLocation {
    /// Declaration/implementation scope, retaining actual forwarder delegates.
    #[must_use]
    pub const fn scope(&self) -> &RustScope {
        &self.scope
    }
    /// Final allocated function or alias identifier, including raw-identifier escaping.
    #[must_use]
    pub fn member(&self) -> &str {
        &self.member
    }
    /// Final parameter identifier; absent for results and aliases.
    #[must_use]
    pub fn parameter(&self) -> Option<&str> {
        self.parameter.as_deref()
    }
}

/// A retained component of the selected lowering tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TypeComponent {
    pub(super) path: Vec<usize>,
    pub(super) owned_reasons: Vec<Reason>,
    pub(super) parameter_reasons: Vec<Reason>,
}

impl TypeComponent {
    /// Zero-based child indices; empty for the root. Erased children have no components.
    #[must_use]
    pub fn path(&self) -> &[usize] {
        &self.path
    }
    /// Reasons when the entire position uses its owned mapping.
    #[must_use]
    pub fn owned_reasons(&self) -> &[Reason] {
        &self.owned_reasons
    }
    /// Reasons when the entire position uses its parameter mapping.
    /// Nested container elements use their owned mapping in either direction.
    #[must_use]
    pub fn parameter_reasons(&self) -> &[Reason] {
        &self.parameter_reasons
    }
    /// Reasons for a selected direction.
    #[must_use]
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
    /// The selected mapping supplied a Rust type without a reported fallback.
    Mapped,
    /// The input explicitly requested dynamic `Any` behavior.
    ExplicitAny,
    /// A root annotation was absent.
    MissingAnnotation,
    /// Annotation access failed during acquisition.
    UnreadableAnnotation,
    /// Inspection or lowering was deliberately skipped.
    UninspectedAnnotation,
    /// The annotation came from a namespace that was not trusted for resolution.
    UntrustedAnnotation,
    /// The captured annotation could not be parsed.
    InvalidAnnotation,
    /// The parser produced no more specific type information.
    MissingTypeInformation,
    /// The selected type is dynamic without an explicit `Any` annotation.
    DynamicAnnotation,
    /// A referenced source type was not found in the available declarations.
    UnresolvedReference,
    /// A known nominal declaration could not be emitted as an available Rust type.
    KnownTypeUnavailable,
    /// A type variable was represented by an untyped alias.
    TypeVariable,
    /// A non-runtime protocol was represented by an untyped alias.
    NonRuntimeProtocol,
    /// A union shape had no supported concrete lowering.
    UnsupportedUnion,
    /// `None` had no more specific declared type to map.
    NoneDynamic,
    /// A recognized Python builtin had no supported concrete mapping.
    UnsupportedBuiltin,
    /// The selected mapping retains an async handle rather than its awaited value.
    AsyncHandle,
    /// A dictionary mapping could not type its key because it was unhashable.
    DictionaryUnhashableKey,
    /// A dictionary mapping could not type its values.
    DictionaryDynamicValue,
    /// Set elements were erased by the selected handle mapping.
    SetElementErased,
    /// Frozen-set elements were erased by the selected handle mapping.
    FrozenSetElementErased,
    /// Tuple elements were erased by the selected handle mapping.
    TupleElementsErased,
    /// A collection could not use its typed wrapper mapping.
    CollectionWrapperUnavailable,
    /// The selected `NumPy` array mapping does not represent its dtype.
    NumpyUntyped,
    /// Type arguments on a local generic reference were erased.
    LocalArgumentsErased,
    /// A callable mapping omitted its parameter and return signature.
    CallableSignatureErased,
    /// An owned IP-address mapping widened the address family.
    IpAddressWidened,
    /// A constructor result is the generated class's structural `Self` type.
    ConstructorSelf,
    /// A property setter has the structural unit result.
    SetterUnit,
    /// Literal-union branches overlap, so the branches cannot be distinguished.
    LiteralUnionAmbiguous,
    /// Literal-union mapping exceeded a representation bound.
    LiteralUnionLimit,
    /// Literal-union syntax or a literal value had no supported representation.
    LiteralUnionUnsupported,
}

impl Reason {
    /// Stable machine-readable code; Debug spelling and prose are not machine interfaces.
    #[must_use]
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
    #[must_use]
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
    /// An explicit re-export of an imported item or module.
    Import,
    /// An item exposed through generated prelude emission.
    Prelude,
}

/// One emitted `pub use` edge in final absolute Rust paths.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Export {
    pub(super) origin: String,
    pub(super) target: String,
    pub(super) kind: ExportKind,
}

impl Export {
    /// Actual Rust item/module being exported.
    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }
    /// Final allocated Rust alias path.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }
    /// Whether this edge comes from import or prelude emission.
    #[must_use]
    pub const fn kind(&self) -> ExportKind {
        self.kind
    }
}
