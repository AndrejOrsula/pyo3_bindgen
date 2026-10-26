//! Live class annotations: annotated and dataclass attributes, their runtime order, and
//! the instance-assignment permission that decides property setters.

use super::{Class, InstanceAssignmentPermission, LiveClassAnnotation};
use crate::Config;
use crate::annotation::{
    AnnotationFacts, AnnotationObservation, AnnotationOutcome, ClassAnnotationIssue,
    ClassFieldObservation,
};
use crate::planning::Type;
use crate::report::DomainDiagnostic;
use crate::syntax::{Function, Ident, Path};
use pyo3::prelude::*;

struct ClassAnnotationEntries<'a, 'py> {
    cfg: &'a Config,
    py: Python<'py>,
    class_name: &'a Path,
    owner_path: Path,
    is_dataclass: bool,
    items: Bound<'py, pyo3::types::PyIterator>,
    annotation_module: Option<String>,
    annotation_globals: Option<Bound<'py, pyo3::types::PyDict>>,
    diagnostics: &'a mut Vec<DomainDiagnostic>,
    facts: &'a mut AnnotationFacts,
    annotations: &'a mut Vec<LiveClassAnnotation>,
    seen: &'a mut rustc_hash::FxHashSet<String>,
}

struct ClassAnnotationSource<'py> {
    owner_path: Path,
    is_dataclass: bool,
    items: Bound<'py, pyo3::types::PyIterator>,
    annotation_module: Option<String>,
    annotation_globals: Option<Bound<'py, pyo3::types::PyDict>>,
}

impl Class {
    pub(super) fn parse_live_annotations(
        cfg: &Config,
        class: &Bound<'_, pyo3::types::PyType>,
        class_name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Vec<LiveClassAnnotation> {
        let py = class.py();
        let Ok(mro) = class
            .getattr(pyo3::intern!(py, "__mro__"))
            .and_then(|mro| mro.try_iter())
        else {
            facts.class_annotation_failure(
                class_name.to_py(),
                class_name.to_py(),
                ClassAnnotationIssue::HierarchyUnavailable,
            );
            if let Some(selection) = facts.selection_mut() {
                selection.mark_hierarchy_incomplete(class_name.clone());
            }
            return Vec::new();
        };

        let mut annotations = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        // `__annotations__` itself is deliberately not inherited on modern Python.
        // Walk the MRO nearest-first so a subclass declaration shadows its base, while
        // annotation-only base fields (which `dir(Subclass)` omits) remain reachable on
        // flat wrappers as well as deduplicated ones.
        for owner in mro {
            let Ok(owner) = owner else {
                Self::capture_hierarchy_issue(
                    facts,
                    class_name,
                    class_name,
                    ClassAnnotationIssue::HierarchyUnavailable,
                );
                continue;
            };
            let Some(annotation_source) =
                Self::acquire_annotation_owner(py, &owner, class_name, diagnostics, facts)
            else {
                continue;
            };
            let ClassAnnotationSource {
                owner_path,
                is_dataclass,
                items,
                annotation_module,
                annotation_globals,
            } = annotation_source;
            Self::lower_annotation_entries(ClassAnnotationEntries {
                cfg,
                py,
                class_name,
                owner_path,
                is_dataclass,
                items,
                annotation_module,
                annotation_globals,
                diagnostics,
                facts,
                annotations: &mut annotations,
                seen: &mut seen,
            });
        }
        annotations
    }

    fn acquire_annotation_owner<'py>(
        py: Python<'py>,
        owner: &Bound<'py, PyAny>,
        class_name: &Path,
        diagnostics: &mut Vec<DomainDiagnostic>,
        facts: &mut AnnotationFacts,
    ) -> Option<ClassAnnotationSource<'py>> {
        let owner_path =
            Self::canonical_live_class_path(owner).unwrap_or_else(|| class_name.clone());
        let Ok(class_dict) = owner.getattr(pyo3::intern!(py, "__dict__")) else {
            facts.class_annotation_failure(
                class_name.to_py(),
                owner_path.to_py(),
                ClassAnnotationIssue::OwnerDictionaryUnavailable,
            );
            return None;
        };
        let is_dataclass = class_dict
            .get_item(pyo3::intern!(py, "__dataclass_fields__"))
            .is_ok();
        // Under PEP 649 the public STRING path must be tried *first*. Reading
        // `__annotations__` on 3.14 requests VALUE format and may execute annotation
        // metadata before the generator can inspect it; guarding `annotationlib` behind
        // that read failing would make the requested path unreachable. STRING preserves
        // textual annotations, but public introspection may still execute metadata while
        // producing those strings. `Function::inspect_signature` already requests STRING
        // for callables.
        let raw_annotations = if py.version_info() >= (3, 14) {
            let lazy_annotations = (|| {
                let kwargs = pyo3::types::PyDict::new(py);
                kwargs.set_item(
                    pyo3::intern!(py, "format"),
                    Function::annotationlib_string_format(py)?,
                )?;
                crate::runtime_sentinels::attr(
                    py,
                    crate::runtime_sentinels::StdlibModule::Annotationlib,
                    "get_annotations",
                )?
                .call((&owner,), Some(&kwargs))
            })();
            if let Ok(annotations) = lazy_annotations {
                annotations
            } else {
                facts.class_annotation_failure(
                    class_name.to_py(),
                    owner_path.to_py(),
                    ClassAnnotationIssue::DeferredAnnotationsUnreadable,
                );
                crate::report::warn(
                    diagnostics,
                    "class_annotations_unreadable",
                    owner_path.to_py(),
                    format!(
                        "Class '{owner_path}' has unreadable deferred annotations. \
                                 Its annotated fields will not be generated for \
                                 '{class_name}'."
                    ),
                );
                return None;
            }
        } else {
            match class_dict.get_item(pyo3::intern!(py, "__annotations__")) {
                Ok(raw_annotations) => raw_annotations,
                Err(error)
                    if facts.nested_classes_enabled()
                        && error.is_instance_of::<pyo3::exceptions::PyKeyError>(py) =>
                {
                    // An absent own annotation entry is a known empty declaration set,
                    // not incomplete source discovery. Nested classes make this common
                    // while walking each class's MRO.
                    pyo3::types::PyDict::new(py).into_any()
                }
                Err(_) => {
                    facts.class_annotation_failure(
                        class_name.to_py(),
                        owner_path.to_py(),
                        ClassAnnotationIssue::DeclarationsUnavailable,
                    );
                    return None;
                }
            }
        };
        let Ok(items) = raw_annotations
            .call_method0(pyo3::intern!(py, "items"))
            .and_then(|items| items.try_iter())
        else {
            facts.class_annotation_failure(
                class_name.to_py(),
                owner_path.to_py(),
                ClassAnnotationIssue::MappingUnreadable,
            );
            crate::report::warn(
                diagnostics,
                "class_annotations_unreadable",
                owner_path.to_py(),
                format!(
                    "Class '{owner_path}' has an unreadable `__annotations__` mapping. \
                         Its annotated fields will not be generated for '{class_name}'."
                ),
            );
            return None;
        };
        let annotation_module = Self::live_class_module(owner);
        let annotation_globals = annotation_module
            .as_deref()
            .and_then(|module| Self::live_class_globals(py, module));
        Some(ClassAnnotationSource {
            owner_path,
            is_dataclass,
            items,
            annotation_module,
            annotation_globals,
        })
    }

    fn lower_annotation_entries(context: ClassAnnotationEntries<'_, '_>) {
        let ClassAnnotationEntries {
            cfg,
            py,
            class_name,
            owner_path,
            is_dataclass,
            items,
            annotation_module,
            annotation_globals,
            diagnostics,
            facts,
            annotations,
            seen,
        } = context;
        for item in items {
            let Ok(item) = item else {
                facts.class_annotation_failure(
                    class_name.to_py(),
                    owner_path.to_py(),
                    ClassAnnotationIssue::EntryUnreadable,
                );
                crate::report::warn(
                    diagnostics,
                    "class_annotation_unreadable",
                    owner_path.to_py(),
                    format!(
                        "Class '{owner_path}' yielded an unreadable annotation entry. \
                         The entry was skipped."
                    ),
                );
                continue;
            };
            let Ok((raw_name, annotation)) = item.extract::<(String, Py<PyAny>)>() else {
                facts.class_annotation_failure(
                    class_name.to_py(),
                    owner_path.to_py(),
                    ClassAnnotationIssue::EntryUnreadable,
                );
                crate::report::warn(
                    diagnostics,
                    "class_annotation_unreadable",
                    owner_path.to_py(),
                    format!(
                        "Class '{owner_path}' has an annotation entry without a string name. \
                         The entry was skipped."
                    ),
                );
                continue;
            };
            let Ok(name) = Ident::try_from_py(&raw_name, || {
                format!("class '{owner_path}' has an empty annotation name")
            }) else {
                facts.class_annotation_failure(
                    class_name.to_py(),
                    owner_path.to_py(),
                    ClassAnnotationIssue::NameInvalid,
                );
                crate::report::warn(
                    diagnostics,
                    "class_annotation_name_invalid",
                    owner_path.to_py(),
                    format!(
                        "Class '{owner_path}' has an empty annotation name. The entry was skipped."
                    ),
                );
                continue;
            };
            if !seen.insert(raw_name) {
                continue;
            }
            if !cfg.is_name_allowed(&name) {
                if let Some(selection) = facts.selection_mut() {
                    selection.record_blocked(
                        class_name.join(&name.clone().into()),
                        crate::selection::acquisition::BlockedKind::Disabled,
                        crate::selection::acquisition::DescendantScope::Exact,
                    );
                }
                continue;
            }

            let annotation = annotation.bind(py);
            let is_instance_field = !Self::is_non_instance_annotation(
                py,
                annotation,
                annotation_globals.as_ref(),
                is_dataclass,
            );
            let (form, spelling) = Function::annotation_form(annotation);
            let typed_numpy_spelling = Function::typed_numpy_annotation_spelling(
                annotation,
                annotation_globals.as_ref(),
                facts.typed_numpy_normalization(),
            );
            let (literal_union_spelling, literal_union_fallback) =
                Function::literal_union_annotation_spelling(
                    annotation,
                    annotation_globals.as_ref(),
                    facts.literal_union_normalization(),
                );
            let mut outcome = AnnotationOutcome::NotLowered;
            let mut parse_facts = crate::annotation::ParseFacts::default();
            let annotation = if is_instance_field {
                match Function::parse_live_annotation_with_typed_numpy(
                    annotation.clone(),
                    annotation_globals.as_ref(),
                    &mut parse_facts,
                    facts.typed_numpy_normalization(),
                ) {
                    Ok(annotation) => {
                        outcome = if matches!(annotation, Type::Unknown) {
                            AnnotationOutcome::Unmapped
                        } else {
                            AnnotationOutcome::Parsed
                        };
                        annotation
                    }
                    Err(error) => {
                        parse_facts = crate::annotation::ParseFacts::default();
                        outcome = AnnotationOutcome::ParseFailed;
                        let field_name = class_name.join(&name.clone().into());
                        crate::report::warn(
                            diagnostics,
                            "class_annotation_parse_fallback",
                            field_name.to_py(),
                            format!(
                                "Class field annotation '{field_name}' could not be parsed: \
                                 {error}. Falling back to an untyped Python object."
                            ),
                        );
                        Type::Unknown
                    }
                }
            } else {
                Type::Unknown
            };
            let field_path = class_name.join(&name.clone().into()).to_py();
            facts.insert_class_field(
                field_path.clone(),
                ClassFieldObservation {
                    source_member: owner_path.join(&name.clone().into()).to_py(),
                    annotation: AnnotationObservation::Declared {
                        form,
                        spelling,
                        typed_numpy_spelling,
                        literal_union_spelling,
                        literal_union_fallback,
                        outcome,
                        parse_facts,
                    },
                    is_instance_field,
                },
            );
            facts.record_class_field_module(
                field_path,
                annotation_module.as_deref().map(Path::from_py),
            );
            annotations.push(LiveClassAnnotation {
                name,
                annotation,
                is_instance_field,
                owner: owner_path.clone(),
            });
        }
    }

    fn live_class_module(class: &Bound<'_, PyAny>) -> Option<String> {
        class
            .getattr(pyo3::intern!(class.py(), "__module__"))
            .ok()?
            .extract::<String>()
            .ok()
    }

    fn live_class_globals<'py>(
        py: Python<'py>,
        module_name: &str,
    ) -> Option<Bound<'py, pyo3::types::PyDict>> {
        let modules = py
            .import(pyo3::intern!(py, "sys"))
            .ok()?
            .getattr(pyo3::intern!(py, "modules"))
            .ok()?
            .cast_into::<pyo3::types::PyDict>()
            .ok()?;
        let module = modules
            .get_item(module_name)
            .ok()
            .flatten()?
            .cast_into::<PyModule>()
            .ok()?;
        Some(PyModuleMethods::dict(&module))
    }

    fn is_non_instance_annotation(
        py: Python<'_>,
        annotation: &Bound<'_, PyAny>,
        globals: Option<&Bound<'_, pyo3::types::PyDict>>,
        is_dataclass: bool,
    ) -> bool {
        use crate::runtime_sentinels::{self, StdlibModule};

        let class_var = runtime_sentinels::attr(py, StdlibModule::Typing, "ClassVar").ok();
        let init_var = runtime_sentinels::attr(py, StdlibModule::Dataclasses, "InitVar").ok();
        let kw_only = runtime_sentinels::optional_attr(py, StdlibModule::Dataclasses, "KW_ONLY")
            .ok()
            .flatten();

        if let Ok(value) = annotation.extract::<String>() {
            let Some(head) = Self::textual_annotation_head(&value) else {
                return false;
            };
            let is_class_var = |value: &Bound<'_, PyAny>| {
                class_var.as_ref().is_some_and(|class_var| {
                    value.is(class_var)
                        || value
                            .getattr(pyo3::intern!(py, "__origin__"))
                            .is_ok_and(|origin| origin.is(class_var))
                })
            };
            let is_init_var = |value: &Bound<'_, PyAny>| {
                init_var.as_ref().is_some_and(|init_var| {
                    value.is(init_var) || value.is_instance(init_var).unwrap_or(false)
                })
            };
            if let Some(binding) =
                globals.and_then(|globals| Self::resolve_textual_annotation_binding(globals, &head))
            {
                return is_class_var(&binding)
                    || (is_dataclass
                        && (is_init_var(&binding)
                            || kw_only
                                .as_ref()
                                .is_some_and(|sentinel| binding.is(sentinel))));
            }
            // With globals available, a missing or shadowed binding is not proven to be
            // a pseudo-field. This also prevents a local `typing` object from making the
            // textual spelling `typing.ClassVar[...]` disappear from the instance API.
            if globals.is_some() {
                return false;
            }
            // When no globals dictionary is available, retain conventional spellings as
            // a best-effort fallback.
            return matches!(
                head.as_str(),
                "ClassVar" | "typing.ClassVar" | "typing_extensions.ClassVar"
            ) || (is_dataclass
                && matches!(
                    head.as_str(),
                    "InitVar" | "KW_ONLY" | "dataclasses.InitVar" | "dataclasses.KW_ONLY"
                ));
        }

        let is_class_var = class_var.as_ref().is_some_and(|class_var| {
            annotation.is(class_var)
                || annotation
                    .getattr(pyo3::intern!(py, "__origin__"))
                    .is_ok_and(|origin| origin.is(class_var))
        });
        let is_init_var = init_var.as_ref().is_some_and(|init_var| {
            annotation.is(init_var) || annotation.is_instance(init_var).unwrap_or(false)
        });
        is_class_var
            || (is_dataclass
                && (is_init_var
                    || kw_only
                        .as_ref()
                        .is_some_and(|kw_only| annotation.is(kw_only))))
    }

    /// Resolve an annotation head through exact module dictionaries only.
    ///
    /// This recognizes imported aliases such as `t.ClassVar` and `dc.InitVar` without
    /// executing user-controlled `__getattr__` hooks. Every resolved value is still
    /// checked by identity against the canonical sentinel by the caller.
    fn resolve_textual_annotation_binding<'py>(
        globals: &Bound<'py, pyo3::types::PyDict>,
        head: &str,
    ) -> Option<Bound<'py, PyAny>> {
        let mut components = head.split('.');
        let root = components.next()?;
        if root.is_empty() {
            return None;
        }
        let mut binding = globals.get_item(root).ok().flatten()?;
        for component in components {
            if component.is_empty() {
                return None;
            }
            let module = binding.cast_into::<PyModule>().ok()?;
            binding = PyModuleMethods::dict(&module)
                .get_item(component)
                .ok()
                .flatten()?;
        }
        Some(binding)
    }

    fn textual_annotation_head(value: &str) -> Option<String> {
        let mut value = value.trim();
        while value.len() >= 2 {
            let bytes = value.as_bytes();
            if !matches!(
                (bytes.first(), bytes.last()),
                (Some(b'\''), Some(b'\'')) | (Some(b'"'), Some(b'"'))
            ) {
                break;
            }
            value = value[1..value.len() - 1].trim();
        }
        let compact = value
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        if compact.is_empty() {
            return None;
        }
        if let Some((head, tail)) = compact.split_once('[') {
            if !tail.ends_with(']') {
                return None;
            }
            (!head.is_empty()).then(|| head.to_owned())
        } else {
            Some(compact)
        }
    }

    pub(super) fn is_exact_dataclass_field(
        class: &Bound<'_, pyo3::types::PyType>,
        owner_path: &Path,
        name: &str,
    ) -> bool {
        let py = class.py();
        let Ok(mro) = class
            .getattr(pyo3::intern!(py, "__mro__"))
            .and_then(|mro| mro.try_iter())
        else {
            return false;
        };
        mro.filter_map(Result::ok)
            .find(|owner| Self::canonical_live_class_path(owner).as_ref() == Some(owner_path))
            .and_then(|owner| owner.getattr(pyo3::intern!(py, "__dict__")).ok())
            .and_then(|dict| {
                dict.get_item(pyo3::intern!(py, "__dataclass_fields__"))
                    .ok()
            })
            .is_some_and(|fields| fields.contains(name).unwrap_or(false))
    }

    fn exact_frozen_dataclass(py: Python<'_>, class: &Bound<'_, PyAny>) -> bool {
        class
            .getattr(pyo3::intern!(py, "__dict__"))
            .and_then(|dict| dict.get_item(pyo3::intern!(py, "__dataclass_params__")))
            .and_then(|params| params.getattr(pyo3::intern!(py, "frozen")))
            .and_then(|frozen| frozen.is_truthy())
            .unwrap_or(false)
    }

    fn exact_dataclass_instance_field(
        py: Python<'_>,
        class: &Bound<'_, PyAny>,
        name: &str,
    ) -> bool {
        crate::runtime_sentinels::attr(
            py,
            crate::runtime_sentinels::StdlibModule::Dataclasses,
            "fields",
        )
        .and_then(|fields| fields.call1((class,)))
        .and_then(|fields| fields.try_iter())
        .is_ok_and(|fields| {
            fields.filter_map(Result::ok).any(|field| {
                field
                    .getattr(pyo3::intern!(py, "name"))
                    .and_then(|name| name.extract::<String>())
                    .is_ok_and(|field_name| field_name == name)
            })
        })
    }

    /// Classify whether `obj.<name> = value` reaches ordinary assignment.
    ///
    /// `object.__setattr__` is a positive proof. Frozen dataclasses generate a
    /// recognizable chain: an exact frozen class rejects every name, while a subclass
    /// passes only names absent from every frozen base's real instance fields. Multiple
    /// frozen bases are checked until the chain reaches `object.__setattr__`. Arbitrary
    /// custom setters remain unknown because introspection cannot prove their behavior.
    pub(super) fn instance_assignment_permission(
        py: Python<'_>,
        class: &Bound<'_, pyo3::types::PyType>,
        name: &str,
    ) -> InstanceAssignmentPermission {
        let Ok(actual_setattr) = class.getattr(pyo3::intern!(py, "__setattr__")) else {
            return InstanceAssignmentPermission::Unknown;
        };
        let Ok(default_setattr) = py
            .get_type::<PyAny>()
            .getattr(pyo3::intern!(py, "__setattr__"))
        else {
            return InstanceAssignmentPermission::Unknown;
        };
        if actual_setattr.is(&default_setattr) {
            return InstanceAssignmentPermission::Allowed;
        }

        let Ok(mro) = class
            .getattr(pyo3::intern!(py, "__mro__"))
            .and_then(|mro| mro.try_iter())
        else {
            return InstanceAssignmentPermission::Unknown;
        };
        let mut reached_actual = false;
        let owners = mro.filter_map(Result::ok);
        for owner in owners {
            let Ok(owner_dict) = owner.getattr(pyo3::intern!(py, "__dict__")) else {
                continue;
            };
            let Ok(raw_setattr) = owner_dict.get_item(pyo3::intern!(py, "__setattr__")) else {
                continue;
            };
            if !reached_actual {
                if !raw_setattr.is(&actual_setattr) {
                    continue;
                }
                reached_actual = true;
            }
            if raw_setattr.is(&default_setattr) {
                return InstanceAssignmentPermission::Allowed;
            }
            if !Self::exact_frozen_dataclass(py, &owner) {
                return InstanceAssignmentPermission::Unknown;
            }
            if owner.is(class) || Self::exact_dataclass_instance_field(py, &owner, name) {
                return InstanceAssignmentPermission::Denied;
            }
            // A generated frozen setter delegates non-field names through
            // `super(owner, self).__setattr__`; continue through every later setter.
        }
        InstanceAssignmentPermission::Unknown
    }

    pub(super) fn annotated_field_is_mutable(
        py: Python<'_>,
        class: &Bound<'_, pyo3::types::PyType>,
        name: &str,
    ) -> bool {
        let has_instance_dict = class
            .getattr(pyo3::intern!(py, "__dictoffset__"))
            .and_then(|offset| offset.extract::<isize>())
            .is_ok_and(|offset| offset != 0);
        if !has_instance_dict {
            return false;
        }
        matches!(
            Self::instance_assignment_permission(py, class, name),
            InstanceAssignmentPermission::Allowed
        )
    }

    pub(super) fn annotation_allows_instance_assignment(
        class: &Bound<'_, pyo3::types::PyType>,
        name: &str,
    ) -> bool {
        let py = class.py();
        let Ok(mro) = class
            .getattr(pyo3::intern!(py, "__mro__"))
            .and_then(|mro| mro.try_iter())
        else {
            return false;
        };
        let owners = mro.filter_map(Result::ok);
        for owner in owners {
            let Ok(owner_dict) = owner.getattr(pyo3::intern!(py, "__dict__")) else {
                return false;
            };
            let Ok(raw_attribute) = owner_dict.get_item(name) else {
                continue;
            };
            // Python data descriptors take precedence over the instance dictionary.
            // Inspect the raw MRO entry rather than `getattr(class, name)`: a custom
            // descriptor's `__get__` may otherwise hide the rejecting `__set__`.
            let descriptor_type = raw_attribute.get_type();
            let is_data_descriptor = ["__set__", "__delete__"]
                .iter()
                .any(|method| descriptor_type.hasattr(*method).unwrap_or(true));
            return !is_data_descriptor;
        }
        false
    }

    /// Relative MRO order of the nearest annotation owner and raw runtime-member owner.
    ///
    /// An inherited dataclass/plain field whose default is a function must remain a
    /// field on flat subclass wrappers. Conversely, a subclass method/property that
    /// overrides an older inherited annotation is a real runtime override and keeps its
    /// own classification.
    pub(super) fn annotation_runtime_order(
        class: &Bound<'_, pyo3::types::PyType>,
        name: &str,
        annotation_owner: &Path,
    ) -> Option<std::cmp::Ordering> {
        let py = class.py();
        let Ok(mro) = class
            .getattr(pyo3::intern!(py, "__mro__"))
            .and_then(|mro| mro.try_iter())
        else {
            return None;
        };
        let mut annotation_rank = None;
        let mut runtime_rank = None;
        let mut first_by_path: rustc_hash::FxHashMap<Path, *mut pyo3::ffi::PyObject> =
            rustc_hash::FxHashMap::default();
        let mut ambiguous_paths = rustc_hash::FxHashSet::default();
        let owners = mro.filter_map(Result::ok).enumerate();
        for (rank, owner) in owners {
            if let Some(path) = Self::canonical_live_class_path(&owner) {
                if let Some(first) = first_by_path.get(&path) {
                    if *first != owner.as_ptr() {
                        ambiguous_paths.insert(path.clone());
                    }
                } else {
                    first_by_path.insert(path.clone(), owner.as_ptr());
                }
                if annotation_rank.is_none() && &path == annotation_owner {
                    annotation_rank = Some(rank);
                }
            }
            if runtime_rank.is_none()
                && owner
                    .getattr(pyo3::intern!(py, "__dict__"))
                    .and_then(|dict| dict.contains(name))
                    .unwrap_or(false)
            {
                runtime_rank = Some(rank);
            }
        }
        if ambiguous_paths.contains(annotation_owner) {
            return None;
        }
        match (annotation_rank, runtime_rank) {
            (Some(annotation_rank), Some(runtime_rank)) => Some(annotation_rank.cmp(&runtime_rank)),
            (Some(_), None) => Some(std::cmp::Ordering::Less),
            _ => None,
        }
    }
}
