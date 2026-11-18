//! Live inheritance capture and generation-time hierarchy state: MRO member ownership,
//! ambiguous canonical paths, and deduplicated-model participation.

use super::{CapturedHierarchy, Class};
use crate::Result;
use crate::annotation::{AnnotationFacts, ClassAnnotationIssue};
use crate::syntax::{Function, FunctionType, ImportModeView, MethodType, Path, Property};
use pyo3::ffi::PyObject;
use pyo3::prelude::*;
use pyo3::types::PyType;

impl Class {
    pub(super) fn canonical_live_class_path(typ: &Bound<'_, PyAny>) -> Option<Path> {
        let py = typ.py();
        let module = typ
            .getattr(pyo3::intern!(py, "__module__"))
            .ok()?
            .extract::<String>()
            .ok()?;
        let qualname = typ
            .getattr(pyo3::intern!(py, "__qualname__"))
            .ok()?
            .extract::<String>()
            .ok()?;
        let dotted = if module.is_empty() || module == "builtins" {
            qualname
        } else {
            format!("{module}.{qualname}")
        };
        Path::from_live_metadata(&dotted)
            .ok()
            .filter(|path| !path.is_empty())
    }

    pub(super) fn capture_hierarchy_issue(
        facts: &mut AnnotationFacts,
        class: &Path,
        owner: &Path,
        issue: ClassAnnotationIssue,
    ) {
        if facts.capture().is_some() {
            facts.class_annotation_failure(class.to_py(), owner.to_py(), issue);
        }
        if facts.selection().is_some() {
            facts
                .selection_mut()
                .expect("selection sidecar disappeared during hierarchy capture")
                .mark_hierarchy_incomplete(class.clone());
        }
    }

    /// Canonical live paths identify Rust declarations, so two distinct Python types may
    /// not share one. Keep such paths out of inheritance and ownership facts.
    fn ambiguous_live_paths(
        types: &[Bound<'_, PyAny>],
        class: &Path,
        facts: &mut AnnotationFacts,
    ) -> rustc_hash::FxHashSet<Path> {
        let mut first_by_path: rustc_hash::FxHashMap<Path, *mut PyObject> =
            rustc_hash::FxHashMap::default();
        let mut ambiguous = rustc_hash::FxHashSet::default();
        for typ in types {
            let Some(path) = Self::canonical_live_class_path(typ) else {
                continue;
            };
            facts.record_live_class_identity(class.clone(), path.clone(), typ);
            if let Some(first) = first_by_path.get(&path) {
                if *first != typ.as_ptr() && ambiguous.insert(path.clone()) {
                    Self::capture_hierarchy_issue(
                        facts,
                        class,
                        &path,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                }
            } else {
                first_by_path.insert(path, typ.as_ptr());
            }
        }
        ambiguous
    }

    pub(super) fn capture_live_direct_bases(
        class: &Bound<'_, PyType>,
        name: &Path,
        facts: &mut AnnotationFacts,
    ) -> Result<Vec<Path>> {
        let py = class.py();
        let bases: Vec<Bound<'_, PyAny>> = class
            .getattr(pyo3::intern!(py, "__bases__"))?
            .try_iter()?
            .filter_map(|base| {
                base.inspect_err(|_| {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        name,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                })
                .ok()
            })
            .collect();
        let mut identities = vec![class.as_any().clone()];
        identities.extend(bases.iter().cloned());
        Self::ambiguous_live_paths(&identities, name, facts);
        Ok(bases
            .iter()
            .filter_map(|base| {
                let path = Self::canonical_live_class_path(base);
                if path.is_none() {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        name,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                }
                path
            })
            .collect())
    }

    /// Capture the transitive live class hierarchy for the deduplicated path:
    /// `__mro__` minus the class itself (nearest-first) and, per member, the dotted
    /// `module.qualname` of the effective declaration. For properties, an annotation
    /// actually used by an emitted accessor wins only when its declaration is nearer in
    /// the MRO than the raw runtime owner; otherwise the nearest `__dict__` owner wins.
    /// Normalized live-inheritance planning reconciles these against generated
    /// class names, so out-of-scope ancestors keep their members redeclared.
    ///
    pub(super) fn capture_live_hierarchy(
        class: &Bound<'_, PyType>,
        methods: &[Function],
        properties: &[Property],
        used_property_annotation_owners: &rustc_hash::FxHashMap<String, Path>,
        name: &Path,
        facts: &mut AnnotationFacts,
    ) -> Result<CapturedHierarchy> {
        let py = class.py();

        // Full MRO (nearest-first, includes the class itself at index 0).
        let mro: Vec<Bound<'_, PyAny>> = class
            .getattr(pyo3::intern!(py, "__mro__"))?
            .try_iter()?
            .filter_map(|typ| {
                if typ.is_err() {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        name,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                }
                typ.ok()
            })
            .collect();
        let ambiguous_paths = Self::ambiguous_live_paths(&mro, name, facts);

        // Ancestor closure: the MRO minus the class head.
        let base_classes: Vec<Path> = mro
            .iter()
            .skip(1)
            .filter_map(|typ| {
                let path = Self::canonical_live_class_path(typ);
                if path.is_none() {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        name,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                }
                path.filter(|path| !ambiguous_paths.contains(path))
            })
            .collect();

        // For each MRO class, its canonical path plus the names it owns directly
        // (`__dict__`); a member's owner is then the first MRO class that carries it.
        let mro_dicts: Vec<(Path, rustc_hash::FxHashSet<String>)> = mro
            .iter()
            .filter_map(|typ| {
                let Some(path) = Self::canonical_live_class_path(typ) else {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        name,
                        ClassAnnotationIssue::HierarchyUnavailable,
                    );
                    return None;
                };
                let Ok(keys) = typ
                    .getattr(pyo3::intern!(py, "__dict__"))
                    .and_then(|dict| dict.try_iter())
                else {
                    Self::capture_hierarchy_issue(
                        facts,
                        name,
                        &path,
                        ClassAnnotationIssue::OwnerDictionaryUnavailable,
                    );
                    return None;
                };
                let names = keys
                    .filter_map(|key| {
                        let key = key.and_then(|key| key.extract::<String>()).ok();
                        if key.is_none() {
                            Self::capture_hierarchy_issue(
                                facts,
                                name,
                                &path,
                                ClassAnnotationIssue::OwnerDictionaryUnavailable,
                            );
                        }
                        key
                    })
                    .collect();
                Some((path, names))
            })
            .collect();

        let owner_of = |py_name: &str| -> (Option<Path>, bool) {
            let owner = mro_dicts
                .iter()
                .find(|(_, names)| names.contains(py_name))
                .map(|(path, _)| path);
            match owner {
                Some(path) if ambiguous_paths.contains(path) => (None, true),
                Some(path) => (Some(path.clone()), false),
                None => (None, false),
            }
        };
        let nearest_owner = |runtime_owner: Option<Path>, annotation_owner: Option<Path>| match (
            runtime_owner,
            annotation_owner,
        ) {
            (Some(runtime_owner), Some(annotation_owner)) => {
                let runtime_rank = mro_dicts
                    .iter()
                    .position(|(path, _)| path == &runtime_owner);
                let annotation_rank = mro_dicts
                    .iter()
                    .position(|(path, _)| path == &annotation_owner);
                if annotation_rank
                    .zip(runtime_rank)
                    .is_some_and(|(annotation_rank, runtime_rank)| annotation_rank < runtime_rank)
                {
                    Some(annotation_owner)
                } else {
                    Some(runtime_owner)
                }
            }
            (runtime_owner, annotation_owner) => runtime_owner.or(annotation_owner),
        };
        let mut member_owners: Vec<(String, Path)> = Vec::new();
        for method in methods {
            let py_name = method.name.name().as_py();
            if let (Some(owner), false) = owner_of(py_name) {
                member_owners.push((py_name.to_owned(), owner));
            }
        }
        for property in properties {
            let py_name = property.name.name().as_py();
            let (runtime_owner, ambiguous_runtime_owner) = owner_of(py_name);
            let annotation_owner = used_property_annotation_owners
                .get(py_name)
                .filter(|owner| !ambiguous_paths.contains(*owner))
                .cloned();
            if let Some(owner) = (!ambiguous_runtime_owner)
                .then(|| nearest_owner(runtime_owner, annotation_owner))
                .flatten()
            {
                member_owners.push((py_name.to_owned(), owner));
            }
        }

        Ok(CapturedHierarchy {
            base_classes,
            member_owners,
        })
    }

    /// Keep only generated classes in the captured base hierarchy.
    pub(crate) fn filter_bases(&mut self, class_paths: &rustc_hash::FxHashSet<Path>) {
        self.base_classes.retain(|base| class_paths.contains(base));
    }

    /// Remove globally ambiguous canonical paths from generation-only hierarchy facts.
    /// Keep `direct_base_classes` intact so the source fingerprint still records the
    /// exact live input; the effective list is what live generation emits.
    #[must_use]
    pub(crate) fn sanitize_ambiguous_live_paths(
        &mut self,
        ambiguous: &rustc_hash::FxHashSet<Path>,
    ) -> bool {
        let mut affected = ambiguous.contains(&self.name);
        affected |= self
            .direct_base_classes
            .iter()
            .any(|path| ambiguous.contains(path));
        affected |= self
            .base_classes
            .iter()
            .any(|path| ambiguous.contains(path));
        self.base_classes.retain(|path| !ambiguous.contains(path));
        self.member_owners.retain(|(_, owner)| {
            if ambiguous.contains(owner) {
                affected = true;
                false
            } else {
                true
            }
        });
        let safe_direct = self
            .direct_base_classes
            .iter()
            .filter(|path| !ambiguous.contains(*path))
            .cloned()
            .collect();
        self.effective_direct_base_classes = Some(safe_direct);
        affected
    }

    /// Deduplicated live path, step 2: drop the members reachable through an in-scope
    /// ancestor's `*Methods` supertrait. Called only once this class's whole inheritance
    /// component has been selected for deduplication -- a flat class must keep every
    /// member, since it has no supertrait through which to inherit them.
    pub(crate) fn apply_inheritance_dedup(&mut self) {
        let inherited = self.inherited_member_names();
        self.methods
            .retain(|method| !inherited.contains(method.name.name().as_py()));
        self.properties
            .retain(|property| !inherited.contains(property.name.name().as_py()));
    }

    /// Names of members whose nearest MRO owner is an in-scope ancestor AND that are
    /// carried on a `*Methods` supertrait, so a subclass inherits them rather than
    /// redeclaring them.
    ///
    /// Only instance/callable methods and properties lower to trait items (see
    /// [`crate::syntax::Function::generate`] / [`crate::syntax::Property::generate`]); static methods,
    /// class methods and constructors (`__init__`) lower to INHERENT `impl` items, which
    /// Rust does not inherit across newtypes. Such a member must stay redeclared on the
    /// subclass -- exactly as the flat model does -- or it would be silently uncallable
    /// (e.g. a subclass with no own `__init__` would lose its constructor). Restricting
    /// the drop to trait-carried members is what keeps the partition lossless.
    #[must_use]
    fn inherited_member_names(&self) -> rustc_hash::FxHashSet<String> {
        let ancestors: rustc_hash::FxHashSet<Path> = self.base_classes.iter().cloned().collect();
        let mut trait_carried: rustc_hash::FxHashSet<&str> = self
            .methods
            .iter()
            .filter(|method| {
                matches!(
                    method.typ,
                    FunctionType::Method {
                        typ: MethodType::InstanceMethod | MethodType::Callable,
                        ..
                    }
                )
            })
            .map(|method| method.name.name().as_py())
            .collect();
        for property in &self.properties {
            trait_carried.insert(property.name.name().as_py());
        }
        self.member_owners
            .iter()
            .filter(|(name, owner)| {
                ancestors.contains(owner) && trait_carried.contains(name.as_str())
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Direct + transitive in-scope bases, used to union a class with its ancestors into
    /// one inheritance component.
    #[must_use]
    pub(crate) fn base_class_paths(&self) -> &[Path] {
        &self.base_classes
    }

    /// Deduplicated live path: record whether this class's inheritance component was
    /// selected for deduplication by normalized live-inheritance planning. Every
    /// class in one component shares the same decision -- a deduplicated class cannot
    /// inherit from a flat one -- so the choice is made per component, not per class.
    ///
    pub(crate) fn set_dedup_participant(&mut self, participate: bool) {
        self.is_dedup_participant = participate;
    }

    pub(crate) fn set_effective_direct_bases(&mut self, bases: Vec<Path>) {
        self.effective_direct_base_classes = Some(bases);
    }

    /// Whether this class emits the deduplicated object model (and thus references the
    /// synthetic root trait). Always `false` on the external-IR path, which gates the root
    /// trait on [`crate::Codegen`]'s IR check instead.
    pub(crate) fn is_dedup_participant(&self) -> bool {
        self.is_dedup_participant
    }

    /// Whether this candidate emits the deduplicated model for this class.
    #[must_use]
    pub(crate) fn uses_dedup_model(&self, import_mode: &ImportModeView<'_>) -> bool {
        import_mode.uses_dedup_model()
            && (!import_mode.is_live_deduplicated() || self.is_dedup_participant)
    }
}
