//! Python-free observations retained independently of the legacy generation model.
//!
//! These values describe acquisition, not a second type resolver. They never participate
//! in imported-module serialization, model equality, or adaptive byte selection.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub(crate) enum CallableKind {
    Function,
    Method,
    Closure,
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
        outcome: AnnotationOutcome,
        parse_facts: ParseFacts,
    },
    Unreadable,
    Uninspected(UninspectedReason),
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
    member_owners: BTreeMap<String, String>,
    #[serde(serialize_with = "serialize_callables")]
    callables: BTreeMap<CallableKey, CallableObservations>,
    properties: BTreeMap<String, PropertyObservations>,
    #[serde(skip)]
    ir_properties: BTreeMap<String, PropertyObservations>,
    #[serde(skip)]
    ir_callables: BTreeMap<CallableKey, CallableObservations>,
    #[serde(skip)]
    pub(crate) retain_ir_selection: bool,
    class_fields: BTreeMap<String, ClassFieldObservation>,
    class_failures: BTreeMap<String, Vec<ClassAnnotationFailure>>,
    type_declarations: BTreeMap<String, TypeDeclaration>,
}

// JSON object keys cannot hold CallableKey. Stream sorted pairs without an extra
// allocation; this projection is used only by opt-in operation identity.
fn serialize_callables<S: serde::Serializer>(
    values: &BTreeMap<CallableKey, CallableObservations>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_seq(values.iter())
}

impl AnnotationFacts {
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
        self.capture_ownership
    }

    pub(crate) fn new_scope(&self) -> Self {
        Self {
            capture_ownership: self.capture_ownership,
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

    pub(crate) fn member_owner(&self, path: &str) -> Option<&str> {
        self.member_owners.get(path).map(String::as_str)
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

    pub(crate) fn callable_count(&self) -> usize {
        self.callables.len()
    }

    pub(crate) fn insert(&mut self, key: CallableKey, observations: CallableObservations) {
        self.callables.insert(key, observations);
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.capture_ownership |= other.capture_ownership;
        if let Some(other) = other.capture {
            let capture = self.capture.get_or_insert_with(CaptureFacts::default);
            capture.observations.extend(other.observations);
        }
        if let Some(other) = other.selection {
            self.selection
                .get_or_insert_with(crate::selection::acquisition::LiveSelectionFacts::default)
                .extend(other);
        }
        self.member_owners.extend(other.member_owners);
        self.callables.extend(other.callables);
        self.properties.extend(other.properties);
        self.ir_properties.extend(other.ir_properties);
        self.ir_callables.extend(other.ir_callables);
        self.class_fields.extend(other.class_fields);
        self.class_failures.extend(other.class_failures);
        self.type_declarations.extend(other.type_declarations);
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

    pub(crate) fn class_annotation_failure(
        &mut self,
        class: String,
        owner: String,
        issue: ClassAnnotationIssue,
    ) {
        self.class_failures
            .entry(class)
            .or_default()
            .push(ClassAnnotationFailure { owner, issue });
    }

    pub(crate) fn recover_property(&mut self, source: &mut Self, original: &str, target: &str) {
        if let Some(observations) = source.properties.remove(original) {
            self.properties.insert(target.to_owned(), observations);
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
            self.type_declarations
                .insert(target.to_owned(), declaration);
            self.recover_capture(source, original, target, false);
            self.recover_selection(source, original, target, false);
        }
    }

    /// Recovery changes the bound class name without rewriting legacy member paths.
    /// Key its observations by the new owner while retaining each acquired source path.
    pub(crate) fn recover_class(&mut self, source: &mut Self, original: &str, target: &str) {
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
        self.recover_capture(source, original, target, true);
        self.recover_selection(source, original, target, true);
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

    #[test]
    fn selection_scope_commits_only_after_child_success() {
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let mut child = facts.new_scope();
        child
            .selection_mut()
            .expect("selection must be enabled in a child scope")
            .record_blocked(Path::from_py("pkg.child"), BlockedKind::Unacquired, true);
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
}
