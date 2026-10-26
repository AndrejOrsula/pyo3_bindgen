use super::{FunctionImplementation, ImportModeView, Path, TraitMethod};
use crate::annotation::{
    AnnotationFacts, AnnotationObservation, PropertyObservations, PropertyTypeOrigin,
    UninspectedReason,
};
use crate::live_operation::DefinitionOwner;
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::{Config, Result};
use pyo3::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) struct Property {
    pub(crate) name: Path,
    owner: PropertyOwner,
    pub(super) has_getter: bool,
    pub(super) is_mutable: bool,
    pub(super) annotation: Type,
    pub(super) setter_annotation: Type,
    pub(super) docstring: Option<String>,
    pub(super) setter_docstring: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) enum PropertyOwner {
    Module,
    Class,
}

pub(crate) struct ParsedLiveProperty {
    pub(crate) property: Property,
    pub(crate) used_declared_annotation: bool,
    pub(crate) observations: PropertyObservations,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct PropertyAnnotationPolicy {
    async_getter_handle: bool,
    getter_declared: bool,
    setter_declared: bool,
    getter_typed_numpy_spelling: Option<String>,
    setter_typed_numpy_spelling: Option<String>,
    getter_literal_union_spelling: Option<String>,
    setter_literal_union_spelling: Option<String>,
    getter_literal_union_fallback: Option<crate::typing::literal_union::FallbackReason>,
    setter_literal_union_fallback: Option<crate::typing::literal_union::FallbackReason>,
    getter_scope: Option<crate::annotation::RetainedAnnotationScope>,
    setter_scope: Option<crate::annotation::RetainedAnnotationScope>,
    getter_owner: Option<Path>,
    setter_owner: Option<Path>,
}

#[derive(Clone, Copy)]
struct LiteralUnionObservation<'a> {
    spelling: Option<&'a str>,
    fallback: Option<crate::typing::literal_union::FallbackReason>,
}

#[derive(Clone, Copy)]
pub(crate) struct PropertyLoweringObservation<'a> {
    explicit_none: bool,
    async_handle: bool,
    typed_numpy_spelling: Option<&'a str>,
    literal_union: LiteralUnionObservation<'a>,
}

impl PropertyAnnotationPolicy {
    #[must_use]
    pub(crate) fn with_async_getter_handle(mut self, enabled: bool) -> Self {
        self.async_getter_handle = enabled;
        self
    }

    #[must_use]
    pub(crate) fn from_facts(
        facts: Option<&AnnotationFacts>,
        path: &str,
        explicit_none: bool,
    ) -> Self {
        let Some(facts) = facts else {
            return Self::default();
        };
        Self {
            async_getter_handle: false,
            getter_declared: explicit_none
                && facts.property_annotation_is_declared(
                    path,
                    crate::annotation::PropertyAccessor::Getter,
                ),
            setter_declared: explicit_none
                && facts.property_annotation_is_declared(
                    path,
                    crate::annotation::PropertyAccessor::Setter,
                ),
            getter_typed_numpy_spelling: facts
                .typed_numpy_property_spelling(path, crate::annotation::PropertyAccessor::Getter)
                .map(str::to_owned),
            setter_typed_numpy_spelling: facts
                .typed_numpy_property_spelling(path, crate::annotation::PropertyAccessor::Setter)
                .map(str::to_owned),
            getter_literal_union_spelling: facts
                .literal_union_property_spelling(path, crate::annotation::PropertyAccessor::Getter)
                .map(str::to_owned),
            setter_literal_union_spelling: facts
                .literal_union_property_spelling(path, crate::annotation::PropertyAccessor::Setter)
                .map(str::to_owned),
            getter_literal_union_fallback: facts
                .literal_union_property_fallback(path, crate::annotation::PropertyAccessor::Getter),
            setter_literal_union_fallback: facts
                .literal_union_property_fallback(path, crate::annotation::PropertyAccessor::Setter),
            getter_scope: None,
            setter_scope: None,
            getter_owner: None,
            setter_owner: None,
        }
    }

    #[must_use]
    pub(crate) fn with_accessor_scopes(
        mut self,
        facts: Option<&AnnotationFacts>,
        path: &str,
    ) -> Self {
        if let Some(facts) = facts {
            self.getter_scope = facts
                .property_annotation_scope(path, crate::annotation::PropertyAccessor::Getter)
                .cloned();
            self.setter_scope = facts
                .property_annotation_scope(path, crate::annotation::PropertyAccessor::Setter)
                .cloned();
            self.getter_owner = facts
                .property_annotation_owner(path, crate::annotation::PropertyAccessor::Getter)
                .and_then(|owner| facts.verified_nested_annotation_owner(owner));
            self.setter_owner = facts
                .property_annotation_owner(path, crate::annotation::PropertyAccessor::Setter)
                .and_then(|owner| facts.verified_nested_annotation_owner(owner));
            let declaration_scope = facts.class_field_module(path).cloned();
            if let Some(observations) = facts.get_property(path) {
                if observations.getter_origin == PropertyTypeOrigin::ClassDeclaration {
                    self.getter_scope.clone_from(&declaration_scope);
                }
                match observations.setter_origin {
                    PropertyTypeOrigin::ClassDeclaration => {
                        self.setter_scope = declaration_scope;
                    }
                    PropertyTypeOrigin::Getter
                        if observations.getter_origin == PropertyTypeOrigin::ClassDeclaration =>
                    {
                        self.setter_scope = declaration_scope;
                    }
                    _ => {}
                }
            }
        }
        self
    }
}

#[must_use]
fn lower_property_literal_union(
    annotation: Type,
    spelling: &str,
    local_types: &super::LocalTypes,
    borrowed: bool,
    declared: bool,
) -> crate::typing::into_rs::LoweredType {
    match crate::typing::literal_union::parse_static(spelling) {
        Ok(plan) if plan.uses_helper() => {
            let ident = local_types
                .literal_union_helper(plan.clone())
                .expect("enabled literal unions allocate a module helper");
            annotation.into_rs_literal_union_observed(local_types, &ident, &plan, borrowed)
        }
        Err(reason) => {
            let lowered = match (borrowed, declared) {
                (true, true) => {
                    annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
                }
                (true, false) => annotation.into_rs_borrowed_observed(local_types),
                (false, true) => {
                    annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
                }
                (false, false) => annotation.into_rs_owned_observed(local_types),
            };
            Type::mark_literal_union_fallback(lowered, reason)
        }
        Ok(_) => match (borrowed, declared) {
            (true, true) => {
                annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
            }
            (true, false) => annotation.into_rs_borrowed_observed(local_types),
            (false, true) => {
                annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
            }
            (false, false) => annotation.into_rs_owned_observed(local_types),
        },
    }
}

impl Property {
    #[must_use]
    pub(crate) fn owner(&self) -> PropertyOwner {
        self.owner.clone()
    }

    /// Prove the annotation namespace required by a selected live property.
    ///
    /// Selection cannot resolve a property annotation again: the getter and setter may have
    /// different defining functions even when the acquired property has one dispatch owner.
    /// This proof therefore accepts only the scope already established by a class declaration
    /// and treats a setter that falls back to the getter as sharing that proven scope.
    pub(crate) fn selection_annotation_scope(
        &self,
        bound_member: &Path,
        facts: &AnnotationFacts,
        class_modules: &std::collections::BTreeMap<Path, Option<Path>>,
    ) -> std::result::Result<Option<Path>, &'static str> {
        const UNPROVEN_SCOPE: &str = "property annotation scope is unproven";
        const DISTINCT_SCOPES: &str = "property accessors require distinct annotation scopes";

        let observations = facts
            .get_property(&bound_member.to_py())
            .or_else(|| facts.get_property(&self.name.to_py()));
        let field_scope = observations.and_then(|observations| {
            if !matches!(
                observations.getter_origin,
                PropertyTypeOrigin::ClassDeclaration
            ) && !matches!(
                observations.setter_origin,
                PropertyTypeOrigin::ClassDeclaration
            ) {
                return None;
            }
            class_declaration_scope(bound_member, &self.name, observations, facts, class_modules)
        });

        let origin = |accessor: Accessor| {
            observations.map_or(PropertyTypeOrigin::Unknown, |observations| match accessor {
                Accessor::Getter => observations.getter_origin,
                Accessor::Setter => observations.setter_origin,
            })
        };

        let getter_scope = if self.has_getter && type_requires_annotation_scope(&self.annotation) {
            match origin(Accessor::Getter) {
                PropertyTypeOrigin::ClassDeclaration => {
                    Some(field_scope.clone().ok_or(UNPROVEN_SCOPE)?)
                }
                _ => return Err(UNPROVEN_SCOPE),
            }
        } else {
            None
        };

        let setter_scope = if self.is_mutable
            && type_requires_annotation_scope(&self.setter_annotation)
        {
            match origin(Accessor::Setter) {
                PropertyTypeOrigin::ClassDeclaration => Some(field_scope.ok_or(UNPROVEN_SCOPE)?),
                PropertyTypeOrigin::Getter => Some(getter_scope.clone().ok_or(UNPROVEN_SCOPE)?),
                _ => return Err(UNPROVEN_SCOPE),
            }
        } else {
            None
        };

        match (getter_scope, setter_scope) {
            (None, None) => Ok(None),
            (Some(scope), None) | (None, Some(scope)) => Ok(Some(scope)),
            (Some(getter), Some(setter)) if getter == setter => Ok(Some(getter)),
            (Some(_), Some(_)) => Err(DISTINCT_SCOPES),
        }
    }

    pub(crate) fn resource_shape(&self) -> crate::resource::StructuralResources {
        let (getter_nodes, getter_depth) = self.annotation.resource_shape();
        let (setter_nodes, setter_depth) = self.setter_annotation.resource_shape();
        crate::resource::StructuralResources {
            definitions: 1,
            recursion_depth: getter_depth.max(setter_depth),
            model_nodes: 1 + getter_nodes + setter_nodes,
        }
    }

    /// Python object path resolved when this property is emitted.
    #[must_use]
    pub(crate) fn import_path(&self) -> Path {
        self.name
            .parent()
            .expect("a module-level property path includes its module")
    }

    #[must_use]
    pub(crate) fn is_python_property_object(property: &Bound<'_, PyAny>) -> bool {
        // `builtins.property` is writable. Use CPython's canonical type object and
        // the C-level subtype check so real property subclasses remain accepted
        // without consulting a replacement object's `__instancecheck__`.
        // SAFETY: `property` is a live PyO3 `Bound` object, and CPython exposes
        // `PyProperty_Type` as a valid canonical type object for this check. The
        // C-level check also avoids Python-level instance checks on this input.
        unsafe {
            pyo3::ffi::PyObject_TypeCheck(
                property.as_ptr(),
                std::ptr::addr_of_mut!(pyo3::ffi::PyProperty_Type),
            ) != 0
        }
    }

    pub(crate) fn from_live_annotation(
        name: Path,
        annotation: Type,
        is_mutable: bool,
        facts: &mut AnnotationFacts,
    ) -> Self {
        let mut observations = PropertyObservations::new(name.to_py());
        observations.getter_origin = PropertyTypeOrigin::ClassDeclaration;
        observations.setter_origin = PropertyTypeOrigin::ClassDeclaration;
        let property = Self {
            name,
            owner: PropertyOwner::Class,
            has_getter: true,
            setter_annotation: annotation.clone(),
            annotation,
            is_mutable,
            docstring: None,
            setter_docstring: None,
        };
        property.record_annotations(facts, observations);
        property
    }

    pub(crate) fn record_annotations(
        &self,
        facts: &mut AnnotationFacts,
        mut observations: PropertyObservations,
    ) {
        observations.has_getter = self.has_getter;
        observations.has_setter = self.is_mutable;
        facts.insert_property(self.name.to_py(), observations);
    }

    pub(crate) fn apply_live_annotation(
        &mut self,
        annotation: Type,
        allow_instance_assignment: bool,
    ) {
        self.annotation = annotation.clone();
        self.setter_annotation = annotation;
        self.is_mutable |= allow_instance_assignment;
    }

    /// Remove a setter when the owning class's assignment protocol is known to reject
    /// this name. Descriptor/property writability alone is insufficient: Python routes
    /// `obj.name = value` through the class's `__setattr__` before invoking a descriptor.
    pub(crate) fn restrict_live_mutability(&mut self, class_allows_assignment: bool) {
        self.is_mutable &= class_allows_assignment;
    }

    pub(crate) fn plan_module_names(&self, name_allocator: &mut super::naming::NameAllocator) {
        let name = self.name.name();
        let Some(ident) = super::naming::rust_ident(name, super::naming::SymbolKind::Function)
        else {
            return;
        };
        if self.has_getter {
            let getter = if name_allocator.claim(&ident) {
                ident
            } else if let Some(ident) = name_allocator.allocate_prefixed("get_", name) {
                ident
            } else {
                return;
            };
            name_allocator.record_resolution(name, &getter);
        }
        if self.is_mutable {
            let _ = name_allocator.allocate_prefixed("set_", name);
        }
    }

    pub(crate) fn parse(
        cfg: &Config,
        property: &Bound<'_, PyAny>,
        name: Path,
        owner: PropertyOwner,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let parsed =
            Self::parse_with_live_annotation(cfg, property, name, owner, None, diagnostics, facts)?;
        parsed
            .property
            .record_annotations(facts, parsed.observations);
        Ok(parsed.property)
    }

    pub(crate) fn parse_with_live_annotation(
        _cfg: &Config,
        property: &Bound<'_, PyAny>,
        name: Path,
        owner: PropertyOwner,
        declared_annotation: Option<&Type>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Result<ParsedLiveProperty> {
        fn declared_or_unknown(
            declared_annotation: Option<&Type>,
            used_declared_annotation: &mut bool,
            origin: &mut PropertyTypeOrigin,
        ) -> Type {
            match declared_annotation {
                Some(annotation) => {
                    *used_declared_annotation = true;
                    *origin = PropertyTypeOrigin::ClassDeclaration;
                    annotation.clone()
                }
                None => Type::Unknown,
            }
        }

        let py = property.py();
        let mut used_declared_annotation = false;
        let mut observations = PropertyObservations::new(name.to_py());

        // Extract the type of the property
        let property_type = property.get_type();

        // Do not extract the docstring of the property, because it would point to the docstring of the type/class itself, not this property
        let mut docstring = None;

        // Determine the mutability and type of the property
        let (has_getter, is_mutable, annotation, setter_annotation);
        let mut setter_docstring = None;
        match owner {
            PropertyOwner::Module => {
                has_getter = true;
                is_mutable = true;
                annotation = Type::try_from(property_type)?;
                observations.getter = AnnotationObservation::Inferred;
                observations.getter_origin = PropertyTypeOrigin::RuntimeValue;
                observations.setter_origin = PropertyTypeOrigin::Getter;
                setter_annotation = annotation.clone();
                docstring.clone_from(&setter_docstring);
            }
            PropertyOwner::Class => {
                let inspect = crate::runtime_sentinels::inspect_module(py)?;
                let is_python_property = Self::is_python_property_object(property);

                if is_python_property {
                    let getter = property.getattr(pyo3::intern!(py, "fget"))?;
                    has_getter = !getter.is_none();
                    // Extract the annotation from the return of the function (if available)
                    if has_getter {
                        let signature_chain = super::Function::signature_annotation_chain(
                            &inspect,
                            &getter,
                            super::CallableObjectProjection::Enabled,
                        );
                        facts.record_property_annotation_scope(
                            name.to_py(),
                            crate::annotation::PropertyAccessor::Getter,
                            signature_chain
                                .as_deref()
                                .and_then(super::Function::signature_annotation_scope),
                            facts
                                .nested_classes_enabled()
                                .then(|| {
                                    signature_chain
                                        .as_deref()
                                        .and_then(super::Function::signature_annotation_owner)
                                })
                                .flatten(),
                        );
                        let returns_async_handle =
                            super::Function::property_accessor_returns_async_handle(
                                &inspect, &getter,
                            )?;
                        // Keep failed introspection alive through fallback metadata access.
                        #[expect(
                            clippy::single_match_else,
                            reason = "a `match` keeps the failed introspection error alive through the fallback"
                        )]
                        match super::Function::inspect_signature(&inspect, &getter) {
                            Ok(function_signature) => {
                                annotation = if returns_async_handle {
                                    if facts.async_normalization()
                                        && super::Function::signature_is_coroutine(
                                            &inspect, &getter,
                                        )?
                                    {
                                        let return_annotation = function_signature
                                            .getattr(pyo3::intern!(py, "return_annotation"))?;
                                        let (awaited_type, observation, spelling) =
                                            if return_annotation.is(&function_signature
                                                .getattr(pyo3::intern!(py, "empty"))?)
                                            {
                                                (Type::Unknown, AnnotationObservation::Absent, None)
                                            } else {
                                                let (awaited_type, observation) =
                                            super::Function::parse_signature_annotation_observed(
                                                return_annotation,
                                                signature_chain.as_deref(),
                                                diagnostics,
                                                &name,
                                                format!(
                                                    "Awaited getter annotation of property '{name}'"
                                                ),
                                                facts.typed_numpy_normalization(),
                                                facts.literal_union_normalization(),
                                            );
                                                let spelling =
                                                    AnnotationFacts::async_source_spelling(
                                                        &observation,
                                                    );
                                                (awaited_type, observation, spelling)
                                            };
                                        let source_path = name.to_py();
                                        let source_module = match owner {
                                            PropertyOwner::Module => {
                                                source_path.rsplit_once('.').map_or_else(
                                                    || source_path.clone(),
                                                    |(module, _)| module.to_owned(),
                                                )
                                            }
                                            PropertyOwner::Class => source_path
                                                .rsplit_once('.')
                                                .and_then(|(class, _)| class.rsplit_once('.'))
                                                .map_or_else(
                                                    || source_path.clone(),
                                                    |(module, _)| module.to_owned(),
                                                ),
                                        };
                                        facts.record_async_callable(
                                            crate::annotation::AsyncCallableFact {
                                                source_path,
                                                source_module,
                                                role: crate::annotation::AsyncRole::Getter,
                                                awaited_type,
                                                observation,
                                                source_spelling: spelling,
                                            },
                                        );
                                    }
                                    observations.getter = AnnotationObservation::Uninspected(
                                        UninspectedReason::AsyncResult,
                                    );
                                    observations.getter_origin = PropertyTypeOrigin::AsyncHandle;
                                    Type::PyAny
                                } else {
                                    let return_annotation = function_signature
                                        .getattr(pyo3::intern!(py, "return_annotation"))?;
                                    if return_annotation
                                        .is(&function_signature
                                            .getattr(pyo3::intern!(py, "empty"))?)
                                    {
                                        observations.getter = AnnotationObservation::Absent;
                                        declared_or_unknown(
                                            declared_annotation,
                                            &mut used_declared_annotation,
                                            &mut observations.getter_origin,
                                        )
                                    } else {
                                        let (parsed, observation) =
                                            super::Function::parse_signature_annotation_observed(
                                                return_annotation,
                                                signature_chain.as_deref(),
                                                diagnostics,
                                                &name,
                                                format!("Getter annotation of property '{name}'"),
                                                facts.typed_numpy_normalization(),
                                                facts.literal_union_normalization(),
                                            );
                                        observations.getter = observation;
                                        observations.getter_origin = PropertyTypeOrigin::Annotation;
                                        parsed
                                    }
                                };
                            }
                            Err(_) => {
                                observations.getter = AnnotationObservation::Unreadable;
                                annotation = if returns_async_handle {
                                    observations.getter = AnnotationObservation::Uninspected(
                                        UninspectedReason::AsyncResult,
                                    );
                                    observations.getter_origin = PropertyTypeOrigin::AsyncHandle;
                                    Type::PyAny
                                } else if let Some(annotation) = declared_annotation {
                                    used_declared_annotation = true;
                                    observations.getter_origin =
                                        PropertyTypeOrigin::ClassDeclaration;
                                    annotation.clone()
                                } else {
                                    observations.getter_origin = PropertyTypeOrigin::RuntimeValue;
                                    Type::try_from(property_type.clone())?
                                };
                            }
                        }

                        // Update the docstring if it is empty
                        if docstring.is_none() {
                            docstring = {
                                let docstring =
                                    getter.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
                                if docstring.is_empty() || docstring == "None" {
                                    None
                                } else {
                                    Some(docstring)
                                }
                            };
                        }
                        crate::live_operation::observe_capture_callable(
                            &getter,
                            &name,
                            DefinitionOwner::ClassMember,
                            crate::annotation::CaptureMember::Getter,
                            facts,
                        )?;
                    } else {
                        // A write-only `property(fset=...)` has no readable value.
                        // Retain a declaration only as setter fallback metadata; generation
                        // must not expose a getter that deterministically raises.
                        // Do not mark the declaration used unless the emitted setter below
                        // also needs it.
                        annotation = declared_annotation.cloned().unwrap_or(Type::Unknown);
                    }
                } else {
                    has_getter = true;
                    annotation = if let Some(annotation) = declared_annotation {
                        used_declared_annotation = true;
                        observations.getter_origin = PropertyTypeOrigin::ClassDeclaration;
                        annotation.clone()
                    } else {
                        observations.getter = AnnotationObservation::Inferred;
                        observations.getter_origin = PropertyTypeOrigin::RuntimeValue;
                        Type::try_from(property_type.clone())?
                    };
                }

                match is_python_property
                    .then(|| property.getattr(pyo3::intern!(py, "fset")))
                    .transpose()?
                {
                    Some(setter) if !setter.is_none() => {
                        if super::Function::property_accessor_returns_async_handle(
                            &inspect, &setter,
                        )? {
                            // Python's descriptor-assignment protocol cannot return the
                            // awaitable created by an async `fset`: `obj.name = value`
                            // decrefs that coroutine immediately and reports successful
                            // assignment even though the setter body never ran. Do not
                            // advertise a Rust setter with those false mutation semantics.
                            is_mutable = false;
                            setter_annotation = Type::Unknown;
                            observations.setter =
                                AnnotationObservation::Uninspected(UninspectedReason::AsyncSetter);
                            crate::report::warn(
                                diagnostics,
                                "async_property_setter_skipped",
                                name.to_py(),
                                format!(
                                    "Property '{name}' has an asynchronous setter. Python \
                                     descriptor assignment discards its awaitable result, so no \
                                     Rust setter is generated."
                                ),
                            );
                        } else {
                            is_mutable = true;

                            // Extract the annotation from the parameter of the function (if
                            // available), keeping failed introspection alive through fallback.
                            #[expect(
                                clippy::single_match_else,
                                reason = "a `match` keeps the failed introspection error alive through the fallback"
                            )]
                            match super::Function::inspect_signature(&inspect, &setter) {
                                Ok(function_signature) => {
                                    observations.setter = AnnotationObservation::Absent;
                                    let signature_chain =
                                        super::Function::signature_annotation_chain(
                                            &inspect,
                                            &setter,
                                            super::CallableObjectProjection::Enabled,
                                        );
                                    facts.record_property_annotation_scope(
                                        name.to_py(),
                                        crate::annotation::PropertyAccessor::Setter,
                                        signature_chain
                                            .as_deref()
                                            .and_then(super::Function::signature_annotation_scope),
                                        facts
                                            .nested_classes_enabled()
                                            .then(|| {
                                                signature_chain.as_deref().and_then(
                                                    super::Function::signature_annotation_owner,
                                                )
                                            })
                                            .flatten(),
                                    );
                                    setter_annotation = {
                                        let param = function_signature
                                            .getattr(pyo3::intern!(py, "parameters"))?
                                            .call_method0(pyo3::intern!(py, "values"))?
                                            .try_iter()?
                                            .nth(1)
                                            .transpose()?;
                                        if let Some(param) = param {
                                            let annotation =
                                                param.getattr(pyo3::intern!(py, "annotation"))?;
                                            if annotation
                                                .is(&param.getattr(pyo3::intern!(py, "empty"))?)
                                            {
                                                declared_or_unknown(
                                                    declared_annotation,
                                                    &mut used_declared_annotation,
                                                    &mut observations.setter_origin,
                                                )
                                            } else {
                                                let (parsed, observation) = super::Function::parse_signature_annotation_observed(
                                            annotation,
                                            signature_chain.as_deref(),
                                            diagnostics,
                                            &name,
                                            format!("Setter annotation of property '{name}'"),
                                            facts.typed_numpy_normalization(),
                                            facts.literal_union_normalization(),
                                            );
                                                observations.setter = observation;
                                                observations.setter_origin =
                                                    PropertyTypeOrigin::Annotation;
                                                parsed
                                            }
                                        } else {
                                            declared_or_unknown(
                                                declared_annotation,
                                                &mut used_declared_annotation,
                                                &mut observations.setter_origin,
                                            )
                                        }
                                    };
                                }
                                Err(_) => {
                                    observations.setter = AnnotationObservation::Unreadable;
                                    setter_annotation = declared_or_unknown(
                                        declared_annotation,
                                        &mut used_declared_annotation,
                                        &mut observations.setter_origin,
                                    );
                                }
                            }

                            setter_docstring = {
                                let docstring =
                                    setter.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
                                if docstring.is_empty() || docstring == "None" {
                                    None
                                } else {
                                    Some(docstring)
                                }
                            };

                            if docstring.is_none() {
                                // Update the getter docstring to match setter docstring if it is still empty
                                docstring.clone_from(&setter_docstring);
                            } else if setter_docstring.is_none() {
                                // Otherwise, update the setter docstring to match the getter docstring if it is still empty
                                setter_docstring.clone_from(&docstring);
                            }
                        }
                        crate::live_operation::observe_capture_callable(
                            &setter,
                            &name,
                            DefinitionOwner::ClassMember,
                            crate::annotation::CaptureMember::Setter,
                            facts,
                        )?;
                    }
                    _ => {
                        // Writable Python `__slots__` entries are
                        // `types.MemberDescriptorType`, not `property` objects, and
                        // expose no `fset`. The descriptor type alone is insufficient:
                        // C-extension fields such as `datetime.timedelta.days` and
                        // `slice.start` use the same type but reject assignment. Require
                        // the descriptor's owning class to declare this exact name in
                        // `__slots__` before emitting a setter.
                        is_mutable = is_writable_slot_descriptor(py, property);
                        setter_annotation = if is_mutable {
                            observations.setter_origin = PropertyTypeOrigin::Getter;
                            annotation.clone()
                        } else {
                            Type::Unknown
                        };
                        setter_docstring = None;
                    }
                }
            }
        }

        Ok(ParsedLiveProperty {
            property: Self {
                name,
                owner,
                has_getter,
                is_mutable,
                annotation,
                setter_annotation,
                docstring,
                setter_docstring,
            },
            used_declared_annotation,
            observations,
        })
    }

    /// Construct a [`Property`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings: no
    /// `inspect.signature()`, no `fget`/`fset` probing.
    pub(crate) fn from_ir(
        _cfg: &Config,
        ir: &crate::schema::PropertyIr,
        owner: PropertyOwner,
        owner_path: &Path,
        local_annotation_types: &super::IrAnnotationTypes,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let is_mutable = !ir.readonly;
        let mut getter_parse_facts = crate::annotation::ParseFacts::default();
        let mut setter_parse_facts = crate::annotation::ParseFacts::default();
        let annotation = super::Function::parse_ir_annotation_with_facts(
            &ir.py_type,
            local_annotation_types,
            &mut getter_parse_facts,
        )?;
        let setter_annotation = super::Function::parse_ir_annotation_with_facts(
            ir.setter_type.as_deref().unwrap_or(ir.py_type.as_str()),
            local_annotation_types,
            &mut setter_parse_facts,
        )?;
        let docstring = ir.docstring.clone();
        let setter_docstring = ir.setter_docstring.clone();
        let mut observations = PropertyObservations::new(name.to_py());
        observations.getter = super::Function::ir_annotation_observation(
            &ir.py_type,
            &annotation,
            false,
            getter_parse_facts,
            facts.literal_union_normalization(),
        );
        observations.getter_origin = if ir.py_type.is_empty() {
            PropertyTypeOrigin::Unknown
        } else {
            PropertyTypeOrigin::Annotation
        };
        observations.setter =
            ir.setter_type
                .as_ref()
                .map_or(AnnotationObservation::Absent, |spelling| {
                    super::Function::ir_annotation_observation(
                        spelling,
                        &setter_annotation,
                        false,
                        setter_parse_facts,
                        facts.literal_union_normalization(),
                    )
                });
        observations.setter_origin = match ir.setter_type.as_deref() {
            None => PropertyTypeOrigin::Getter,
            Some("") => PropertyTypeOrigin::Unknown,
            Some(_) => PropertyTypeOrigin::Annotation,
        };
        let property = Self {
            name,
            owner,
            has_getter: true,
            is_mutable,
            annotation,
            setter_annotation,
            docstring,
            setter_docstring,
        };
        let qualified = if ir.name.contains('.') {
            property.name.clone()
        } else {
            owner_path.concat(&property.name)
        };
        if let Some(mut async_fact) = facts
            .get_async_callable(&qualified.to_py(), crate::annotation::AsyncRole::Getter)
            .cloned()
        {
            if let Some(spelling) = async_fact.source_spelling.as_deref() {
                let mut parse_facts = crate::annotation::ParseFacts::default();
                let awaited_type = super::Function::parse_ir_annotation_with_facts(
                    spelling,
                    local_annotation_types,
                    &mut parse_facts,
                )?;
                async_fact.observation = super::Function::ir_annotation_observation(
                    spelling,
                    &awaited_type,
                    false,
                    parse_facts,
                    facts.literal_union_normalization(),
                );
                if facts.typed_numpy_normalization() {
                    if let AnnotationObservation::Declared {
                        typed_numpy_spelling,
                        ..
                    } = &mut async_fact.observation
                    {
                        *typed_numpy_spelling = Some(spelling.to_owned());
                    }
                }
                async_fact.awaited_type = awaited_type;
            }
            facts.record_async_callable(async_fact);
        }
        observations.source_member = qualified.to_py();
        observations.has_getter = property.has_getter;
        observations.has_setter = property.is_mutable;
        if facts.retain_ir_selection {
            facts.insert_ir_property(qualified.to_py(), observations.clone());
        }
        facts.insert_property(qualified.to_py(), observations);
        Ok(property)
    }

    /// Whether the getter or setter type references a collection-protocol type that
    /// lowers to the generic `PyCollection<T>` wrapper.
    #[must_use]
    pub(crate) fn mentions_collection(&self) -> bool {
        self.annotation.mentions_collection() || self.setter_annotation.mentions_collection()
    }

    pub(crate) fn generate(
        &self,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &super::LocalTypes,
        import_mode: &ImportModeView<'_>,
        annotations: PropertyAnnotationPolicy,
    ) -> Result<FunctionImplementation> {
        let PropertyAnnotationPolicy {
            async_getter_handle,
            getter_declared,
            setter_declared,
            getter_typed_numpy_spelling,
            setter_typed_numpy_spelling,
            getter_literal_union_spelling,
            setter_literal_union_spelling,
            getter_literal_union_fallback,
            setter_literal_union_fallback,
            getter_scope,
            setter_scope,
            getter_owner,
            setter_owner,
        } = annotations;
        let emitted_owner = self.name.parent().unwrap_or_default();
        let accessor_types = |scope: Option<crate::annotation::RetainedAnnotationScope>,
                              owner: Option<Path>| {
            scope.map(|scope| {
                let own_declaration = owner.as_ref() == Some(&emitted_owner)
                    && scope
                        .module()
                        .is_some_and(|scope| local_types.has_original_lookup_for(scope));
                if own_declaration {
                    owner.map_or_else(
                        || local_types.scoped_to(scope.module_or_builtins()),
                        |owner| local_types.with_declaring_class(owner),
                    )
                } else {
                    let scope = scope.module_or_builtins();
                    match owner {
                        Some(owner) => local_types.scoped_to_declaration(scope, owner),
                        None => local_types.scoped_to(scope),
                    }
                }
            })
        };
        let getter_types = accessor_types(getter_scope, getter_owner);
        let setter_types = accessor_types(setter_scope, setter_owner);
        let getter_types = getter_types.as_ref().unwrap_or(local_types);
        let setter_types = setter_types.as_ref().unwrap_or(local_types);
        // A property whose name cannot be lowered to a valid Rust identifier (even
        // with the fallback prefix) can emit neither a getter nor a setter. Skip the
        // whole property consistently, rather than silently dropping the getter
        // (`generate_getter` returns an empty method) while `generate_setter` hard-
        // errors -- which would abort the entire enclosing binding over one oddly
        // named mutable attribute. `plan_module_names` already skips the same names.
        if super::naming::rust_ident(self.name.name(), super::naming::SymbolKind::Function)
            .is_none()
        {
            return Ok(match self.owner {
                PropertyOwner::Module => FunctionImplementation::empty_function(),
                PropertyOwner::Class => FunctionImplementation::Method(TraitMethod::empty()),
            });
        }
        Ok(match self.owner {
            PropertyOwner::Module => {
                let mut functions = proc_macro2::TokenStream::new();
                let mut signatures = Vec::new();

                // Getter
                if self.has_getter {
                    let getter = self.generate_getter(
                        cfg,
                        name_allocator,
                        getter_types,
                        import_mode,
                        PropertyLoweringObservation {
                            explicit_none: getter_declared,
                            async_handle: async_getter_handle,
                            typed_numpy_spelling: getter_typed_numpy_spelling.as_deref(),
                            literal_union: LiteralUnionObservation {
                                spelling: getter_literal_union_spelling.as_deref(),
                                fallback: getter_literal_union_fallback,
                            },
                        },
                    )?;
                    functions.extend(getter.impl_fn);
                    signatures.extend(getter.signatures);
                }

                // Setter (if mutable)
                if self.is_mutable {
                    let setter = self.generate_setter(
                        cfg,
                        name_allocator,
                        setter_types,
                        import_mode,
                        PropertyLoweringObservation {
                            explicit_none: setter_declared,
                            async_handle: false,
                            typed_numpy_spelling: setter_typed_numpy_spelling.as_deref(),
                            literal_union: LiteralUnionObservation {
                                spelling: setter_literal_union_spelling.as_deref(),
                                fallback: setter_literal_union_fallback,
                            },
                        },
                    )?;
                    functions.extend(setter.impl_fn);
                    signatures.extend(setter.signatures);
                }

                FunctionImplementation::Function(functions, signatures)
            }
            PropertyOwner::Class => {
                let mut trait_fn = proc_macro2::TokenStream::new();
                let mut impl_fn = proc_macro2::TokenStream::new();
                let mut forwarders = Vec::new();
                let mut signatures = Vec::new();

                // Getter
                if self.has_getter {
                    let getter = self.generate_getter(
                        cfg,
                        name_allocator,
                        getter_types,
                        import_mode,
                        PropertyLoweringObservation {
                            explicit_none: getter_declared,
                            async_handle: async_getter_handle,
                            typed_numpy_spelling: getter_typed_numpy_spelling.as_deref(),
                            literal_union: LiteralUnionObservation {
                                spelling: getter_literal_union_spelling.as_deref(),
                                fallback: getter_literal_union_fallback,
                            },
                        },
                    )?;
                    trait_fn.extend(getter.trait_fn);
                    impl_fn.extend(getter.impl_fn);
                    forwarders.extend(getter.forwarders);
                    signatures.extend(getter.signatures);
                }

                // Setter (if mutable)
                if self.is_mutable {
                    let setter = self.generate_setter(
                        cfg,
                        name_allocator,
                        setter_types,
                        import_mode,
                        PropertyLoweringObservation {
                            explicit_none: setter_declared,
                            async_handle: false,
                            typed_numpy_spelling: setter_typed_numpy_spelling.as_deref(),
                            literal_union: LiteralUnionObservation {
                                spelling: setter_literal_union_spelling.as_deref(),
                                fallback: setter_literal_union_fallback,
                            },
                        },
                    )?;
                    trait_fn.extend(setter.trait_fn);
                    impl_fn.extend(setter.impl_fn);
                    forwarders.extend(setter.forwarders);
                    signatures.extend(setter.signatures);
                }

                FunctionImplementation::Method(TraitMethod {
                    trait_fn,
                    impl_fn,
                    forwarders,
                    signatures,
                })
            }
        })
    }

    pub(crate) fn generate_getter(
        &self,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &super::LocalTypes,
        import_mode: &ImportModeView<'_>,
        policy: PropertyLoweringObservation<'_>,
    ) -> Result<TraitMethod> {
        use super::common::function_definition::{MemberKind, Signature, SignatureResult};
        let PropertyLoweringObservation {
            explicit_none,
            async_handle,
            typed_numpy_spelling,
            literal_union,
        } = policy;
        let LiteralUnionObservation {
            spelling: literal_union_spelling,
            fallback: literal_union_fallback,
        } = literal_union;
        let mut trait_fn = proc_macro2::TokenStream::new();
        let mut impl_fn = proc_macro2::TokenStream::new();
        let mut forwarders = Vec::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function
        let function_ident: syn::Ident = {
            let name = self.name.name();
            match super::naming::rust_ident(name, super::naming::SymbolKind::Function) {
                Some(ident) if name_allocator.claim(&ident) => ident,
                Some(_) => name_allocator
                    .allocate_prefixed("get_", name)
                    .ok_or_else(|| {
                        syn::Error::new(proc_macro2::Span::call_site(), "invalid property name")
                    })?,
                None => return Ok(TraitMethod::empty()),
            }
        };
        name_allocator.record_resolution(self.name.name(), &function_ident);
        let param_name = self.name.name().as_py();
        let none_property = explicit_none
            && (matches!(&self.annotation, Type::PyNone)
                || matches!(&self.annotation, Type::Unknown));
        let annotation = if async_handle {
            Type::PyAny
        } else if none_property {
            Type::PyNone
        } else if local_types.typed_numpy() {
            typed_numpy_spelling.map_or_else(
                || self.annotation.clone(),
                |spelling| {
                    Type::from_typed_numpy_spelling(spelling)
                        .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                },
            )
        } else {
            self.annotation.clone()
        };
        let param_type = if explicit_none {
            if let Some(spelling) = literal_union_spelling.filter(|spelling| {
                local_types.literal_unions_enabled()
                    && !super::function::literal_spelling_has_local_shadow(spelling, local_types)
            }) {
                lower_property_literal_union(annotation, spelling, local_types, false, true)
            } else if local_types.literal_unions_enabled() {
                if let Some(reason) = literal_union_fallback {
                    Type::mark_literal_union_fallback(
                        annotation.into_rs_owned_observed_with_explicit_none(local_types, true),
                        reason,
                    )
                } else {
                    annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
                }
            } else {
                annotation.into_rs_owned_observed_with_explicit_none(local_types, true)
            }
        } else if let Some(spelling) = literal_union_spelling.filter(|spelling| {
            local_types.literal_unions_enabled()
                && !super::function::literal_spelling_has_local_shadow(spelling, local_types)
        }) {
            lower_property_literal_union(annotation, spelling, local_types, false, false)
        } else if local_types.literal_unions_enabled() {
            if let Some(reason) = literal_union_fallback {
                Type::mark_literal_union_fallback(
                    annotation.into_rs_owned_observed(local_types),
                    reason,
                )
            } else {
                annotation.into_rs_owned_observed(local_types)
            }
        } else {
            annotation.into_rs_owned_observed(local_types)
        };
        let signature = std::rc::Rc::new(Signature {
            call_builder: None,
            member: self.name.clone(),
            kind: MemberKind::Getter,
            ident: function_ident.clone(),
            receiver: matches!(&self.owner, PropertyOwner::Class),
            signature_ordinal: None,
            parameters: Vec::new(),
            result: SignatureResult::Lowered(param_type),
        });
        let param_type = signature
            .result
            .lowered()
            .expect("the getter signature was built with a lowered result");
        let super::PyLifetime {
            generics: py_generics,
            lifetime: py_lifetime,
        } = super::PyLifetime::for_uses([&param_type.tokens]);
        match &self.owner {
            PropertyOwner::Module => {
                let import = import_mode.resolve(
                    &self
                        .name
                        .parent()
                        .expect("a module-level property path includes its module"),
                )?;
                let result = if none_property {
                    quote::quote! {
                        let __pyo3_bindgen_result = ::pyo3::types::PyAnyMethods::getattr(
                            #import.as_any(), ::pyo3::intern!(py, #param_name)
                        )?;
                        if ::pyo3::types::PyAnyMethods::is_none(&__pyo3_bindgen_result) {
                            ::std::result::Result::Ok(())
                        } else {
                            ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                                "expected Python None for an explicitly declared None property",
                            ))
                        }
                    }
                } else {
                    quote::quote! {
                        ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                            &::pyo3::types::PyAnyMethods::getattr(
                                #import.as_any(), ::pyo3::intern!(py, #param_name)
                            )?
                        )?)
                    }
                };
                impl_fn.extend(quote::quote! {
                    pub fn #function_ident #py_generics(
                        py: ::pyo3::marker::Python<#py_lifetime>,
                    ) -> ::pyo3::PyResult<#param_type> {
                        #result
                    }
                });
            }
            PropertyOwner::Class => {
                let param_name = self.name.name().as_py();
                // Deduplicated model (external-IR or live participant): emit the getter as
                // a *default-bodied* trait method reaching the handle generically via the
                // synthetic root accessor (`Self` is generic in a default body); leave the
                // per-type impl empty.
                let uses_dedup_model = import_mode.uses_dedup_model();
                let obj_access = if uses_dedup_model {
                    quote::quote! { self.__pyo3_obj().bind(py) }
                } else {
                    quote::quote! { self.bind(py) }
                };
                let result = if none_property {
                    quote::quote! {
                        let __pyo3_bindgen_result = ::pyo3::types::PyAnyMethods::getattr(
                            #obj_access, ::pyo3::intern!(py, #param_name)
                        )?;
                        if ::pyo3::types::PyAnyMethods::is_none(&__pyo3_bindgen_result) {
                            ::std::result::Result::Ok(())
                        } else {
                            ::std::result::Result::Err(::pyo3::exceptions::PyTypeError::new_err(
                                "expected Python None for an explicitly declared None property",
                            ))
                        }
                    }
                } else {
                    quote::quote! {
                        ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                            &::pyo3::types::PyAnyMethods::getattr(
                                #obj_access, ::pyo3::intern!(py, #param_name)
                            )?
                        )?)
                    }
                };
                let method = quote::quote! {
                    fn #function_ident #py_generics(
                        &self,
                        py: ::pyo3::marker::Python<#py_lifetime>,
                    ) -> ::pyo3::PyResult<#param_type> {
                        #result
                    }
                };
                if uses_dedup_model {
                    // Move the (already-emitted) docstring into the trait, then append
                    // the default-bodied method. The newtype gets an inherent forwarder
                    // to it (a no-argument getter), so the name resolves unambiguously.
                    trait_fn.extend(std::mem::take(&mut impl_fn));
                    trait_fn.extend(method);
                    forwarders.push(super::Forwarder {
                        ident: function_ident.clone(),
                        params: proc_macro2::TokenStream::new(),
                        args: proc_macro2::TokenStream::new(),
                        return_type: param_type.tokens.clone(),
                        signature: signature.clone(),
                    });
                } else {
                    trait_fn.extend(quote::quote! {
                        fn #function_ident #py_generics(
                            &self,
                            py: ::pyo3::marker::Python<#py_lifetime>,
                        ) -> ::pyo3::PyResult<#param_type>;
                    });
                    impl_fn.extend(method);
                }
            }
        }

        Ok(TraitMethod {
            trait_fn,
            impl_fn,
            forwarders,
            signatures: vec![signature],
        })
    }

    pub(crate) fn generate_setter(
        &self,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &super::LocalTypes,
        import_mode: &ImportModeView<'_>,
        policy: PropertyLoweringObservation<'_>,
    ) -> Result<TraitMethod> {
        use super::common::function_definition::{MemberKind, Signature, SignatureResult};
        let PropertyLoweringObservation {
            explicit_none,
            typed_numpy_spelling,
            literal_union,
            ..
        } = policy;
        let LiteralUnionObservation {
            spelling: literal_union_spelling,
            fallback: literal_union_fallback,
        } = literal_union;
        let mut trait_fn = proc_macro2::TokenStream::new();
        let mut impl_fn = proc_macro2::TokenStream::new();
        let mut forwarders = Vec::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.setter_docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function
        let function_ident = name_allocator
            .allocate_prefixed("set_", self.name.name())
            .ok_or_else(|| {
                syn::Error::new(proc_macro2::Span::call_site(), "invalid property name")
            })?;
        let param_name = self.name.name().as_py();
        // Use the setter's own annotation (the live path derives it from `fset`; the IR
        // path from `setter_type`, falling back to the getter type when absent) so the
        // accepted value type matches the property's actual setter, not the getter.
        let none_property = explicit_none
            && (matches!(&self.setter_annotation, Type::PyNone)
                || matches!(&self.setter_annotation, Type::Unknown));
        let setter_annotation = if none_property {
            Type::PyNone
        } else if local_types.typed_numpy() {
            typed_numpy_spelling.map_or_else(
                || self.setter_annotation.clone(),
                |spelling| {
                    Type::from_typed_numpy_spelling(spelling)
                        .unwrap_or_else(|| Type::Other(spelling.to_owned()))
                },
            )
        } else {
            self.setter_annotation.clone()
        };
        let param_type = if explicit_none {
            if let Some(spelling) = literal_union_spelling.filter(|spelling| {
                local_types.literal_unions_enabled()
                    && !super::function::literal_spelling_has_local_shadow(spelling, local_types)
            }) {
                lower_property_literal_union(setter_annotation, spelling, local_types, true, true)
            } else if local_types.literal_unions_enabled() {
                if let Some(reason) = literal_union_fallback {
                    Type::mark_literal_union_fallback(
                        setter_annotation
                            .into_rs_borrowed_observed_with_explicit_none(local_types, true),
                        reason,
                    )
                } else {
                    setter_annotation
                        .into_rs_borrowed_observed_with_explicit_none(local_types, true)
                }
            } else {
                setter_annotation.into_rs_borrowed_observed_with_explicit_none(local_types, true)
            }
        } else if let Some(spelling) = literal_union_spelling.filter(|spelling| {
            local_types.literal_unions_enabled()
                && !super::function::literal_spelling_has_local_shadow(spelling, local_types)
        }) {
            lower_property_literal_union(setter_annotation, spelling, local_types, true, false)
        } else if local_types.literal_unions_enabled() {
            if let Some(reason) = literal_union_fallback {
                Type::mark_literal_union_fallback(
                    setter_annotation.into_rs_borrowed_observed(local_types),
                    reason,
                )
            } else {
                setter_annotation.into_rs_borrowed_observed(local_types)
            }
        } else {
            setter_annotation.into_rs_borrowed_observed(local_types)
        };
        // Preprocessing must consume the finalized lowering decision. Resolving the
        // annotation a second time can select a different local alias after selection
        // has changed the retained namespace.
        let param_preprocessing = param_type.decision.preprocess_borrowed(
            &syn::Ident::new("p_value", proc_macro2::Span::call_site()),
            false,
        );
        let signature = std::rc::Rc::new(Signature {
            call_builder: None,
            member: self.name.clone(),
            kind: MemberKind::Setter,
            ident: function_ident.clone(),
            receiver: matches!(&self.owner, PropertyOwner::Class),
            signature_ordinal: None,
            parameters: vec![(quote::format_ident!("p_value"), param_type)],
            result: SignatureResult::Setter,
        });
        let param_type = &signature.parameters[0].1;
        let super::PyLifetime {
            generics: py_generics,
            lifetime: py_lifetime,
        } = super::PyLifetime::for_uses([&param_type.tokens]);
        match &self.owner {
            PropertyOwner::Module => {
                let import = import_mode.resolve(
                    &self
                        .name
                        .parent()
                        .expect("a module-level property path includes its module"),
                )?;
                impl_fn.extend(quote::quote! {
                    pub fn #function_ident #py_generics(
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        p_value: #param_type,
                    ) -> ::pyo3::PyResult<()> {
                        #param_preprocessing
                        ::pyo3::types::PyAnyMethods::setattr(#import.as_any(), ::pyo3::intern!(py, #param_name), p_value)
                    }
                });
            }
            PropertyOwner::Class => {
                // Deduplicated model (external-IR or live participant): emit the setter as
                // a *default-bodied* trait method (see the getter above); leave the
                // per-type impl empty.
                let uses_dedup_model = import_mode.uses_dedup_model();
                let obj_access = if uses_dedup_model {
                    quote::quote! { self.__pyo3_obj().bind(py) }
                } else {
                    quote::quote! { self.bind(py) }
                };
                let receiver_bound =
                    super::common::function_definition::lowered_type_is_impl_trait(param_type)
                        .then(|| quote::quote!(where Self: ::core::marker::Sized));
                let method = quote::quote! {
                    fn #function_ident #py_generics(
                        &self,
                        py: ::pyo3::marker::Python<#py_lifetime>,
                        p_value: #param_type,
                    ) -> ::pyo3::PyResult<()> #receiver_bound {
                        #param_preprocessing
                        ::pyo3::types::PyAnyMethods::setattr(#obj_access, ::pyo3::intern!(py, #param_name), p_value)
                    }
                };
                if uses_dedup_model {
                    trait_fn.extend(std::mem::take(&mut impl_fn));
                    trait_fn.extend(method);
                    forwarders.push(super::Forwarder {
                        ident: function_ident,
                        params: quote::quote! { p_value: #param_type },
                        args: quote::quote! { p_value },
                        return_type: quote::quote! { () },
                        signature: signature.clone(),
                    });
                } else {
                    let receiver_bound =
                        super::common::function_definition::lowered_type_is_impl_trait(param_type)
                            .then(|| quote::quote!(where Self: ::core::marker::Sized));
                    trait_fn.extend(quote::quote! {
                        fn #function_ident #py_generics(
                            &self,
                            py: ::pyo3::marker::Python<#py_lifetime>,
                            p_value: #param_type,
                        ) -> ::pyo3::PyResult<()> #receiver_bound;
                    });
                    impl_fn.extend(method);
                }
            }
        }

        Ok(TraitMethod {
            trait_fn,
            impl_fn,
            forwarders,
            signatures: vec![signature],
        })
    }
}

#[derive(Clone, Copy)]
enum Accessor {
    Getter,
    Setter,
}

#[must_use]
fn class_declaration_scope(
    bound_member: &Path,
    property_name: &Path,
    observations: &PropertyObservations,
    facts: &AnnotationFacts,
    class_modules: &std::collections::BTreeMap<Path, Option<Path>>,
) -> Option<Path> {
    let source_member = Path::from_py(&observations.source_member);
    [bound_member, property_name, &source_member]
        .iter()
        .find_map(|path| {
            facts
                .get_class_field(&path.to_py())
                .filter(|field| field.is_instance_field)
                .map(|field| (*path, field))
        })
        .and_then(|(field_path, field)| {
            if let Some(module) = facts.class_field_module(&field_path.to_py()) {
                return module.module().cloned();
            }
            let owner = Path::from_py(&field.source_member).parent()?;
            class_modules.get(&owner).and_then(Clone::clone)
        })
}

#[must_use]
fn type_requires_annotation_scope(ty: &Type) -> bool {
    match ty {
        Type::PyAny
        | Type::Unknown
        | Type::PyNone
        | Type::Union(_)
        | Type::PyFrozenSet(_)
        | Type::PyFunction { .. }
        | Type::PyDelta
        | Type::PyEllipsis => false,
        Type::Other(_) => true,
        Type::Optional(inner)
        | Type::FixedArray(inner, _)
        | Type::PyList(inner)
        | Type::Collection(inner) => type_requires_annotation_scope(inner),
        Type::PyDict {
            key_type,
            value_type,
        } => {
            if dictionary_lowering_erases_children(key_type, value_type) {
                false
            } else {
                type_requires_annotation_scope(key_type)
                    || type_requires_annotation_scope(value_type)
            }
        }
        Type::PySet(inner) => {
            if definitely_hashable_key(inner) {
                type_requires_annotation_scope(inner)
            } else if matches!(inner.as_ref(), Type::Other(_)) {
                // An Other may be a generated enum, which keeps the set typed. Without
                // the candidate's namespace this branch cannot be proven erased.
                true
            } else {
                false
            }
        }
        Type::PyTuple(inner_types) => {
            if inner_types.len() < 2
                || (inner_types.len() == 2 && inner_types.last() == Some(&Type::PyEllipsis))
                || inner_types
                    .iter()
                    .any(crate::typing::into_rs::is_unpacked_tuple_segment)
            {
                false
            } else {
                inner_types.iter().any(type_requires_annotation_scope)
            }
        }
        Type::PyBool
        | Type::PyByteArray
        | Type::PyBytes
        | Type::PyFloat
        | Type::PyInt
        | Type::PyString
        | Type::IpV4Addr
        | Type::IpV6Addr
        | Type::Path
        | Type::PySlice
        | Type::PyComplex
        | Type::PyCapsule
        | Type::PyCFunction
        | Type::PyModule
        | Type::PyTraceback
        | Type::PyType => false,
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDate | Type::PyDateTime | Type::PyTime | Type::PyTzInfo | Type::PyCode => false,
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        Type::PyFrame => false,
        #[cfg(not(PyPy))]
        Type::PySuper => false,
    }
}

#[must_use]
fn dictionary_lowering_erases_children(key_type: &Type, value_type: &Type) -> bool {
    guaranteed_dynamic_mapping(value_type) || !possibly_hashable_key(key_type)
}

#[must_use]
fn possibly_hashable_key(ty: &Type) -> bool {
    matches!(
        ty,
        Type::PyBool
            | Type::PyBytes
            | Type::IpV4Addr
            | Type::IpV6Addr
            | Type::Path
            | Type::PyInt
            | Type::PyString
            | Type::Other(_)
    )
}

#[must_use]
fn definitely_hashable_key(ty: &Type) -> bool {
    matches!(
        ty,
        Type::PyBool
            | Type::PyBytes
            | Type::IpV4Addr
            | Type::IpV6Addr
            | Type::Path
            | Type::PyInt
            | Type::PyString
    )
}

#[must_use]
fn guaranteed_dynamic_mapping(ty: &Type) -> bool {
    match ty {
        Type::PyAny | Type::Unknown | Type::PyNone | Type::Union(_) | Type::PyDelta => true,
        Type::Optional(inner) | Type::FixedArray(inner, _) | Type::PyList(inner) => {
            guaranteed_dynamic_mapping(inner)
        }
        Type::PyTuple(inner_types) => {
            if inner_types.len() < 2
                || (inner_types.len() == 2 && inner_types.last() == Some(&Type::PyEllipsis))
            {
                false
            } else if inner_types
                .iter()
                .any(crate::typing::into_rs::is_unpacked_tuple_segment)
            {
                true
            } else {
                inner_types.iter().any(guaranteed_dynamic_mapping)
            }
        }
        Type::Collection(inner) => guaranteed_dynamic_mapping(inner),
        Type::Other(_)
        | Type::PyDict { .. }
        | Type::PyFrozenSet(_)
        | Type::PySet(_)
        | Type::PyFunction { .. }
        | Type::PyEllipsis
        | Type::PyBool
        | Type::PyByteArray
        | Type::PyBytes
        | Type::PyFloat
        | Type::PyInt
        | Type::PyString
        | Type::IpV4Addr
        | Type::IpV6Addr
        | Type::Path
        | Type::PySlice
        | Type::PyComplex
        | Type::PyCapsule
        | Type::PyCFunction
        | Type::PyModule
        | Type::PyTraceback
        | Type::PyType => false,
        #[cfg(not(Py_LIMITED_API))]
        Type::PyDate | Type::PyDateTime | Type::PyTime | Type::PyTzInfo | Type::PyCode => false,
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        Type::PyFrame => false,
        #[cfg(not(PyPy))]
        Type::PySuper => false,
    }
}

#[must_use]
fn is_writable_slot_descriptor(py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
    // `types.MemberDescriptorType` is writable; its Python export can be replaced,
    // so use the canonical C type while retaining subclasses through
    // `PyObject_TypeCheck`.
    // SAFETY: `value` is a live PyO3 `Bound` object, and CPython exposes
    // `PyMemberDescr_Type` as a valid canonical type object for this check.
    if unsafe {
        pyo3::ffi::PyObject_TypeCheck(
            value.as_ptr(),
            std::ptr::addr_of_mut!(pyo3::ffi::PyMemberDescr_Type),
        ) == 0
    } {
        return false;
    }

    // Treat incomplete or unusual descriptor metadata conservatively. A false
    // negative only omits an ergonomic setter; a false positive emits a method that
    // deterministically fails at runtime.
    let Ok(owner) = value.getattr(pyo3::intern!(py, "__objclass__")) else {
        return false;
    };
    let Ok(owner_dict) = owner.getattr(pyo3::intern!(py, "__dict__")) else {
        return false;
    };
    let Ok(slots) = owner_dict.get_item(pyo3::intern!(py, "__slots__")) else {
        return false;
    };
    let Ok(descriptor_name) = value
        .getattr(pyo3::intern!(py, "__name__"))
        .and_then(|name| name.extract::<String>())
    else {
        return false;
    };
    let Ok(owner_name) = owner
        .getattr(pyo3::intern!(py, "__name__"))
        .and_then(|name| name.extract::<String>())
    else {
        return false;
    };

    let is_declared_slot = |slot_name: &str| {
        mangle_slot_name(slot_name, &owner_name) == descriptor_name
            && owner_dict
                .get_item(descriptor_name.as_str())
                .is_ok_and(|declared| declared.is(value))
    };
    if let Ok(slot_name) = slots.extract::<String>() {
        return is_declared_slot(&slot_name);
    }
    let Ok(slot_names) = slots.try_iter() else {
        return false;
    };
    for slot_name in slot_names {
        let Ok(slot_name) = slot_name.and_then(|slot_name| slot_name.extract::<String>()) else {
            return false;
        };
        if is_declared_slot(&slot_name) {
            return true;
        }
    }
    false
}

#[must_use]
fn mangle_slot_name(slot_name: &str, owner_name: &str) -> String {
    if slot_name.starts_with("__") && !slot_name.ends_with("__") {
        let owner_name = owner_name.trim_start_matches('_');
        if !owner_name.is_empty() {
            return format!("_{owner_name}{slot_name}");
        }
    }
    slot_name.to_owned()
}

#[cfg(test)]
mod selection_annotation_scope_tests {
    use super::*;
    use crate::annotation::{AnnotationForm, AnnotationOutcome, ClassFieldObservation, ParseFacts};

    fn class_modules() -> std::collections::BTreeMap<Path, Option<Path>> {
        std::iter::once((Path::from_py("pkg.a.A"), Some(Path::from_py("pkg.a")))).collect()
    }

    fn property(getter: Type, setter: Type, has_getter: bool, is_mutable: bool) -> Property {
        Property {
            name: Path::from_py("pkg.B.value"),
            owner: PropertyOwner::Class,
            has_getter,
            is_mutable,
            annotation: getter,
            setter_annotation: setter,
            docstring: None,
            setter_docstring: None,
        }
    }

    fn observations(
        getter_origin: PropertyTypeOrigin,
        setter_origin: PropertyTypeOrigin,
    ) -> PropertyObservations {
        let mut observations = PropertyObservations::new("pkg.B.value".to_owned());
        observations.getter_origin = getter_origin;
        observations.setter_origin = setter_origin;
        observations.has_getter = true;
        observations.has_setter = true;
        observations
    }

    fn declared_field(facts: &mut AnnotationFacts) {
        facts.insert_class_field(
            "pkg.B.value".to_owned(),
            ClassFieldObservation {
                source_member: "pkg.a.A.value".to_owned(),
                annotation: AnnotationObservation::Declared {
                    form: AnnotationForm::Text,
                    spelling: Some("Item".to_owned()),
                    typed_numpy_spelling: None,
                    literal_union_spelling: None,
                    literal_union_fallback: None,
                    outcome: AnnotationOutcome::Parsed,
                    parse_facts: ParseFacts::default(),
                },
                is_instance_field: true,
            },
        );
    }

    #[test]
    fn intrinsic_and_untyped_accessors_need_no_scope() {
        let property = property(Type::PyInt, Type::PyAny, true, true);
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::Annotation,
                PropertyTypeOrigin::Annotation,
            ),
        );

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Ok(None)
        );
    }

    #[test]
    fn named_accessor_without_proven_scope_is_rejected() {
        let property = property(
            Type::Other("Item".to_owned()),
            Type::Other("pkg.b.Item".to_owned()),
            true,
            true,
        );
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::Annotation,
                PropertyTypeOrigin::Annotation,
            ),
        );

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Err("property annotation scope is unproven")
        );
    }

    #[test]
    fn annotated_field_proves_common_declaring_module_scope() {
        let property = property(
            Type::Other("Item".to_owned()),
            Type::Other("Item".to_owned()),
            true,
            true,
        );
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::ClassDeclaration,
                PropertyTypeOrigin::ClassDeclaration,
            ),
        );
        declared_field(&mut facts);

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Ok(Some(Path::from_py("pkg.a")))
        );
    }

    #[test]
    fn annotated_field_without_acquired_owner_module_is_rejected() {
        let property = property(
            Type::Other("Item".to_owned()),
            Type::Other("Item".to_owned()),
            true,
            true,
        );
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::ClassDeclaration,
                PropertyTypeOrigin::ClassDeclaration,
            ),
        );
        declared_field(&mut facts);

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &std::collections::BTreeMap::new(),
            ),
            Err("property annotation scope is unproven")
        );
    }

    #[test]
    fn getter_fallback_reuses_the_proven_getter_scope() {
        let property = property(
            Type::Other("Item".to_owned()),
            Type::Other("Item".to_owned()),
            true,
            true,
        );
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::ClassDeclaration,
                PropertyTypeOrigin::Getter,
            ),
        );
        declared_field(&mut facts);

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Ok(Some(Path::from_py("pkg.a")))
        );
    }

    #[test]
    fn absent_accessor_does_not_require_a_scope() {
        let property = property(Type::Other("Item".to_owned()), Type::PyInt, false, true);
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::Annotation,
                PropertyTypeOrigin::Annotation,
            ),
        );

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Ok(None)
        );
    }

    #[test]
    fn erased_unions_and_handles_need_no_scope() {
        let property = property(
            Type::Union(vec![Type::Other("Item".to_owned()), Type::PyInt]),
            Type::PyFrozenSet(Box::new(Type::Other("Item".to_owned()))),
            true,
            true,
        );
        let mut facts = AnnotationFacts::default();
        facts.insert_property(
            "pkg.B.value".to_owned(),
            observations(
                PropertyTypeOrigin::Annotation,
                PropertyTypeOrigin::Annotation,
            ),
        );

        assert_eq!(
            property.selection_annotation_scope(
                &Path::from_py("pkg.B.value"),
                &facts,
                &class_modules(),
            ),
            Ok(None)
        );
    }

    #[test]
    fn unpacked_tuple_mapping_discards_segment_scopes_and_dict_children() {
        let unpacked = Type::PyTuple(vec![
            Type::Other("pkg.Fixed".to_owned()),
            Type::Other("*tuple[pkg.Variadic, ...]".to_owned()),
        ]);
        assert!(!type_requires_annotation_scope(&unpacked));
        assert!(guaranteed_dynamic_mapping(&unpacked));
        assert!(dictionary_lowering_erases_children(
            &Type::PyString,
            &unpacked
        ));

        let spelled_unpack = Type::PyTuple(vec![
            Type::PyInt,
            Type::Other("*tuple[str, ...]".to_owned()),
        ]);
        assert!(!type_requires_annotation_scope(&spelled_unpack));
        assert!(guaranteed_dynamic_mapping(&spelled_unpack));

        let nested_variadic = Type::PyTuple(vec![
            Type::PyInt,
            Type::PyTuple(vec![Type::PyString, Type::PyEllipsis]),
        ]);
        assert!(!guaranteed_dynamic_mapping(&nested_variadic));
    }
}
