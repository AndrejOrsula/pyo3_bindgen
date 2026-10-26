//! Class acquisition from live Python (`Class::parse`) and from external IR
//! (`Class::from_ir`).

use super::{CapturedHierarchy, Class, InstanceAssignmentPermission};
use crate::annotation::{AnnotationFacts, PropertyTypeOrigin};
use crate::report::DomainDiagnostic;
use crate::selection::acquisition::DescendantScope;
use crate::syntax::{
    AttributeVariant, Function, FunctionType, Ident, ImportClassification, MethodType, Path,
    Property, PropertyOwner,
};
use crate::{Config, Result};
use pyo3::prelude::*;

struct ClassHierarchyState {
    direct_base_classes: Vec<Path>,
    base_classes: Vec<Path>,
    member_owners: Vec<(String, Path)>,
}

struct AcquiredClassMembers {
    methods: Vec<Function>,
    properties: Vec<Property>,
    used_property_annotation_owners: rustc_hash::FxHashMap<String, Path>,
}

impl Class {
    fn acquire_members(
        cfg: &Config,
        class: &Bound<'_, pyo3::types::PyType>,
        name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
        nested_classes: &mut Vec<Self>,
    ) -> Result<AcquiredClassMembers> {
        use itertools::Itertools;

        let py = class.py();

        // Initialize lists for all members of the class
        let mut methods = Vec::new();
        let mut properties = Vec::new();
        let annotations = Self::parse_live_annotations(cfg, class, name, diagnostics, facts);
        let annotation_indices = annotations
            .iter()
            .enumerate()
            .map(|(index, annotation)| (annotation.name.as_py().to_owned(), index))
            .collect::<rustc_hash::FxHashMap<_, _>>();
        let mut used_property_annotation_owners = rustc_hash::FxHashMap::default();

        // Extract the list of all attribute names in the module.
        let attr_names = class
            .dir()?
            .iter()
            .map(|attr_name| {
                let attr_name = attr_name.to_string();
                Ident::try_from_py(&attr_name, || {
                    format!("class '{name}' __dir__ returned an empty attribute name")
                })
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .unique()
            .collect_vec();
        let dir_names = attr_names
            .iter()
            .map(|name| name.as_py().to_owned())
            .collect::<rustc_hash::FxHashSet<_>>();
        let getattr_static = crate::runtime_sentinels::inspect_getattr_static(py).ok();

        for attr_name in attr_names {
            // `__init__`/`__call__` are always kept (they seed the constructor and the
            // callable protocol) even though their leading underscore fails the name check;
            // every other attribute rejected by name alone is dropped before dynamic access.
            let is_constructor_or_callable = ["__init__", "__call__"].contains(&attr_name.as_py());
            if !is_constructor_or_callable && !cfg.is_name_allowed(&attr_name) {
                if let Some(selection) = facts.selection_mut() {
                    selection.record_blocked(
                        name.join(&attr_name.clone().into()),
                        crate::selection::acquisition::BlockedKind::Disabled,
                        DescendantScope::Exact,
                    );
                }
                continue;
            }

            // Resolve the raw member without invoking the target metaclass first. A value
            // whose type has no `__get__` cannot change under class descriptor binding and
            // is safe to parse directly. Descriptors (and any uncertain/static-miss case)
            // retain real class access so staticmethod/classmethod/partialmethod and custom
            // descriptor semantics remain unchanged.
            let static_attr = getattr_static
                .as_ref()
                .and_then(|getattr_static| getattr_static.call1((class, attr_name.as_py())).ok());
            let attr = match static_attr {
                Some(static_attr)
                    if getattr_static.as_ref().is_some_and(|getattr_static| {
                        !Self::raw_class_member_requires_binding(py, getattr_static, &static_attr)
                    }) =>
                {
                    Ok(static_attr)
                }
                _ => class.getattr(attr_name.as_py()),
            };
            let Ok(attr) = attr else {
                let attr_name_full = name.join(&attr_name.clone().into());
                if let Some(selection) = facts.selection_mut() {
                    selection.record_blocked(
                        attr_name_full.clone(),
                        crate::selection::acquisition::BlockedKind::Unacquired,
                        DescendantScope::Exact,
                    );
                }
                crate::report::warn(
                    diagnostics,
                    "class_attribute_inaccessible",
                    attr_name_full.to_py(),
                    format!(
                        "Cannot get attribute '{attr_name}' of '{name}' even though it is listed in its `__dir__`. Bindings will not be generated.",
                    ),
                );
                continue;
            };
            let declared_annotation = annotation_indices
                .get(attr_name.as_py())
                .map(|index| &annotations[*index]);

            let attr_type = attr.get_type();
            let attr_module =
                crate::syntax::module::live_attribute_module_path(py, &attr, &attr_type, name)?;
            let runtime_variant = AttributeVariant::determine(
                py,
                &attr,
                &attr_type,
                &attr_module,
                name,
                ImportClassification::IgnoreImports,
            )?;
            let attr_name_full = name.join(&attr_name.clone().into());
            let partialmethod_type = matches!(
                runtime_variant,
                AttributeVariant::Function | AttributeVariant::Method | AttributeVariant::Closure
            )
            .then(|| {
                Self::exact_raw_partialmethod_type(py, class, &attr_name, &attr, runtime_variant)
            })
            .flatten();
            let annotation_order = declared_annotation.and_then(|annotation| {
                Self::annotation_runtime_order(class, attr_name.as_py(), &annotation.owner)
            });
            let runtime_is_callable = matches!(
                runtime_variant,
                AttributeVariant::Function | AttributeVariant::Method
            ) || partialmethod_type.is_some();
            if declared_annotation.is_some_and(|annotation| !annotation.is_instance_field) {
                let runtime_is_property_object =
                    matches!(runtime_variant, AttributeVariant::Property)
                        && Property::is_python_property_object(&attr);
                // ClassVar/InitVar/KW_ONLY are declaration metadata, not runtime
                // attributes. A callable or real property still visible through the MRO
                // therefore remains an instance API even when the pseudo annotation is
                // declared on a nearer subclass. (`None` means ownership could not be
                // established, so retain the conservative skip.)
                let runtime_override_wins = annotation_order.is_some()
                    && (runtime_is_callable || runtime_is_property_object);
                if !runtime_override_wins {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Exact,
                        );
                    }
                    continue;
                }
            }
            let annotation_declares_effective_field = declared_annotation
                .is_some_and(|annotation| annotation.is_instance_field)
                && match annotation_order {
                    Some(std::cmp::Ordering::Less) => true,
                    Some(std::cmp::Ordering::Equal) => {
                        !runtime_is_callable
                            || declared_annotation.is_some_and(|annotation| {
                                Self::is_exact_dataclass_field(
                                    class,
                                    &annotation.owner,
                                    attr_name.as_py(),
                                )
                            })
                    }
                    Some(std::cmp::Ordering::Greater) | None => false,
                };

            if !is_constructor_or_callable
                && !annotation_declares_effective_field
                && !cfg.is_module_allowed(&attr_module)
            {
                if let Some(selection) = facts.selection_mut() {
                    selection.record_blocked(
                        attr_name_full.clone(),
                        crate::selection::acquisition::BlockedKind::Disabled,
                        DescendantScope::Exact,
                    );
                    if !attr_module.is_empty() {
                        selection.record_blocked(
                            attr_module.clone(),
                            crate::selection::acquisition::BlockedKind::Disabled,
                            DescendantScope::Subtree,
                        );
                    }
                }
                continue;
            }

            // An own instance-field declaration is authoritative over the class/default
            // value's runtime category. This matters for dataclass fields whose default is
            // a function/class/module and for fields shadowing an inherited callable:
            // the generated `__init__` stores an ordinary instance value even though
            // `getattr(Class, name)` still sees the callable descriptor/default.
            let variant = if annotation_declares_effective_field && !is_constructor_or_callable {
                AttributeVariant::Property
            } else if partialmethod_type.is_some() {
                // `partialmethod` applies the descriptor protocol before returning the
                // class attribute. Static/class sources therefore appear here as an
                // exact `functools.partial`, normally classified as a class closure and
                // dropped. Exact raw-descriptor evidence proves this partial is instead
                // a real class API method; arbitrary partial-valued class attributes
                // remain unsupported closures.
                AttributeVariant::Method
            } else {
                runtime_variant
            };
            match variant {
                AttributeVariant::Import => {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Exact,
                        );
                    }
                    crate::report::warn(
                        diagnostics,
                        "class_import_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Imports in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::Module => {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Subtree,
                        );
                    }
                    crate::report::warn(
                        diagnostics,
                        "class_submodule_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Submodules in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated.",
                        ),
                    );
                }
                AttributeVariant::Class => {
                    if facts.nested_classes_enabled() {
                        let class_owner = class
                            .getattr(pyo3::intern!(py, "__qualname__"))?
                            .to_string();
                        let class_module = crate::syntax::module::live_attribute_module_path(
                            py,
                            class.as_any(),
                            &class.get_type(),
                            name,
                        )?;
                        let child_qualname =
                            attr.getattr(pyo3::intern!(py, "__qualname__"))?.to_string();
                        let own_class_dict = class
                            .getattr(pyo3::intern!(py, "__dict__"))?
                            .contains(attr_name.as_py())?;
                        if !own_class_dict {
                            // Inherited nested classes are Python attributes already. Their
                            // wrapper identity remains the declaring base's canonical path.
                            continue;
                        }
                        if attr_module == class_module
                            && child_qualname == format!("{}.{}", class_owner, attr_name.as_py())
                            && !child_qualname.contains("<locals>")
                        {
                            let nested_name = name.join(&attr_name.clone().into());
                            crate::live_operation::observe_capture_definition(
                                &attr,
                                &nested_name,
                                crate::live_operation::DefinitionOwner::ClassDefinition,
                                facts,
                            );
                            facts.declare_type(
                                nested_name.to_py(),
                                crate::annotation::TypeDeclarationKind::Nominal,
                            );
                            let nested = Self::parse(
                                cfg,
                                attr.cast::<pyo3::types::PyType>()
                                    .expect("the attribute is known to be a class"),
                                nested_name,
                                diagnostics,
                                facts,
                                nested_classes,
                            )?;
                            nested_classes.push(nested);
                            continue;
                        }
                    }
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Subtree,
                        );
                    }
                    crate::report::warn(
                        diagnostics,
                        "class_subclass_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Subclasses in classes are not supported: '{name}.{attr_name}'. Bindings will not be generated.",
                        ),
                    );
                }
                AttributeVariant::Function | AttributeVariant::Method => {
                    let method = Function::parse_with_owner(
                        cfg,
                        &attr,
                        attr_name_full,
                        FunctionType::Method {
                            class_path: name.clone(),
                            typ: partialmethod_type.clone().unwrap_or_else(|| {
                                match attr_name.as_py() {
                                    "__init__" => MethodType::Constructor,
                                    "__call__" => MethodType::Callable,
                                    _ => MethodType::Unknown,
                                }
                            }),
                        },
                        class,
                        diagnostics,
                        facts,
                    )?;
                    methods.push(method);
                }
                AttributeVariant::Closure => {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Exact,
                        );
                    }
                    crate::report::warn(
                        diagnostics,
                        "class_closure_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "Closures are not supported in classes: '{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::TypeVar => {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            attr_name_full.clone(),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Exact,
                        );
                    }
                    crate::report::warn(
                        diagnostics,
                        "class_type_var_skipped",
                        attr_name_full.to_py(),
                        format!(
                            "TypeVars are not supported in classes: '{attr_name}'. Bindings will not be generated."
                        ),
                    );
                }
                AttributeVariant::Property => {
                    let parsed_property = Property::parse_with_live_annotation(
                        cfg,
                        &attr,
                        attr_name_full,
                        PropertyOwner::Class,
                        declared_annotation.map(|annotation| &annotation.annotation),
                        diagnostics,
                        facts,
                    )?;
                    let mut property = parsed_property.property;
                    let mut observations = parsed_property.observations;
                    let assignment_permission =
                        Self::instance_assignment_permission(py, class, attr_name.as_py());
                    // A Python `property` object's getter/setter signatures are the
                    // authoritative annotations. Plain annotated values and slot/member
                    // descriptors have no such accessor signatures, so use the owning
                    // class's declaration instead of the descriptor/value object's type.
                    let has_property_accessor = Property::is_python_property_object(&attr);
                    if parsed_property.used_declared_annotation {
                        if let Some(annotation) = declared_annotation {
                            used_property_annotation_owners
                                .insert(attr_name.as_py().to_owned(), annotation.owner.clone());
                        }
                    }
                    if !has_property_accessor {
                        if let Some(annotation) = declared_annotation {
                            // A class annotation makes a plain class/default value an
                            // instance field, but cannot make an inherited readonly data
                            // descriptor writable: data descriptors take precedence over
                            // the instance dictionary during assignment. Writable slots
                            // retain the mutability already proven by `Property::parse`.
                            let allow_instance_assignment =
                                Self::annotated_field_is_mutable(py, class, attr_name.as_py())
                                    && Self::annotation_allows_instance_assignment(
                                        class,
                                        attr_name.as_py(),
                                    );
                            property.apply_live_annotation(
                                annotation.annotation.clone(),
                                allow_instance_assignment,
                            );
                            observations.getter_origin = PropertyTypeOrigin::ClassDeclaration;
                            observations.setter_origin = PropertyTypeOrigin::ClassDeclaration;
                        }
                    }
                    // Explicit property setters and proven writable slot descriptors are
                    // strong runtime API evidence, so an arbitrary custom `__setattr__`
                    // remains fail-soft (`PyResult` reports any runtime rejection). A
                    // generated frozen-dataclass setter is recognizable, however, and
                    // deterministically rejects exact-class or frozen-field assignment.
                    property.restrict_live_mutability(!matches!(
                        assignment_permission,
                        InstanceAssignmentPermission::Denied
                    ));
                    property.record_annotations(facts, observations);
                    properties.push(property);
                }
            }
        }

        // Plain and dataclass fields may exist only in `__annotations__`: `dir(Class)`
        // does not expose them until an instance receives a value. Add those declarations
        // after ordinary attributes, preserving annotation order while avoiding duplicate
        // accessors for descriptors/default values already handled above.
        for annotation in annotations {
            if !annotation.is_instance_field {
                if !dir_names.contains(annotation.name.as_py()) {
                    if let Some(selection) = facts.selection_mut() {
                        selection.record_blocked(
                            name.join(&annotation.name.clone().into()),
                            crate::selection::acquisition::BlockedKind::Unsupported,
                            DescendantScope::Exact,
                        );
                    }
                }
                continue;
            }
            if dir_names.contains(annotation.name.as_py()) {
                continue;
            }
            used_property_annotation_owners
                .insert(annotation.name.as_py().to_owned(), annotation.owner.clone());
            let is_mutable = Self::annotated_field_is_mutable(py, class, annotation.name.as_py());
            properties.push(Property::from_live_annotation(
                name.join(&annotation.name.into()),
                annotation.annotation,
                is_mutable,
                facts,
            ));
        }

        Ok(AcquiredClassMembers {
            methods,
            properties,
            used_property_annotation_owners,
        })
    }

    fn capture_class_hierarchy(
        cfg: &Config,
        class: &Bound<'_, pyo3::types::PyType>,
        name: &Path,
        methods: &[Function],
        properties: &[Property],
        used_property_annotation_owners: &rustc_hash::FxHashMap<String, Path>,
        facts: &mut AnnotationFacts,
    ) -> Result<ClassHierarchyState> {
        // Direct bases are input identity, not generation scratch: capture them under
        // every config so imported-module fingerprints detect MRO-only changes. The
        // transitive MRO/member-owner data remains deduplication-only.
        let direct_base_classes = Self::capture_live_direct_bases(class, name, facts)?;
        let CapturedHierarchy {
            base_classes: observed_mro,
            member_owners: observed_member_owners,
        } = if cfg.deduplicate_inherited_members || facts.captures_ownership() {
            // Selection and analysis share this existing ownership read. Keep the returned
            // hierarchy in their sidecar while leaving the legacy flat class model unchanged.
            Self::capture_live_hierarchy(
                class,
                methods,
                properties,
                used_property_annotation_owners,
                name,
                facts,
            )?
        } else {
            CapturedHierarchy {
                base_classes: Vec::new(),
                member_owners: Vec::new(),
            }
        };
        let selection_mro = facts.selection().is_some().then(|| observed_mro.clone());
        let selection_owners = facts
            .selection()
            .is_some()
            .then(|| observed_member_owners.clone());
        if cfg.deduplicate_inherited_members || facts.captures_ownership() {
            // Explicit analysis acquisition must not alter the legacy flat class model.
            facts.record_owners(&name.to_py(), &observed_member_owners);
        }
        if let Some(selection) = facts.selection_mut() {
            let owners = selection_owners
                .expect("selection hierarchy owners were not captured")
                .into_iter()
                .collect();
            selection.record_hierarchy(
                name.clone(),
                direct_base_classes.clone(),
                selection_mro.expect("selection hierarchy MRO was not captured"),
                owners,
            );
        }
        let (base_classes, member_owners) = if cfg.deduplicate_inherited_members {
            (observed_mro, observed_member_owners)
        } else {
            // Keep ownership observations outside the legacy flat class model. The sidecar
            // above receives the same result without changing serialized/equality fields.
            (Vec::new(), Vec::new())
        };

        Ok(ClassHierarchyState {
            direct_base_classes,
            base_classes,
            member_owners,
        })
    }

    pub(crate) fn parse(
        cfg: &Config,
        class: &Bound<'_, pyo3::types::PyType>,
        name: Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
        nested_classes: &mut Vec<Self>,
    ) -> Result<Self> {
        let py = class.py();
        let AcquiredClassMembers {
            methods,
            properties,
            used_property_annotation_owners,
        } = Self::acquire_members(cfg, class, &name, diagnostics, facts, nested_classes)?;

        // Extract the docstring of the class
        let docstring = {
            let docstring = class.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        let ClassHierarchyState {
            direct_base_classes,
            base_classes,
            member_owners,
        } = Self::capture_class_hierarchy(
            cfg,
            class,
            &name,
            &methods,
            &properties,
            &used_property_annotation_owners,
            facts,
        )?;

        Ok(Self {
            name,
            direct_base_classes,
            effective_direct_base_classes: None,
            base_classes,
            member_owners,
            nested_rust_segments: None,
            nested_python_module: None,
            methods,
            properties,
            docstring,
            // Set by normalized live-inheritance planning once the full class set is known.
            is_dedup_participant: false,
        })
    }

    /// Whether class access may transform a raw member through the descriptor protocol.
    ///
    /// Inspect the raw value's type statically as well: a user-defined metaclass for that
    /// type must not turn this safety check into another dynamic callback. Any lookup error
    /// other than an ordinary missing `__get__` is treated conservatively as requiring real
    /// class access.
    fn raw_class_member_requires_binding(
        py: Python<'_>,
        getattr_static: &Bound<'_, PyAny>,
        raw_attr: &Bound<'_, PyAny>,
    ) -> bool {
        let raw_type = raw_attr.get_type();
        match getattr_static.call1((&raw_type, pyo3::intern!(py, "__get__"))) {
            Err(error) if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => false,
            Ok(_) | Err(_) => true,
        }
    }

    /// Method binding declared by an exact raw `functools.partialmethod` descriptor.
    ///
    /// Attribute access erases the descriptor for static/class sources and yields an
    /// ordinary `functools.partial`; classification must therefore consult the raw class
    /// member. Requiring exact descriptor-type identity keeps arbitrary partial-valued
    /// class attributes, and partialmethod subclasses with custom semantics, out of this
    /// method-only path.
    fn exact_raw_partialmethod_type(
        py: Python<'_>,
        class: &Bound<'_, pyo3::types::PyType>,
        attr_name: &Ident,
        bound_attr: &Bound<'_, PyAny>,
        runtime_variant: AttributeVariant,
    ) -> Option<MethodType> {
        let raw = crate::runtime_sentinels::inspect_getattr_static(py)
            .ok()?
            .call1((class, attr_name.as_py()))
            .ok()?;
        if !AttributeVariant::is_exact_functools_partialmethod(py, &raw).ok()? {
            return None;
        }

        // Ordinary instance partialmethods expose a helper function on the class.
        // Static/class sources instead expose an exact `functools.partial` whose
        // captured callable is respectively unbound or genuinely bound to the class.
        // Inspect the result of Python's real descriptor binding, avoiding mutable
        // `builtins.staticmethod`/`builtins.classmethod` names and user-spoofable
        // descriptor type metadata.
        match runtime_variant {
            AttributeVariant::Function | AttributeVariant::Method => {
                Some(MethodType::InstanceMethod)
            }
            AttributeVariant::Closure
                if AttributeVariant::is_exact_functools_partial(py, bound_attr).ok()? =>
            {
                let source = bound_attr.getattr(pyo3::intern!(py, "func")).ok()?;
                Some(
                    if Function::exact_bound_method_function(&source).is_some() {
                        MethodType::ClassMethod
                    } else {
                        MethodType::StaticMethod
                    },
                )
            }
            _ => None,
        }
    }

    /// Construct a [`Class`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings: no `dir()`,
    /// `getattr()`, or `AttributeVariant::determine()`.
    pub(crate) fn from_ir(
        cfg: &Config,
        ir: &crate::schema::ClassIr,
        diagnostics: &mut Vec<DomainDiagnostic>,
        local_annotation_types: &crate::syntax::IrAnnotationTypes,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let base_classes: Vec<Path> = ir
            .base_classes
            .iter()
            .map(|base| Path::from_py(base))
            .collect();
        let methods = ir
            .methods
            .iter()
            .map(|method| {
                let typ = FunctionType::from_ir_kind(&method.kind, Some(&name));
                let function = Function::from_ir(
                    cfg,
                    method,
                    typ,
                    diagnostics,
                    local_annotation_types,
                    facts,
                )?;
                function.retain_selected_ir_observation(&name, facts);
                Ok(function)
            })
            .collect::<Result<Vec<_>>>()?;
        let properties = ir
            .properties
            .iter()
            .map(|property| {
                Property::from_ir(
                    cfg,
                    property,
                    PropertyOwner::Class,
                    &name,
                    local_annotation_types,
                    facts,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let docstring = ir.docstring.clone();

        Ok(Self {
            name,
            direct_base_classes: base_classes.clone(),
            effective_direct_base_classes: None,
            base_classes,
            member_owners: Vec::new(),
            nested_rust_segments: None,
            nested_python_module: None,
            methods,
            properties,
            docstring,
            // Unused on the external-IR path (it uses the deduplicated model unconditionally).
            is_dedup_participant: false,
        })
    }
}
