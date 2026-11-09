//! Acquisition observations retained independently of the legacy generation model.
//!
//! Parsed values describe acquisition, not a second type resolver. An operation-local
//! strong Python reference may pin a live type solely to compare identity across separately
//! acquired roots; it is cleared after graph reconciliation and never reread for metadata.
//! Neither it nor its comparison result enters imported-module serialization, model equality,
//! or adaptive byte selection.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Clone)]
struct LiveTypeIdentity(Arc<pyo3::Py<pyo3::types::PyAny>>);

impl std::fmt::Debug for LiveTypeIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LiveTypeIdentity")
    }
}

impl PartialEq for LiveTypeIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ptr() == other.0.as_ptr()
    }
}

impl Eq for LiveTypeIdentity {}

impl PartialOrd for LiveTypeIdentity {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LiveTypeIdentity {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.0.as_ptr() as usize).cmp(&(other.0.as_ptr() as usize))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) enum CallableKind {
    Function,
    Method,
    Closure,
}

impl CallableKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Closure => "closure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) struct CallableKey {
    pub(crate) path: String,
    pub(crate) kind: CallableKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum AnnotationForm {
    Text,
    NoneValue,
    RuntimeObject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum AnnotationOutcome {
    /// Parsed into the legacy type model; Rust emission may still select a fallback.
    Parsed,
    Unmapped,
    ParseFailed,
    UntrustedSource,
    NotLowered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum UninspectedReason {
    Variadic,
    AsyncResult,
    AsyncSetter,
    NoAccessor,
}

/// Branches which the legacy parser collapses into the same dynamic type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum ParseCause {
    ExplicitAny,
    Mapping,
    Sequence,
    Iterable,
    Iterator,
    Callable,
    ForbiddenName,
}

/// Bounded annotation-level facts, never component counts or a second type model.
/// Keeping a bit per branch adds no allocation or Python metadata access.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ParseFacts(u8);

impl ParseFacts {
    pub(crate) fn record(&mut self, cause: ParseCause) {
        self.0 |= 1 << cause as u8;
    }

    pub(crate) fn contains(self, cause: ParseCause) -> bool {
        self.0 & (1 << cause as u8) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) enum AnnotationObservation {
    Absent,
    /// The existing parser used the value's runtime type, not a declaration.
    Inferred,
    Declared {
        form: AnnotationForm,
        /// Only text already available without calling arbitrary Python formatting.
        spelling: Option<String>,
        /// Canonical static `NumPy` spelling retained only for observed lowering.
        #[serde(skip)]
        typed_numpy_spelling: Option<String>,
        /// Canonical literal/union spelling retained only for observed lowering.
        #[serde(skip)]
        literal_union_spelling: Option<String>,
        /// Static reason retained when exact runtime metadata identifies a family
        /// candidate whose value cannot be rendered as safe annotation text.
        #[serde(skip)]
        literal_union_fallback: Option<crate::typing::literal_union::FallbackReason>,
        outcome: AnnotationOutcome,
        parse_facts: ParseFacts,
    },
    Unreadable,
    Uninspected(UninspectedReason),
}

/// Callable surface whose immediate result is a Python coroutine handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) enum AsyncRole {
    Callable,
    Getter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PropertyAccessor {
    Getter,
    Setter,
}

/// Annotation-scope fact retained from trusted live signature inspection.
///
/// Missing facts are represented by the surrounding `Option`; `Unproven` means
/// inspection found a signature but could not authorize its globals as a namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum RetainedAnnotationScope {
    #[default]
    Unproven,
    Module(crate::planning::Path),
}

impl RetainedAnnotationScope {
    pub(crate) fn module(&self) -> Option<&crate::planning::Path> {
        match self {
            Self::Unproven => None,
            Self::Module(path) => Some(path),
        }
    }

    pub(crate) fn module_or_builtins(&self) -> crate::planning::Path {
        self.module()
            .cloned()
            .unwrap_or_else(|| crate::planning::Path::from_py("builtins"))
    }
}

impl From<Option<crate::planning::Path>> for RetainedAnnotationScope {
    fn from(scope: Option<crate::planning::Path>) -> Self {
        scope.map_or(Self::Unproven, Self::Module)
    }
}

/// Opt-in facts for one recognized async callable. Kept out of legacy model identity.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct AsyncCallableFact {
    pub(crate) source_path: String,
    pub(crate) source_module: String,
    pub(crate) role: AsyncRole,
    pub(crate) awaited_type: crate::typing::Type,
    pub(crate) observation: AnnotationObservation,
    /// Portable text already obtained safely during annotation inspection.
    pub(crate) source_spelling: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ParameterObservation {
    pub(crate) python_name: String,
    pub(crate) kind: crate::syntax::function::ParameterKind,
    pub(crate) has_default: bool,
    pub(crate) annotation: AnnotationObservation,
}

/// Association for one finalized parameter, in actual generated argument order.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ParameterBinding {
    /// Original signature ordinal. Synthetic wildcard replacements have no original slot.
    pub(crate) original: Option<usize>,
    pub(crate) python_name: String,
    /// Finalized spelling before emission adds its parameter prefix.
    pub(crate) rust_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CallableObservations {
    /// Keep the acquired owner even when a recovered import changes the bound name.
    pub(crate) source_member: String,
    pub(crate) signature_readable: bool,
    pub(crate) parameters: Vec<ParameterObservation>,
    pub(crate) return_annotation: AnnotationObservation,
    pub(crate) bindings: Vec<ParameterBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverloadCallableFact {
    method_kind: Option<crate::schema::MethodKindIr>,
    observations: CallableObservations,
}

/// One source-ordered overload signature included only in the opted-in operation identity.
#[derive(Debug, serde::Serialize)]
pub(crate) struct OverloadIdentityFact<'a> {
    path: &'a str,
    kind: CallableKind,
    ordinal: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    method_kind: Option<crate::schema::MethodKindIr>,
    observations: &'a CallableObservations,
}

/// Origin of the type chosen during acquisition. Actual Rust lowering happens later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum PropertyTypeOrigin {
    Annotation,
    ClassDeclaration,
    RuntimeValue,
    Getter,
    Unknown,
    AsyncHandle,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct PropertyObservations {
    pub(crate) source_member: String,
    /// Direct accessor/IR input. Fallback origins do not erase absence or read failure.
    pub(crate) getter: AnnotationObservation,
    pub(crate) setter: AnnotationObservation,
    pub(crate) getter_origin: PropertyTypeOrigin,
    pub(crate) setter_origin: PropertyTypeOrigin,
    pub(crate) has_getter: bool,
    pub(crate) has_setter: bool,
}

impl PropertyObservations {
    pub(crate) fn new(source_member: String) -> Self {
        Self {
            source_member,
            getter: AnnotationObservation::Uninspected(UninspectedReason::NoAccessor),
            setter: AnnotationObservation::Uninspected(UninspectedReason::NoAccessor),
            getter_origin: PropertyTypeOrigin::Unknown,
            setter_origin: PropertyTypeOrigin::Unknown,
            has_getter: false,
            has_setter: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ClassFieldObservation {
    /// Declaration owner resolved by acquisition, which can differ from the inspected subclass.
    pub(crate) source_member: String,
    pub(crate) annotation: AnnotationObservation,
    pub(crate) is_instance_field: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum ClassAnnotationIssue {
    HierarchyUnavailable,
    OwnerDictionaryUnavailable,
    /// The legacy lookup failed; it did not distinguish absence from an unreadable value.
    DeclarationsUnavailable,
    DeferredAnnotationsUnreadable,
    MappingUnreadable,
    EntryUnreadable,
    NameInvalid,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ClassAnnotationFailure {
    pub(crate) owner: String,
    pub(crate) issue: ClassAnnotationIssue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub(crate) enum TypeDeclarationKind {
    /// A class or enum was observed; this does not promise an emitted nominal wrapper.
    Nominal,
    TypeVariable,
    /// Existing live classification selected the untyped alias for a non-runtime protocol.
    NonRuntimeProtocol,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct TypeDeclaration {
    pub(crate) source_member: String,
    pub(crate) kind: TypeDeclarationKind,
}

/// Extra capture observations never enter ordinary generation identity or wire output.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CaptureFacts {
    pub(crate) observations: BTreeMap<CaptureKey, CaptureObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CaptureKey {
    pub(crate) path: String,
    pub(crate) member: CaptureMember,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CaptureMember {
    Definition,
    Callable,
    Getter,
    Setter,
}

/// Record only bounded ownership shape, never an arbitrary Python spelling.
#[derive(Clone, Copy)]
pub(crate) enum DefinitionOwner {
    ClassDefinition,
    ClassMember,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaptureObservation {
    pub(crate) ownership: QualifiedOwnership,
    pub(crate) overloads: Option<OverloadObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QualifiedOwnership {
    FitsBinding,
    Nested,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverloadObservation {
    Empty,
    Present,
    /// The interpreter has no snapshotted public overload inspection API.
    Unavailable,
    /// The API exists, but inspection failed or did not return its documented list.
    Unreadable,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct AnnotationFacts {
    capture_ownership: bool,
    #[serde(skip)]
    capture: Option<CaptureFacts>,
    #[serde(skip)]
    selection: Option<crate::selection::acquisition::LiveSelectionFacts>,
    /// Canonical class paths observed on distinct live Python type objects. These
    /// operation-local facts prevent another acquired root from resolving a hidden
    /// object to an emitted class that only shares its path.
    #[serde(skip)]
    ambiguous_live_paths: BTreeSet<crate::planning::Path>,
    /// Per-observed-class identity contributions. Recovery transfers only the retained
    /// class contribution, so discarded child siblings cannot poison the graph-wide
    /// collision set. Strong references never enter the model or serialized facts.
    #[serde(skip)]
    live_class_identities: BTreeMap<
        crate::planning::Path,
        BTreeMap<crate::planning::Path, BTreeSet<LiveTypeIdentity>>,
    >,
    /// Incremental union across observer contributions; only recovery removals rebuild it.
    #[serde(skip)]
    live_identity_index: BTreeMap<crate::planning::Path, BTreeSet<LiveTypeIdentity>>,
    member_owners: BTreeMap<String, String>,
    #[serde(serialize_with = "serialize_callables")]
    callables: BTreeMap<CallableKey, CallableObservations>,
    properties: BTreeMap<String, PropertyObservations>,
    #[serde(skip)]
    ir_properties: BTreeMap<String, PropertyObservations>,
    #[serde(skip)]
    ir_callables: BTreeMap<CallableKey, CallableObservations>,
    /// Per-signature annotations kept outside the legacy callable map and model identity.
    #[serde(skip)]
    overload_callables: BTreeMap<(CallableKey, usize), OverloadCallableFact>,
    #[serde(skip)]
    overload_emission_groups: Vec<crate::overload::OverloadEmissionGroup>,
    #[serde(skip)]
    selection_overload_groups: Vec<crate::overload::ResolvedOverloadGroup>,
    #[serde(skip)]
    pub(crate) retain_ir_selection: bool,
    /// Whether live parsing may retain exact static `NumPy` generic arguments.
    #[serde(skip)]
    typed_numpy_normalization: bool,
    /// Whether live parsing may retain bounded literal/union facts.
    #[serde(skip)]
    literal_union_normalization: bool,
    /// Whether live callable parsing may inspect public typing overload registrations.
    #[serde(skip)]
    overload_normalization: bool,
    /// Opt-in async facts never enter the serialized legacy model.
    #[serde(skip)]
    async_callables: BTreeMap<(String, AsyncRole), AsyncCallableFact>,
    /// Trusted signature globals used for live annotation lowering. Observation only.
    #[serde(skip)]
    callable_annotation_scopes: BTreeMap<String, RetainedAnnotationScope>,
    #[serde(skip)]
    callable_annotation_owners: BTreeMap<String, Option<crate::planning::Path>>,
    /// Getter and setter signatures can come from different declaring modules.
    #[serde(skip)]
    property_annotation_scopes: BTreeMap<(String, PropertyAccessor), RetainedAnnotationScope>,
    #[serde(skip)]
    property_annotation_owners: BTreeMap<(String, PropertyAccessor), Option<crate::planning::Path>>,
    #[serde(skip)]
    async_normalization: bool,
    /// Whether async dependency edges use canonical identities for imported enums.
    #[serde(skip)]
    enum_alias_identity: bool,
    /// Whether live acquisition may retain nested class definitions.
    #[serde(skip)]
    nested_classes_enabled: bool,
    class_fields: BTreeMap<String, ClassFieldObservation>,
    /// Actual `__module__` observed on the MRO class that declared each field.
    /// Canonical class paths flatten module and qualified-name components, so this
    /// sidecar cannot be reconstructed reliably from `ClassFieldObservation`.
    #[serde(skip)]
    class_field_modules: BTreeMap<String, RetainedAnnotationScope>,
    class_failures: BTreeMap<String, Vec<ClassAnnotationFailure>>,
    type_declarations: BTreeMap<String, TypeDeclaration>,
}

/// Opt-in operation-identity projection for normalized `NumPy` annotation metadata.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) struct TypedNumpyIdentityFact {
    path: String,
    slot: String,
    spelling: String,
}

/// Opt-in operation-identity projection for retained literal/union spellings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) struct LiteralUnionIdentityFact {
    path: String,
    slot: String,
    spelling: String,
}

// JSON object keys cannot hold CallableKey. Stream sorted pairs without an extra
// allocation; this projection is used only by opt-in operation identity.
fn serialize_callables<S: serde::Serializer>(
    values: &BTreeMap<CallableKey, CallableObservations>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(values.iter())
}

impl AnnotationFacts {
    pub(crate) fn set_async_normalization(&mut self, enabled: bool) {
        self.async_normalization = enabled;
    }

    pub(crate) fn async_normalization(&self) -> bool {
        self.async_normalization
    }

    pub(crate) fn set_enum_alias_identity(&mut self, enabled: bool) {
        self.enum_alias_identity = enabled;
    }

    pub(crate) fn enum_alias_identity(&self) -> bool {
        self.enum_alias_identity
    }

    pub(crate) fn record_async_callable(&mut self, fact: AsyncCallableFact) {
        self.async_callables
            .insert((fact.source_path.clone(), fact.role), fact);
    }

    pub(crate) fn async_callables(&self) -> &BTreeMap<(String, AsyncRole), AsyncCallableFact> {
        &self.async_callables
    }

    pub(crate) fn get_async_callable(
        &self,
        path: &str,
        role: AsyncRole,
    ) -> Option<&AsyncCallableFact> {
        self.async_callables.get(&(path.to_owned(), role))
    }

    pub(crate) fn remove_async_callable(&mut self, path: &str, role: AsyncRole) {
        self.async_callables.remove(&(path.to_owned(), role));
    }

    pub(crate) fn async_identity_facts(&self) -> Vec<&AsyncCallableFact> {
        self.async_callables.values().collect()
    }

    pub(crate) fn declared_spelling(observation: &AnnotationObservation) -> Option<&str> {
        match observation {
            AnnotationObservation::Declared { spelling, .. } => spelling.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn overload_source_spelling(
        annotation: &crate::typing::Type,
        observation: &AnnotationObservation,
    ) -> Option<String> {
        match observation {
            AnnotationObservation::Absent => Some(String::new()),
            AnnotationObservation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            } => Some("None".to_owned()),
            AnnotationObservation::Declared {
                form: AnnotationForm::RuntimeObject,
                ..
            } => match annotation {
                crate::typing::Type::PyBool => Some("builtins.bool".to_owned()),
                crate::typing::Type::PyByteArray => Some("builtins.bytearray".to_owned()),
                crate::typing::Type::PyBytes => Some("builtins.bytes".to_owned()),
                crate::typing::Type::PyFloat => Some("builtins.float".to_owned()),
                crate::typing::Type::PyInt => Some("builtins.int".to_owned()),
                crate::typing::Type::PyString => Some("builtins.str".to_owned()),
                _ => None,
            },
            AnnotationObservation::Declared {
                form: AnnotationForm::Text,
                spelling: Some(spelling),
                ..
            } => Some(spelling.clone()),
            AnnotationObservation::Declared { .. }
            | AnnotationObservation::Inferred
            | AnnotationObservation::Unreadable
            | AnnotationObservation::Uninspected(_) => None,
        }
    }

    pub(crate) fn async_source_spelling(observation: &AnnotationObservation) -> Option<String> {
        match observation {
            AnnotationObservation::Declared {
                form: AnnotationForm::NoneValue,
                ..
            } => Some("None".to_owned()),
            AnnotationObservation::Declared {
                spelling: Some(spelling),
                ..
            } => Some(spelling.clone()),
            AnnotationObservation::Declared { .. }
            | AnnotationObservation::Absent
            | AnnotationObservation::Inferred
            | AnnotationObservation::Unreadable
            | AnnotationObservation::Uninspected(_) => None,
        }
    }

    pub(crate) fn literal_union_identity_facts(&self) -> Vec<LiteralUnionIdentityFact> {
        fn push(
            facts: &mut Vec<LiteralUnionIdentityFact>,
            path: &str,
            slot: String,
            observation: &AnnotationObservation,
        ) {
            let spelling = AnnotationFacts::literal_union_spelling(observation);
            let fallback = AnnotationFacts::literal_union_fallback(observation);
            let identity = spelling
                .and_then(|spelling| {
                    let plan = crate::typing::literal_union::parse_static(spelling).ok()?;
                    plan.uses_helper().then(|| {
                        format!(
                            "{};optional={};fallback={}",
                            plan.canonical_key(),
                            plan.is_optional(),
                            fallback.map_or("none", |reason| reason.analysis_code()),
                        )
                    })
                })
                .or_else(|| fallback.map(|reason| format!("fallback:{}", reason.analysis_code())));
            if let Some(spelling) = identity {
                facts.push(LiteralUnionIdentityFact {
                    path: path.to_owned(),
                    slot,
                    spelling,
                });
            }
        }

        let mut facts = Vec::new();
        let callables = self.callables.iter().chain(&self.ir_callables);
        for (key, callable) in callables {
            let kind = key.kind.as_str();
            for (index, parameter) in callable.parameters.iter().enumerate() {
                push(
                    &mut facts,
                    &key.path,
                    format!("callable:{kind}:parameter:{index}"),
                    &parameter.annotation,
                );
            }
            push(
                &mut facts,
                &key.path,
                format!("callable:{kind}:return"),
                &callable.return_annotation,
            );
        }
        for ((key, ordinal), callable) in &self.overload_callables {
            let kind = key.kind.as_str();
            for (index, parameter) in callable.observations.parameters.iter().enumerate() {
                push(
                    &mut facts,
                    &key.path,
                    format!("overload:{kind}:signature:{ordinal}:parameter:{index}"),
                    &parameter.annotation,
                );
            }
            push(
                &mut facts,
                &key.path,
                format!("overload:{kind}:signature:{ordinal}:return"),
                &callable.observations.return_annotation,
            );
        }
        let properties = self.properties.iter().chain(&self.ir_properties);
        for (path, property) in properties {
            push(
                &mut facts,
                path,
                "property:getter".to_owned(),
                &property.getter,
            );
            push(
                &mut facts,
                path,
                "property:setter".to_owned(),
                &property.setter,
            );
        }
        for (path, field) in &self.class_fields {
            push(
                &mut facts,
                path,
                "class-field".to_owned(),
                &field.annotation,
            );
        }
        facts.sort();
        facts.dedup();
        facts
    }

    pub(crate) fn typed_numpy_identity_facts(&self) -> Vec<TypedNumpyIdentityFact> {
        fn push(
            facts: &mut Vec<TypedNumpyIdentityFact>,
            path: &str,
            slot: String,
            observation: &AnnotationObservation,
        ) {
            if let Some(spelling) = AnnotationFacts::typed_numpy_spelling(observation) {
                facts.push(TypedNumpyIdentityFact {
                    path: path.to_owned(),
                    slot,
                    spelling: spelling.to_owned(),
                });
            }
        }

        let mut facts = Vec::new();
        let callables = self.callables.iter().chain(&self.ir_callables);
        for (key, callable) in callables {
            let kind = key.kind.as_str();
            for (index, parameter) in callable.parameters.iter().enumerate() {
                push(
                    &mut facts,
                    &key.path,
                    format!("callable:{kind}:parameter:{index}"),
                    &parameter.annotation,
                );
            }
            push(
                &mut facts,
                &key.path,
                format!("callable:{kind}:return"),
                &callable.return_annotation,
            );
        }
        for ((key, ordinal), callable) in &self.overload_callables {
            let kind = key.kind.as_str();
            for (index, parameter) in callable.observations.parameters.iter().enumerate() {
                push(
                    &mut facts,
                    &key.path,
                    format!("overload:{kind}:signature:{ordinal}:parameter:{index}"),
                    &parameter.annotation,
                );
            }
            push(
                &mut facts,
                &key.path,
                format!("overload:{kind}:signature:{ordinal}:return"),
                &callable.observations.return_annotation,
            );
        }
        let properties = self.properties.iter().chain(&self.ir_properties);
        for (path, property) in properties {
            push(
                &mut facts,
                path,
                "property:getter".to_owned(),
                &property.getter,
            );
            push(
                &mut facts,
                path,
                "property:setter".to_owned(),
                &property.setter,
            );
        }
        for (path, field) in &self.class_fields {
            push(
                &mut facts,
                path,
                "class_field".to_owned(),
                &field.annotation,
            );
        }
        facts.sort_unstable();
        facts.dedup();
        facts
    }

    pub(crate) fn set_typed_numpy_normalization(&mut self, enabled: bool) {
        self.typed_numpy_normalization = enabled;
    }

    pub(crate) fn set_literal_union_normalization(&mut self, enabled: bool) {
        self.literal_union_normalization = enabled;
    }

    pub(crate) fn set_overload_normalization(&mut self, enabled: bool) {
        self.overload_normalization = enabled;
    }

    pub(crate) fn typed_numpy_normalization(&self) -> bool {
        self.typed_numpy_normalization
    }

    pub(crate) fn literal_union_normalization(&self) -> bool {
        self.literal_union_normalization
    }

    pub(crate) fn overload_normalization(&self) -> bool {
        self.overload_normalization
    }

    pub(crate) fn typed_numpy_spelling(observation: &AnnotationObservation) -> Option<&str> {
        match observation {
            AnnotationObservation::Declared {
                typed_numpy_spelling: Some(spelling),
                ..
            } => Some(spelling),
            _ => None,
        }
    }

    pub(crate) fn literal_union_spelling(observation: &AnnotationObservation) -> Option<&str> {
        match observation {
            AnnotationObservation::Declared {
                literal_union_spelling: Some(spelling),
                ..
            } => Some(spelling),
            _ => None,
        }
    }

    pub(crate) fn literal_union_fallback(
        observation: &AnnotationObservation,
    ) -> Option<crate::typing::literal_union::FallbackReason> {
        match observation {
            AnnotationObservation::Declared {
                literal_union_fallback,
                ..
            } => *literal_union_fallback,
            _ => None,
        }
    }

    /// Whether this retained observation is a successfully parsed declaration.
    /// Inferred runtime values and absent external-IR strings are deliberately excluded.
    pub(crate) fn is_parsed_declaration(observation: &AnnotationObservation) -> bool {
        matches!(
            observation,
            AnnotationObservation::Declared {
                outcome: AnnotationOutcome::Parsed,
                ..
            }
        )
    }

    /// Runtime annotation value `None` is an explicit declaration even though the
    /// legacy parser intentionally models it as `Type::Unknown` with Unmapped outcome.
    pub(crate) fn is_none_value_declaration(observation: &AnnotationObservation) -> bool {
        matches!(
            observation,
            AnnotationObservation::Declared {
                form: AnnotationForm::NoneValue,
                outcome: AnnotationOutcome::Unmapped | AnnotationOutcome::Parsed,
                ..
            }
        )
    }

    pub(crate) fn property_annotation_is_declared(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> bool {
        let Some(observed) = self.get_selected_property(path) else {
            return false;
        };
        let (origin, direct) = if accessor == PropertyAccessor::Setter {
            let direct = if observed.setter_origin == PropertyTypeOrigin::Getter {
                &observed.getter
            } else {
                &observed.setter
            };
            (observed.setter_origin, direct)
        } else {
            (observed.getter_origin, &observed.getter)
        };
        match origin {
            PropertyTypeOrigin::Annotation | PropertyTypeOrigin::Getter => {
                Self::is_parsed_declaration(direct) || Self::is_none_value_declaration(direct)
            }
            PropertyTypeOrigin::ClassDeclaration => {
                self.get_class_field(path).is_some_and(|field| {
                    Self::is_parsed_declaration(&field.annotation)
                        || Self::is_none_value_declaration(&field.annotation)
                })
            }
            PropertyTypeOrigin::RuntimeValue
            | PropertyTypeOrigin::Unknown
            | PropertyTypeOrigin::AsyncHandle => false,
        }
    }

    pub(crate) fn typed_numpy_property_spelling(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<&str> {
        let property = self.get_selected_property(path)?;
        let (origin, observation) = if accessor == PropertyAccessor::Setter {
            if property.setter_origin == PropertyTypeOrigin::Getter {
                (property.getter_origin, &property.getter)
            } else {
                (property.setter_origin, &property.setter)
            }
        } else {
            (property.getter_origin, &property.getter)
        };
        match origin {
            PropertyTypeOrigin::Annotation | PropertyTypeOrigin::Getter => {
                Self::typed_numpy_spelling(observation)
            }
            PropertyTypeOrigin::ClassDeclaration => self
                .get_class_field(path)
                .and_then(|field| Self::typed_numpy_spelling(&field.annotation)),
            PropertyTypeOrigin::RuntimeValue
            | PropertyTypeOrigin::Unknown
            | PropertyTypeOrigin::AsyncHandle => None,
        }
    }

    fn literal_union_property_observation(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<&AnnotationObservation> {
        let property = self.get_selected_property(path)?;
        let (origin, observation) = if accessor == PropertyAccessor::Setter
            && property.setter_origin != PropertyTypeOrigin::Getter
        {
            (property.setter_origin, &property.setter)
        } else {
            (property.getter_origin, &property.getter)
        };
        match origin {
            PropertyTypeOrigin::Annotation | PropertyTypeOrigin::Getter => Some(observation),
            PropertyTypeOrigin::ClassDeclaration => {
                self.get_class_field(path).map(|field| &field.annotation)
            }
            PropertyTypeOrigin::RuntimeValue
            | PropertyTypeOrigin::Unknown
            | PropertyTypeOrigin::AsyncHandle => None,
        }
    }

    pub(crate) fn literal_union_property_spelling(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<&str> {
        self.literal_union_property_observation(path, accessor)
            .and_then(Self::literal_union_spelling)
    }

    pub(crate) fn literal_union_property_fallback(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<crate::typing::literal_union::FallbackReason> {
        self.literal_union_property_observation(path, accessor)
            .and_then(Self::literal_union_fallback)
    }

    /// Retained observation entities, excluding string bytes and fixed enum fields.
    pub(crate) fn capture_resource_nodes(&self) -> usize {
        let mut nodes = self
            .member_owners
            .len()
            .saturating_add(self.properties.len().saturating_mul(3))
            .saturating_add(self.class_fields.len().saturating_mul(2))
            .saturating_add(self.type_declarations.len())
            .saturating_add(
                self.capture
                    .as_ref()
                    .map_or(0, |facts| facts.observations.len()),
            );
        for callable in self.callables.values() {
            nodes = nodes
                .saturating_add(2)
                .saturating_add(callable.parameters.len().saturating_mul(2))
                .saturating_add(callable.bindings.len());
        }
        for fact in self.async_callables.values() {
            let (type_nodes, _) = fact.awaited_type.resource_shape();
            // The retained record, source spelling, observation, and awaited type are
            // independent sidefacts and must all participate in capture accounting.
            nodes = nodes.saturating_add(3).saturating_add(type_nodes);
        }
        for failures in self.class_failures.values() {
            nodes = nodes.saturating_add(1).saturating_add(failures.len());
        }
        nodes
    }

    pub(crate) fn enable_capture(&mut self) {
        self.enable_ownership();
        self.capture.get_or_insert_with(CaptureFacts::default);
    }

    /// Enable the private live-selection observation path before registration.
    pub(crate) fn enable_selection(&mut self) {
        self.enable_ownership();
        self.selection
            .get_or_insert_with(crate::selection::acquisition::LiveSelectionFacts::default);
    }

    pub(crate) fn set_nested_classes_enabled(&mut self, enabled: bool) {
        self.nested_classes_enabled = enabled;
    }

    pub(crate) const fn nested_classes_enabled(&self) -> bool {
        self.nested_classes_enabled
    }

    pub(crate) fn selection(&self) -> Option<&crate::selection::acquisition::LiveSelectionFacts> {
        self.selection.as_ref()
    }

    pub(crate) fn selection_mut(
        &mut self,
    ) -> Option<&mut crate::selection::acquisition::LiveSelectionFacts> {
        self.selection.as_mut()
    }

    pub(crate) fn capture(&self) -> Option<&CaptureFacts> {
        self.capture.as_ref()
    }

    pub(crate) fn capture_mut(&mut self) -> Option<&mut CaptureFacts> {
        self.capture.as_mut()
    }

    pub(crate) fn enable_ownership(&mut self) {
        self.capture_ownership = true;
    }

    pub(crate) const fn captures_ownership(&self) -> bool {
        self.capture_ownership || self.nested_classes_enabled
    }

    pub(crate) fn new_scope(&self) -> Self {
        Self {
            capture_ownership: self.capture_ownership,
            typed_numpy_normalization: self.typed_numpy_normalization,
            literal_union_normalization: self.literal_union_normalization,
            overload_normalization: self.overload_normalization,
            async_normalization: self.async_normalization,
            enum_alias_identity: self.enum_alias_identity,
            nested_classes_enabled: self.nested_classes_enabled,
            capture: self.capture.as_ref().map(|_| CaptureFacts::default()),
            selection: self
                .selection
                .as_ref()
                .map(|_| crate::selection::acquisition::LiveSelectionFacts::default()),
            ..Self::default()
        }
    }

    pub(crate) fn record_owners(
        &mut self,
        class: &str,
        owners: &[(String, crate::planning::Path)],
    ) {
        for (name, owner) in owners {
            self.member_owners.insert(
                format!("{class}.{name}"),
                format!("{}.{name}", owner.to_py()),
            );
        }
    }

    pub(crate) fn record_live_class_identity(
        &mut self,
        observer: crate::planning::Path,
        path: crate::planning::Path,
        typ: &pyo3::Bound<'_, pyo3::types::PyAny>,
    ) {
        let identity = LiveTypeIdentity(Arc::new(typ.clone().unbind()));
        let is_new = {
            let identities = self
                .live_class_identities
                .entry(observer)
                .or_default()
                .entry(path.clone())
                .or_default();
            identities.insert(identity.clone())
        };
        if is_new {
            self.index_live_identity(path, identity);
        }
    }

    fn index_live_identity(&mut self, path: crate::planning::Path, identity: LiveTypeIdentity) {
        let identities = self.live_identity_index.entry(path.clone()).or_default();
        identities.insert(identity);
        if identities.len() > 1 {
            self.ambiguous_live_paths.insert(path);
        }
    }

    fn merge_live_class_evidence(
        &mut self,
        observer: crate::planning::Path,
        evidence: BTreeMap<crate::planning::Path, BTreeSet<LiveTypeIdentity>>,
    ) {
        for (path, identities) in evidence {
            for identity in identities {
                let is_new = {
                    let retained = self
                        .live_class_identities
                        .entry(observer.clone())
                        .or_default()
                        .entry(path.clone())
                        .or_default();
                    retained.insert(identity.clone())
                };
                if is_new {
                    self.index_live_identity(path.clone(), identity);
                }
            }
        }
    }

    fn rebuild_live_identity_index(&mut self) {
        self.ambiguous_live_paths.clear();
        self.live_identity_index.clear();
        let entries = self
            .live_class_identities
            .values()
            .flat_map(|evidence| {
                evidence.iter().flat_map(|(path, identities)| {
                    identities
                        .iter()
                        .cloned()
                        .map(|identity| (path.clone(), identity))
                })
            })
            .collect::<Vec<_>>();
        for (path, identity) in entries {
            self.index_live_identity(path, identity);
        }
    }

    fn transfer_live_class_evidence(&mut self, source: &mut Self, original: &str, target: &str) {
        if let Some(evidence) = source
            .live_class_identities
            .remove(&crate::planning::Path::from_py(original))
        {
            self.merge_live_class_evidence(crate::planning::Path::from_py(target), evidence);
            source.rebuild_live_identity_index();
        }
    }

    pub(crate) fn ambiguous_live_paths(&self) -> &BTreeSet<crate::planning::Path> {
        &self.ambiguous_live_paths
    }

    pub(crate) fn clear_live_class_identities(&mut self) {
        self.live_class_identities.clear();
        self.live_identity_index.clear();
    }

    pub(crate) fn sanitize_ambiguous_live_sidecars(&mut self) {
        let ambiguous = &self.ambiguous_live_paths;
        self.member_owners.retain(|_, owner| {
            let Some((owner_class, _)) = owner.rsplit_once('.') else {
                return true;
            };
            !ambiguous.contains(&crate::planning::Path::from_py(owner_class))
        });
        for owner in self.callable_annotation_owners.values_mut() {
            if owner.as_ref().is_some_and(|path| ambiguous.contains(path)) {
                *owner = None;
            }
        }
        for owner in self.property_annotation_owners.values_mut() {
            if owner.as_ref().is_some_and(|path| ambiguous.contains(path)) {
                *owner = None;
            }
        }
        if let Some(selection) = self.selection.as_mut() {
            let mut incomplete = Vec::new();
            for (class, hierarchy) in &mut selection.hierarchies {
                let mut affected = ambiguous.contains(class);
                hierarchy.direct_bases.retain(|path| {
                    if ambiguous.contains(path) {
                        affected = true;
                        false
                    } else {
                        true
                    }
                });
                hierarchy.mro.retain(|path| {
                    if ambiguous.contains(path) {
                        affected = true;
                        false
                    } else {
                        true
                    }
                });
                hierarchy.owners.retain(|_, path| {
                    if ambiguous.contains(path) {
                        affected = true;
                        false
                    } else {
                        true
                    }
                });
                if affected {
                    incomplete.push(class.clone());
                }
            }
            for class in incomplete {
                selection.mark_hierarchy_incomplete(class);
            }
        }
    }

    pub(crate) fn member_owner(&self, path: &str) -> Option<&str> {
        self.member_owners.get(path).map(String::as_str)
    }

    pub(crate) fn record_callable_annotation_scope(
        &mut self,
        path: String,
        scope: Option<crate::planning::Path>,
        owner: Option<crate::planning::Path>,
    ) {
        self.callable_annotation_scopes
            .insert(path.clone(), scope.into());
        self.callable_annotation_owners.insert(path, owner);
    }

    pub(crate) fn callable_annotation_scope(&self, path: &str) -> Option<&RetainedAnnotationScope> {
        self.callable_annotation_scopes.get(path)
    }

    pub(crate) fn callable_annotation_owner(&self, path: &str) -> Option<&crate::planning::Path> {
        self.callable_annotation_owners
            .get(path)
            .and_then(Option::as_ref)
    }

    pub(crate) fn record_property_annotation_scope(
        &mut self,
        path: String,
        accessor: PropertyAccessor,
        scope: Option<crate::planning::Path>,
        owner: Option<crate::planning::Path>,
    ) {
        let key = (path, accessor);
        self.property_annotation_scopes
            .insert(key.clone(), scope.into());
        self.property_annotation_owners.insert(key, owner);
    }

    pub(crate) fn property_annotation_scope(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<&RetainedAnnotationScope> {
        self.property_annotation_scopes
            .get(&(path.to_owned(), accessor))
    }

    pub(crate) fn property_annotation_owner(
        &self,
        path: &str,
        accessor: PropertyAccessor,
    ) -> Option<&crate::planning::Path> {
        self.property_annotation_owners
            .get(&(path.to_owned(), accessor))
            .and_then(Option::as_ref)
    }

    pub(crate) fn get_callable(
        &self,
        path: &str,
        kind: CallableKind,
    ) -> Option<&CallableObservations> {
        self.callables.get(&CallableKey {
            path: path.to_owned(),
            kind,
        })
    }

    pub(crate) fn get_property(&self, path: &str) -> Option<&PropertyObservations> {
        self.properties.get(path)
    }

    pub(crate) fn get_selected_callable(
        &self,
        path: &str,
        kind: CallableKind,
    ) -> Option<&CallableObservations> {
        self.ir_callables
            .get(&CallableKey {
                path: path.to_owned(),
                kind,
            })
            .or_else(|| self.get_callable(path, kind))
    }

    pub(crate) fn record_overload_callable(
        &mut self,
        path: &str,
        kind: CallableKind,
        ordinal: usize,
        method_kind: Option<crate::schema::MethodKindIr>,
        observations: CallableObservations,
    ) {
        self.overload_callables.insert(
            (
                CallableKey {
                    path: path.to_owned(),
                    kind,
                },
                ordinal,
            ),
            OverloadCallableFact {
                method_kind,
                observations,
            },
        );
    }

    pub(crate) fn record_overload_emission_group(
        &mut self,
        group: crate::overload::OverloadEmissionGroup,
    ) {
        self.overload_emission_groups.push(group);
    }

    pub(crate) fn record_selection_overload_group(
        &mut self,
        group: crate::overload::ResolvedOverloadGroup,
    ) {
        self.selection_overload_groups.push(group);
    }

    pub(crate) fn overload_emission_groups(&self) -> &[crate::overload::OverloadEmissionGroup] {
        &self.overload_emission_groups
    }

    pub(crate) fn selection_overload_groups(&self) -> &[crate::overload::ResolvedOverloadGroup] {
        &self.selection_overload_groups
    }

    pub(crate) fn discard_overload_family_facts(&mut self) {
        self.overload_callables.clear();
        self.overload_emission_groups.clear();
        self.selection_overload_groups.clear();
    }

    pub(crate) fn merge_overload_family_facts(&mut self, source: &Self) {
        self.overload_callables.extend(
            source
                .overload_callables
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        self.overload_emission_groups
            .extend(source.overload_emission_groups.iter().cloned());
        self.selection_overload_groups
            .extend(source.selection_overload_groups.iter().cloned());
    }

    pub(crate) fn get_selected_overload_callable(
        &self,
        path: &str,
        kind: CallableKind,
        ordinal: usize,
    ) -> Option<&CallableObservations> {
        self.overload_callables
            .get(&(
                CallableKey {
                    path: path.to_owned(),
                    kind,
                },
                ordinal,
            ))
            .map(|fact| &fact.observations)
    }

    pub(crate) fn overload_identity_facts(&self) -> Vec<OverloadIdentityFact<'_>> {
        self.overload_callables
            .iter()
            .map(|((key, ordinal), fact)| OverloadIdentityFact {
                path: &key.path,
                kind: key.kind,
                ordinal: *ordinal,
                method_kind: fact.method_kind,
                observations: &fact.observations,
            })
            .collect()
    }

    pub(crate) fn qualify_ir_callable(
        &mut self,
        original: &str,
        qualified: String,
        kind: CallableKind,
    ) {
        if let Some(mut observation) = self.get_callable(original, kind).cloned() {
            observation.source_member.clone_from(&qualified);
            self.ir_callables.insert(
                CallableKey {
                    path: qualified,
                    kind,
                },
                observation,
            );
        }
    }

    pub(crate) fn get_emitted_callable(
        &self,
        member: &crate::syntax::common::function_definition::EmittedSignature,
        kind: CallableKind,
    ) -> Option<&CallableObservations> {
        let bound = member.bound_member.to_py();
        if let Some(ordinal) = member.signature.signature_ordinal {
            let declared = if self.retain_ir_selection {
                member.declaring_class.as_ref().map_or_else(
                    || bound.clone(),
                    |owner| {
                        format!(
                            "{}.{}",
                            owner.to_py(),
                            member.signature.member.name().as_py()
                        )
                    },
                )
            } else {
                bound
            };
            return self.get_selected_overload_callable(&declared, kind, ordinal);
        }
        if self.retain_ir_selection {
            let declared = member.declaring_class.as_ref().map_or_else(
                || bound.clone(),
                |owner| {
                    format!(
                        "{}.{}",
                        owner.to_py(),
                        member.signature.member.name().as_py()
                    )
                },
            );
            return self.get_selected_callable(&declared, kind);
        }
        self.get_callable(&bound, kind)
    }

    pub(crate) fn get_selected_property(&self, path: &str) -> Option<&PropertyObservations> {
        self.ir_properties
            .get(path)
            .or_else(|| self.get_property(path))
    }

    pub(crate) fn get_emitted_property(
        &self,
        member: &crate::syntax::common::function_definition::EmittedSignature,
    ) -> Option<&PropertyObservations> {
        let bound = member.bound_member.to_py();
        if self.retain_ir_selection {
            let declared = member.declaring_class.as_ref().map_or_else(
                || bound.clone(),
                |owner| {
                    format!(
                        "{}.{}",
                        owner.to_py(),
                        member.signature.member.name().as_py()
                    )
                },
            );
            return self.get_selected_property(&declared);
        }
        self.get_property(&bound)
    }

    pub(crate) fn insert_ir_property(
        &mut self,
        path: String,
        mut observation: PropertyObservations,
    ) {
        observation.source_member.clone_from(&path);
        self.ir_properties.insert(path, observation);
    }

    pub(crate) fn get_class_field(&self, path: &str) -> Option<&ClassFieldObservation> {
        self.class_fields.get(path)
    }

    pub(crate) fn get_type_declaration(&self, path: &str) -> Option<&TypeDeclaration> {
        self.type_declarations.get(path)
    }

    pub(crate) fn verified_nested_annotation_owner(
        &self,
        path: &crate::planning::Path,
    ) -> Option<crate::planning::Path> {
        (self.nested_classes_enabled
            && self
                .type_declarations
                .get(&path.to_py())
                .is_some_and(|declaration| declaration.kind == TypeDeclarationKind::Nominal))
        .then(|| path.clone())
    }

    pub(crate) fn callable_count(&self) -> usize {
        self.callables.len()
    }

    pub(crate) fn insert(&mut self, key: CallableKey, observations: CallableObservations) {
        self.callables.insert(key, observations);
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.capture_ownership |= other.capture_ownership;
        self.nested_classes_enabled |= other.nested_classes_enabled;
        if let Some(other) = other.capture {
            let capture = self.capture.get_or_insert_with(CaptureFacts::default);
            capture.observations.extend(other.observations);
        }
        if let Some(other) = other.selection {
            self.selection
                .get_or_insert_with(crate::selection::acquisition::LiveSelectionFacts::default)
                .extend(other);
        }
        for (observer, evidence) in other.live_class_identities {
            self.merge_live_class_evidence(observer, evidence);
        }
        self.member_owners.extend(other.member_owners);
        self.callables.extend(other.callables);
        self.properties.extend(other.properties);
        self.ir_properties.extend(other.ir_properties);
        self.ir_callables.extend(other.ir_callables);
        self.class_fields.extend(other.class_fields);
        self.class_field_modules.extend(other.class_field_modules);
        self.class_failures.extend(other.class_failures);
        self.type_declarations.extend(other.type_declarations);
        self.overload_callables.extend(other.overload_callables);
        self.async_callables.extend(other.async_callables);
        self.callable_annotation_scopes
            .extend(other.callable_annotation_scopes);
        self.callable_annotation_owners
            .extend(other.callable_annotation_owners);
        self.property_annotation_scopes
            .extend(other.property_annotation_scopes);
        self.property_annotation_owners
            .extend(other.property_annotation_owners);
        self.async_normalization |= other.async_normalization;
        self.enum_alias_identity |= other.enum_alias_identity;
        self.overload_emission_groups
            .extend(other.overload_emission_groups);
        self.selection_overload_groups
            .extend(other.selection_overload_groups);
    }

    pub(crate) fn declare_type(&mut self, path: String, kind: TypeDeclarationKind) {
        self.type_declarations.insert(
            path.clone(),
            TypeDeclaration {
                source_member: path,
                kind,
            },
        );
    }

    pub(crate) fn insert_property(&mut self, path: String, observation: PropertyObservations) {
        self.properties.insert(path, observation);
    }

    pub(crate) fn insert_class_field(&mut self, path: String, observation: ClassFieldObservation) {
        self.class_fields.insert(path, observation);
    }

    pub(crate) fn record_class_field_module(
        &mut self,
        path: String,
        module: Option<crate::planning::Path>,
    ) {
        self.class_field_modules.insert(path, module.into());
    }

    pub(crate) fn class_field_module(&self, path: &str) -> Option<&RetainedAnnotationScope> {
        self.class_field_modules.get(path)
    }

    pub(crate) fn class_annotation_failure(
        &mut self,
        class: String,
        owner: String,
        issue: ClassAnnotationIssue,
    ) {
        let failure = ClassAnnotationFailure { owner, issue };
        let failures = self.class_failures.entry(class).or_default();
        if issue != ClassAnnotationIssue::HierarchyUnavailable || !failures.contains(&failure) {
            failures.push(failure);
        }
    }

    pub(crate) fn recover_property(&mut self, source: &mut Self, original: &str, target: &str) {
        if let Some(observations) = source.properties.remove(original) {
            self.properties.insert(target.to_owned(), observations);
            for accessor in [PropertyAccessor::Getter, PropertyAccessor::Setter] {
                if let Some(scope) = source
                    .property_annotation_scopes
                    .remove(&(original.to_owned(), accessor))
                {
                    self.property_annotation_scopes
                        .insert((target.to_owned(), accessor), scope);
                }
                if let Some(owner) = source
                    .property_annotation_owners
                    .remove(&(original.to_owned(), accessor))
                {
                    self.property_annotation_owners
                        .insert((target.to_owned(), accessor), owner);
                }
            }
            self.recover_async_member(source, original, target, false);
            self.recover_capture(source, original, target, false);
            self.recover_selection(source, original, target, false);
        }
    }

    pub(crate) fn recover_type_declaration(
        &mut self,
        source: &mut Self,
        original: &str,
        target: &str,
    ) {
        if let Some(declaration) = source.type_declarations.remove(original) {
            self.transfer_live_class_evidence(source, original, target);
            self.type_declarations
                .insert(target.to_owned(), declaration);
            self.recover_capture(source, original, target, false);
            self.recover_selection(source, original, target, false);
        }
    }

    /// Recovery changes the bound class name without rewriting legacy member paths.
    /// Key its observations by the new owner while retaining each acquired source path.
    pub(crate) fn recover_class(&mut self, source: &mut Self, original: &str, target: &str) {
        fn transfer<T>(
            source: &mut BTreeMap<String, T>,
            destination: &mut BTreeMap<String, T>,
            original: &str,
            prefix: &str,
            target: &str,
        ) {
            let paths = source
                .keys()
                .filter(|path| *path == original || path.starts_with(prefix))
                .cloned()
                .collect::<Vec<_>>();
            for path in paths {
                if let Some(value) = source.remove(&path) {
                    destination.insert(format!("{target}{}", &path[original.len()..]), value);
                }
            }
        }
        self.transfer_live_class_evidence(source, original, target);
        let prefix = format!("{original}.");
        let callables = source
            .callables
            .keys()
            .filter(|key| key.path.starts_with(&prefix))
            .cloned()
            .collect::<Vec<_>>();
        for key in callables {
            if let Some(observations) = source.callables.remove(&key) {
                let path = format!("{target}{}", &key.path[original.len()..]);
                let target_key = CallableKey {
                    path,
                    kind: key.kind,
                };
                self.callables.insert(target_key, observations);
            }
        }
        transfer(
            &mut source.properties,
            &mut self.properties,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.member_owners,
            &mut self.member_owners,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.class_fields,
            &mut self.class_fields,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.class_field_modules,
            &mut self.class_field_modules,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.class_failures,
            &mut self.class_failures,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.type_declarations,
            &mut self.type_declarations,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.callable_annotation_scopes,
            &mut self.callable_annotation_scopes,
            original,
            &prefix,
            target,
        );
        transfer(
            &mut source.callable_annotation_owners,
            &mut self.callable_annotation_owners,
            original,
            &prefix,
            target,
        );
        let property_scope_keys = source
            .property_annotation_scopes
            .keys()
            .filter(|(path, _)| path == original || path.starts_with(&prefix))
            .cloned()
            .collect::<Vec<_>>();
        for (path, accessor) in property_scope_keys {
            if let Some(scope) = source
                .property_annotation_scopes
                .remove(&(path.clone(), accessor))
            {
                self.property_annotation_scopes.insert(
                    (format!("{target}{}", &path[original.len()..]), accessor),
                    scope,
                );
            }
            if let Some(owner) = source
                .property_annotation_owners
                .remove(&(path.clone(), accessor))
            {
                self.property_annotation_owners.insert(
                    (format!("{target}{}", &path[original.len()..]), accessor),
                    owner,
                );
            }
        }
        self.recover_capture(source, original, target, true);
        self.recover_selection(source, original, target, true);
        self.recover_async_member(source, original, target, true);
    }

    pub(crate) fn recover_callable(&mut self, source: &mut Self, original: &str, target: &str) {
        for kind in [
            CallableKind::Function,
            CallableKind::Method,
            CallableKind::Closure,
        ] {
            let original = CallableKey {
                path: original.to_owned(),
                kind,
            };
            if let Some(observations) = source.callables.remove(&original) {
                let target_key = CallableKey {
                    path: target.to_owned(),
                    kind,
                };
                self.recover_capture(source, &original.path, &target_key.path, false);
                self.recover_selection(source, &original.path, &target_key.path, false);
                self.callables.insert(target_key, observations);
            }
        }
        if let Some(scope) = source.callable_annotation_scopes.remove(original) {
            self.callable_annotation_scopes
                .insert(target.to_owned(), scope);
        }
        if let Some(owner) = source.callable_annotation_owners.remove(original) {
            self.callable_annotation_owners
                .insert(target.to_owned(), owner);
        }
        self.recover_async_member(source, original, target, false);
    }

    fn recover_async_member(
        &mut self,
        source: &mut Self,
        original: &str,
        target: &str,
        descendants: bool,
    ) {
        let prefix = format!("{original}.");
        let keys = source
            .async_callables
            .keys()
            .filter(|(path, _)| path == original || (descendants && path.starts_with(&prefix)))
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            if let Some(fact) = source.async_callables.remove(&key) {
                let recovered = format!("{target}{}", &fact.source_path[original.len()..]);
                self.async_callables.insert((recovered, fact.role), fact);
            }
        }
    }

    fn recover_capture(
        &mut self,
        source: &mut Self,
        original: &str,
        target: &str,
        descendants: bool,
    ) {
        if let Some(source) = source.capture_mut() {
            let capture = self.capture.get_or_insert_with(CaptureFacts::default);
            let prefix = format!("{original}.");
            let keys = source
                .observations
                .keys()
                .filter(|key| {
                    key.path == original || (descendants && key.path.starts_with(&prefix))
                })
                .cloned()
                .collect::<Vec<_>>();
            for key in keys {
                if let Some(observation) = source.observations.remove(&key) {
                    capture.observations.insert(
                        CaptureKey {
                            path: format!("{target}{}", &key.path[original.len()..]),
                            member: key.member,
                        },
                        observation,
                    );
                }
            }
        }
    }

    fn recover_selection(
        &mut self,
        source: &mut Self,
        original: &str,
        target: &str,
        descendants: bool,
    ) {
        let Some(source_selection) = source.selection.as_mut() else {
            return;
        };
        let selection = self
            .selection
            .get_or_insert_with(crate::selection::acquisition::LiveSelectionFacts::default);
        selection.recover(
            source_selection,
            &crate::planning::Path::from_py(original),
            &crate::planning::Path::from_py(target),
            descendants,
        );
    }

    #[cfg(test)]
    pub(crate) fn callable(&self, path: &str, kind: CallableKind) -> &CallableObservations {
        &self.callables[&CallableKey {
            path: path.to_owned(),
            kind,
        }]
    }

    #[cfg(test)]
    pub(crate) fn property(&self, path: &str) -> &PropertyObservations {
        &self.properties[path]
    }

    #[cfg(test)]
    pub(crate) fn class_field(&self, path: &str) -> &ClassFieldObservation {
        &self.class_fields[path]
    }

    pub(crate) fn class_failures(&self, path: &str) -> &[ClassAnnotationFailure] {
        self.class_failures.get(path).map_or(&[], Vec::as_slice)
    }

    #[cfg(test)]
    pub(crate) fn type_declaration(&self, path: &str) -> &TypeDeclaration {
        &self.type_declarations[path]
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::planning::Path;
    use crate::selection::acquisition::BlockedKind;

    fn declared(form: AnnotationForm, spelling: Option<&str>) -> AnnotationObservation {
        AnnotationObservation::Declared {
            form,
            spelling: spelling.map(str::to_owned),
            typed_numpy_spelling: None,
            literal_union_spelling: None,
            literal_union_fallback: None,
            outcome: AnnotationOutcome::Parsed,
            parse_facts: ParseFacts::default(),
        }
    }

    #[test]
    fn overload_source_spelling_maps_each_observation_form() {
        use crate::typing::Type;
        let spell = AnnotationFacts::overload_source_spelling;
        assert_eq!(
            spell(&Type::PyInt, &AnnotationObservation::Absent),
            Some(String::new())
        );
        assert_eq!(
            spell(&Type::PyInt, &declared(AnnotationForm::NoneValue, None)),
            Some("None".to_owned())
        );
        for (ty, expected) in [
            (Type::PyBool, "builtins.bool"),
            (Type::PyByteArray, "builtins.bytearray"),
            (Type::PyBytes, "builtins.bytes"),
            (Type::PyFloat, "builtins.float"),
            (Type::PyInt, "builtins.int"),
            (Type::PyString, "builtins.str"),
        ] {
            assert_eq!(
                spell(&ty, &declared(AnnotationForm::RuntimeObject, None)),
                Some(expected.to_owned()),
                "{ty:?}"
            );
        }
        assert_eq!(
            spell(
                &Type::PyList(Box::new(Type::PyInt)),
                &declared(AnnotationForm::RuntimeObject, None)
            ),
            None
        );
        assert_eq!(
            spell(
                &Type::PyInt,
                &declared(AnnotationForm::Text, Some("pkg.Alias"))
            ),
            Some("pkg.Alias".to_owned())
        );
        assert_eq!(
            spell(&Type::PyInt, &declared(AnnotationForm::Text, None)),
            None
        );
        for observation in [
            AnnotationObservation::Inferred,
            AnnotationObservation::Unreadable,
        ] {
            assert_eq!(spell(&Type::PyInt, &observation), None);
        }
    }

    #[test]
    fn overload_identity_distinguishes_class_and_static_binding() {
        let observations = CallableObservations {
            source_member: "pkg.Widget.build".to_owned(),
            signature_readable: true,
            parameters: Vec::new(),
            return_annotation: AnnotationObservation::Absent,
            bindings: Vec::new(),
        };
        let identity = |method_kind| {
            let mut facts = AnnotationFacts::default();
            facts.record_overload_callable(
                "pkg.Widget.build",
                CallableKind::Method,
                1,
                Some(method_kind),
                observations.clone(),
            );
            serde_json::to_value(facts.overload_identity_facts())
                .expect("overload identity serializes")
        };

        assert_ne!(
            identity(crate::schema::MethodKindIr::Class),
            identity(crate::schema::MethodKindIr::Static),
        );
    }

    #[test]
    fn selection_scope_commits_only_after_child_success() {
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let mut child = facts.new_scope();
        child
            .selection_mut()
            .expect("selection must be enabled in a child scope")
            .record_blocked(
                Path::from_py("pkg.child"),
                BlockedKind::Unacquired,
                crate::selection::acquisition::DescendantScope::Subtree,
            );
        assert!(
            facts
                .selection()
                .expect("selection enabled")
                .blocked
                .is_empty()
        );
        facts.extend(child);
        assert_eq!(
            facts.selection().expect("selection enabled").blocked[&Path::from_py("pkg.child")].kind,
            BlockedKind::Unacquired
        );
    }

    #[test]
    fn selection_recovery_rebinds_sidecar_with_type_declaration() {
        let mut destination = AnnotationFacts::default();
        destination.enable_selection();
        let mut source = AnnotationFacts::default();
        source.enable_selection();
        source.declare_type("pkg.source.Mode".to_owned(), TypeDeclarationKind::Nominal);
        source
            .selection_mut()
            .expect("selection must be enabled in a source scope")
            .record_enum_header(Path::from_py("pkg.source.Mode"));

        destination.recover_type_declaration(&mut source, "pkg.source.Mode", "pkg.bound.Mode");

        assert!(
            source
                .selection()
                .expect("selection enabled")
                .enum_headers
                .is_empty()
        );
        assert!(
            destination
                .selection()
                .expect("selection enabled")
                .enum_headers
                .contains(&Path::from_py("pkg.bound.Mode"))
        );
    }

    #[test]
    fn property_recovery_rebinds_each_accessor_scope_and_untrusted_state() {
        let mut destination = AnnotationFacts::default();
        let mut source = AnnotationFacts::default();
        source.insert_property(
            "pkg.sub.value".to_owned(),
            PropertyObservations::new("pkg.sub.value".to_owned()),
        );
        source.record_property_annotation_scope(
            "pkg.sub.value".to_owned(),
            PropertyAccessor::Getter,
            Some(Path::from_py("pkg.a")),
            Some(Path::from_py("pkg.Owner")),
        );
        source.record_property_annotation_scope(
            "pkg.sub.value".to_owned(),
            PropertyAccessor::Setter,
            None,
            None,
        );

        destination.recover_property(&mut source, "pkg.sub.value", "pkg.value");

        assert_eq!(
            destination.property_annotation_scope("pkg.value", PropertyAccessor::Getter),
            Some(&RetainedAnnotationScope::Module(Path::from_py("pkg.a")))
        );
        assert_eq!(
            destination.property_annotation_scope("pkg.value", PropertyAccessor::Setter),
            Some(&RetainedAnnotationScope::Unproven),
            "a recorded untrusted scope must not become an absent scope"
        );
        assert_eq!(
            destination
                .property_annotation_owners
                .get(&("pkg.value".to_owned(), PropertyAccessor::Getter)),
            Some(&Some(Path::from_py("pkg.Owner"))),
        );
        assert_eq!(
            destination
                .property_annotation_owners
                .get(&("pkg.value".to_owned(), PropertyAccessor::Setter)),
            Some(&None),
            "a recorded unproven owner must remain distinct from an absent accessor",
        );
        assert!(
            source
                .property_annotation_scope("pkg.sub.value", PropertyAccessor::Getter)
                .is_none()
        );
        assert!(
            source
                .property_annotation_scope("pkg.sub.value", PropertyAccessor::Setter)
                .is_none()
        );
    }

    #[test]
    fn class_recovery_rebinds_only_retained_field_module_facts() {
        let mut destination = AnnotationFacts::default();
        let mut source = AnnotationFacts::default();
        source.record_class_field_module(
            "pkg.shadowed.Widget.value".to_owned(),
            Some(Path::from_py("pkg")),
        );
        source.record_class_field_module(
            "pkg.shadowed.Other.value".to_owned(),
            Some(Path::from_py("pkg.shadowed")),
        );

        destination.recover_class(&mut source, "pkg.shadowed.Widget", "pkg.Widget");

        assert_eq!(
            destination
                .class_field_module("pkg.Widget.value")
                .and_then(RetainedAnnotationScope::module),
            Some(&Path::from_py("pkg")),
        );
        assert!(destination.class_field_module("pkg.Other.value").is_none());
        assert!(
            source
                .class_field_module("pkg.shadowed.Widget.value")
                .is_none()
        );
        assert!(
            source
                .class_field_module("pkg.shadowed.Other.value")
                .is_some()
        );
    }
}

#[cfg(test)]
mod live_identity_tests {
    use super::*;

    #[test]
    fn identity_pins_are_clone_safe_private_and_clearable() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AnnotationFacts>();
        pyo3::Python::initialize();

        let mut facts = pyo3::Python::attach(|py| {
            let mut facts = AnnotationFacts::default();
            let int_type = py.get_type::<pyo3::types::PyInt>();
            facts.record_live_class_identity(
                crate::planning::Path::from_py("builtins.int"),
                crate::planning::Path::from_py("builtins.int"),
                int_type.as_any(),
            );
            facts
        });

        // The strong pin is Arc-cloned, so this remains safe after detaching from Python.
        let cloned = facts.clone();
        assert_eq!(cloned.live_class_identities.len(), 1);
        let serialized = serde_json::to_value(&cloned).expect("facts should serialize");
        assert!(serialized.get("live_class_identities").is_none());
        assert!(serialized.get("ambiguous_live_paths").is_none());
        assert!(!format!("{cloned:?}").contains("0x"));

        facts.clear_live_class_identities();
        assert!(facts.live_class_identities.is_empty());
        drop(cloned);
        drop(facts);
    }

    #[test]
    fn duplicate_hierarchy_failures_are_deduplicated_without_merging_distinct_owners() {
        let mut facts = AnnotationFacts::default();
        for owner in ["pkg.Base", "pkg.Base", "pkg.Hidden"] {
            facts.class_annotation_failure(
                "pkg.Derived".to_owned(),
                owner.to_owned(),
                ClassAnnotationIssue::HierarchyUnavailable,
            );
        }
        let failures = facts.class_failures("pkg.Derived");
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[0].owner, "pkg.Base");
        assert_eq!(failures[1].owner, "pkg.Hidden");
    }
}
