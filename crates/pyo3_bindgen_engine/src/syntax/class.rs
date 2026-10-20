use super::{Function, Ident, ImportMode, Path, Property, SelectedMembers};
use crate::{Config, Result, annotation::AnnotationFacts, planning::Type};

mod acquire;
mod attributes;
#[cfg(test)]
mod forwarder_planning_tests;
mod forwarders;
mod generate;
mod hierarchy;
mod members;
mod root_trait;

pub(crate) use root_trait::{
    COLLECTION_WRAPPER_NAME, PY_TYPE_MARKER_NAME, ROOT_TRAIT_NAME, generate_collection_wrapper,
    generate_root_trait,
};

/// Resolve a base-class [`Path`] to its `<Base>Methods` trait path, relative to the
/// module currently being generated.
///
/// The base type's relative path is looked up in `local_types` (the same map used
/// for all other cross-type resolution); the last segment is suffixed with
/// `Methods`. Returns [`None`] when the base is not in scope (its caller drops it
/// from the supertrait list / ancestor impls with a diagnostic).
pub(super) fn methods_trait_path(
    base: &Path,
    local_types: &super::LocalTypes,
    enum_types: &rustc_hash::FxHashSet<Path>,
) -> Option<syn::Path> {
    // A base that resolves to an enum (or anything that is not a generated class) has
    // no `<Base>Methods` trait; skip it rather than emit a reference to a nonexistent
    // trait.
    if enum_types.contains(base) {
        return None;
    }
    let mut segments = local_types.get(base)?.path.clone();
    let n = segments.len();
    if n == 0 {
        return None;
    }
    // The trait name must be derived from the SANITIZED newtype identifier so it
    // matches the definition site (which emits `<sanitized>Methods`); using the raw
    // Python name here produced a dangling `<Base>Methods` reference for a class whose
    // name was itself sanitized (e.g. `Self` -> `s_Self` -> `s_SelfMethods`).
    let sanitized = super::naming::rust_ident(segments.name(), super::naming::SymbolKind::Class)?;
    segments[n - 1] = Ident::from_rs(&format!("{sanitized}Methods"));
    (&segments).try_into().ok()
}

/// Resolve a base-class [`Path`] to its in-scope **newtype** path, relative to the
/// module currently being generated.
///
/// Unlike [`methods_trait_path`], the last segment is left untouched: this yields the
/// ancestor wrapper struct itself (consumed by the transitive upcast impls).
/// Returns [`None`] when the base is not in scope.
fn newtype_path(
    base: &Path,
    local_types: &super::LocalTypes,
    enum_types: &rustc_hash::FxHashSet<Path>,
) -> Option<syn::Path> {
    // Only a generated class newtype is `#[repr(transparent)]` over `Py<PyAny>`, which
    // is what makes the upcast pointer-retag sound; never emit an unsafe cast to a
    // non-class base (e.g. an enum).
    if enum_types.contains(base) {
        return None;
    }
    // Resolve to the SANITIZED newtype identifier so the reference matches the
    // definition site for a class whose name required sanitization (`Self` -> `s_Self`).
    let mut segments = local_types.get(base)?.path.clone();
    let n = segments.len();
    if n == 0 {
        return None;
    }
    let sanitized = super::naming::rust_ident(segments.name(), super::naming::SymbolKind::Class)?;
    segments[n - 1] = Ident::from_rs(&sanitized.to_string());
    (&segments).try_into().ok()
}

/// The transitive live class hierarchy captured for the deduplicated path:
/// `(base_classes, member_owners)` -- see [`Class::capture_live_hierarchy`].
type CapturedHierarchy = (Vec<Path>, Vec<(String, Path)>);

/// The tokens produced by generating one class's own members.
struct GeneratedMembers {
    /// Inherent `impl` items for members that are not trait methods (e.g. static
    /// methods, constructors, module-owned helpers).
    struct_impl: proc_macro2::TokenStream,
    /// Trait method declarations (and default bodies on the external-IR path).
    method_defs: proc_macro2::TokenStream,
    /// Per-type trait method bodies (the live path; empty under external IR).
    method_impls: proc_macro2::TokenStream,
    /// `(python name, forwarders)` per own member, declaration order. Empty on the
    /// live path.
    forwarders: Vec<(String, Vec<super::Forwarder>)>,
    /// `(Python name, emitted Rust identifier)` for this class's own members, including
    /// inherent constructors/static/class methods whose Rust ident may differ from the
    /// Python name. The origin name is required to distinguish a real override from a
    /// canonically equivalent but distinct inherited member. Empty on the live path.
    resolved_members: Vec<(String, String)>,
    inherent_signatures: Vec<std::rc::Rc<super::common::function_definition::Signature>>,
    trait_signatures: Vec<std::rc::Rc<super::common::function_definition::Signature>>,
}

#[derive(Clone, Copy)]
struct ClassMemberGenerationPolicy<'a> {
    call_builders: bool,
    selected: Option<&'a SelectedMembers>,
    explicit_none: bool,
    annotations: Option<&'a AnnotationFacts>,
    async_adapters: bool,
}

/// Shared class helper entry names. No type lowering or Python access occurs here.
#[derive(Default)]
pub(crate) struct BuilderNames {
    entries: rustc_hash::FxHashMap<(String, String), syn::Ident>,
}

impl BuilderNames {
    pub(crate) fn build(
        cfg: &Config,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        import_mode: &ImportMode,
        annotations: Option<&AnnotationFacts>,
    ) -> Self {
        let mut names = super::naming::NameAllocator::default();
        let mut members = std::collections::BTreeSet::new();
        if cfg.generate_classes {
            let mut classes = all_classes.values().copied().collect::<Vec<_>>();
            classes.sort_unstable_by_key(|class| class.name.to_py());
            let flat_mode = import_mode.with_flat_live_model();
            for class in classes {
                if super::naming::rust_ident(class.name.name(), super::naming::SymbolKind::Class)
                    .is_none()
                {
                    continue;
                }
                let mode = if class.uses_dedup_model(import_mode) {
                    import_mode
                } else {
                    &flat_mode
                };
                let mut scope = class.member_name_allocator(cfg, mode);
                if cfg.generate_functions {
                    for method in &class.methods {
                        method.allocate_names(&mut scope, &mut Vec::new(), mode);
                    }
                }
                members.extend(
                    scope
                        .resolved_members()
                        .into_iter()
                        .map(|(python, rust)| (rust, python)),
                );
                if cfg.generate_properties {
                    for property in &class.properties {
                        property.plan_module_names(&mut scope);
                    }
                }
                if cfg.generate_functions {
                    if let Some(annotations) = annotations {
                        for group in annotations
                            .overload_emission_groups()
                            .iter()
                            .filter(|group| {
                                matches!(
                                    &group.owner,
                                    crate::overload::CallableOwner::Class(owner)
                                        if owner == &class.name.to_py()
                                )
                            })
                        {
                            for overload in &group.signatures {
                                let ident = crate::overload::allocate_overload_name(
                                    &overload.function,
                                    overload.ordinal,
                                    &mut scope,
                                );
                                members.insert((
                                    ident.to_string(),
                                    overload.function.name.name().as_py().to_owned(),
                                ));
                            }
                        }
                    }
                }
                names.reserve_allocator(&scope);
            }
        }
        let entries = members
            .into_iter()
            .map(|key| {
                let stem = key.0.strip_prefix("r#").unwrap_or(&key.0);
                let entry = names.allocate(&format!("{stem}_builder"));
                (key, entry)
            })
            .collect();
        Self { entries }
    }

    fn entry(
        &self,
        signature: &super::common::function_definition::Signature,
    ) -> Result<&syn::Ident> {
        self.entries
            .get(&(
                signature.ident.to_string(),
                signature.member.name().as_py().to_owned(),
            ))
            .ok_or_else(|| {
                crate::PyBindgenError::CodegenError(format!(
                    "call-builder name plan has no entry for '{}' ({})",
                    signature.member, signature.ident
                ))
            })
    }
}

/// Candidate-local, token-free selection facts for inherited callable names.
/// Name allocation and fallible signature lowering remain at their emission sites.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct InheritedMemberPlan {
    collisions: Vec<InheritedMemberCollision>,
    winners: rustc_hash::FxHashMap<Path, rustc_hash::FxHashSet<String>>,
}

#[derive(Debug, PartialEq, Eq)]
struct InheritedMemberCollision {
    name: String,
    winner: Path,
    declarer_count: usize,
}

impl InheritedMemberPlan {
    #[cfg(test)]
    pub(crate) fn build(class: &Class, all_classes: &rustc_hash::FxHashMap<Path, &Class>) -> Self {
        Self::build_with_overloads(class, all_classes, &[])
    }

    pub(crate) fn build_with_overloads(
        class: &Class,
        all_classes: &rustc_hash::FxHashMap<Path, &Class>,
        overload_groups: &[crate::overload::OverloadEmissionGroup],
    ) -> Self {
        let mut own_names: rustc_hash::FxHashSet<String> = class
            .methods
            .iter()
            .map(|method| method.name.name().as_py().to_owned())
            .chain(
                class
                    .properties
                    .iter()
                    .map(|property| property.name.name().as_py().to_owned()),
            )
            .collect();
        own_names.extend(overload_member_names(&class.name, overload_groups));
        let mut indices = rustc_hash::FxHashMap::default();
        let mut collisions: Vec<InheritedMemberCollision> = Vec::new();
        for base in &class.base_classes {
            let Some(ancestor) = all_classes.get(base) else {
                continue;
            };
            let mut base_names: Vec<String> = ancestor
                .methods
                .iter()
                .map(|method| method.name.name().as_py().to_owned())
                .chain(
                    ancestor
                        .properties
                        .iter()
                        .map(|property| property.name.name().as_py().to_owned()),
                )
                .collect();
            let mut known_names: rustc_hash::FxHashSet<String> =
                base_names.iter().cloned().collect();
            base_names.extend(
                overload_member_names(&ancestor.name, overload_groups)
                    .filter(|name| known_names.insert(name.clone())),
            );
            for name in base_names {
                let index = *indices.entry(name.clone()).or_insert_with(|| {
                    collisions.push(InheritedMemberCollision {
                        name: name.clone(),
                        winner: base.clone(),
                        declarer_count: 0,
                    });
                    collisions.len() - 1
                });
                collisions[index].declarer_count += 1;
            }
        }
        collisions.retain(|entry| entry.declarer_count >= 2 && !own_names.contains(&entry.name));
        let mut winners: rustc_hash::FxHashMap<Path, rustc_hash::FxHashSet<String>> =
            rustc_hash::FxHashMap::default();
        for entry in &collisions {
            winners
                .entry(entry.winner.clone())
                .or_default()
                .insert(entry.name.clone());
        }
        Self {
            collisions,
            winners,
        }
    }

    /// Return the retained C3 winner for a name when inherited declarations collide.
    pub(crate) fn winner(&self, name: &str) -> Option<&Path> {
        self.collisions
            .iter()
            .find(|collision| collision.name == name)
            .map(|collision| &collision.winner)
    }
}

fn overload_member_names<'a>(
    owner: &Path,
    groups: &'a [crate::overload::OverloadEmissionGroup],
) -> impl Iterator<Item = String> + 'a {
    let owner = owner.to_py();
    groups.iter().filter_map(move |group| {
        if !matches!(
            &group.owner,
            crate::overload::CallableOwner::Class(group_owner) if group_owner == &owner
        ) {
            return None;
        }
        group
            .path
            .rsplit_once('.')
            .map(|(_, member)| member.to_owned())
    })
}

/// Forwarder signatures already lowered by ordered ancestor collision validation.
/// This immutable emission value is local to one descendant's namespace. It is
/// deliberately separate from the token-free normalized plan and drops unused bodies.
#[derive(Default)]
struct ValidatedAncestorForwarders {
    members: rustc_hash::FxHashMap<Path, Vec<(String, Vec<super::Forwarder>)>>,
}

#[cfg(test)]
thread_local! {
    static MEMBER_GENERATION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct LiveClassAnnotation {
    name: Ident,
    annotation: Type,
    is_instance_field: bool,
    owner: Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstanceAssignmentPermission {
    Allowed,
    Denied,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub(crate) struct Class {
    pub(crate) name: Path,
    /// Author-supplied direct bases. Kept separate from the expanded ancestor
    /// closure so multiple direct interfaces remain visible on `*Methods`.
    ///
    /// Included in imported-module fingerprints: changing direct-base order can change
    /// Python's MRO and the emitted supertrait/upcast surface without changing anything
    /// returned by `dir()`. It is captured regardless of the deduplication toggle so the
    /// fingerprint remains a property of the Python input, not of generation config.
    /// External IR uses its source-schema hash instead.
    pub(crate) direct_base_classes: Vec<Path>,
    /// Live-dedup generation scratch: the minimal in-scope ancestor frontier used as
    /// supertraits after out-of-scope direct bases are removed. Kept separate from the
    /// captured direct bases so imported-module identity remains the inspected Python
    /// input rather than a generation optimization.
    #[serde(skip)]
    effective_direct_base_classes: Option<Vec<Path>>,
    /// Base-class paths, ordered nearest-first (empty for a root).
    ///
    /// Populated on the external-IR path (from the schema, expanded to the full
    /// transitive closure) and on the deduplicated live path (from Python's `__mro__`,
    /// filtered to in-scope class newtypes). Left empty on the non-deduplicated live
    /// path. Consumed by [`Self::generate`] to emit the supertrait bound, the empty
    /// ancestor impls, and the zero-cost upcast impls.
    ///
    /// Excluded from the serialized fingerprint because it is the transitive,
    /// generation-only expansion of the serialized direct-base input above.
    #[serde(skip)]
    pub(crate) base_classes: Vec<Path>,
    /// Deduplicated live path only: for each member gathered from `dir()` (by Python
    /// name), the dotted `module.qualname` path of the nearest MRO class that owns it in
    /// its `__dict__`. Consumed by [`Self::apply_inheritance_dedup`] to drop members that
    /// an in-scope ancestor already carries on its `*Methods` supertrait. Empty on the
    /// external-IR and non-deduplicated live paths.
    ///
    /// Transient generation scratch, not part of the class's identity: excluded from the
    /// serialized fingerprint.
    #[serde(skip)]
    member_owners: Vec<(String, Path)>,
    /// Opt-in companion namespace path, relative to the real Python module.
    #[serde(skip)]
    pub(crate) nested_rust_segments: Option<Vec<String>>,
    /// Real Python module containing this class, for nested runtime lookup.
    #[serde(skip)]
    pub(crate) nested_python_module: Option<String>,
    pub(super) methods: Vec<Function>,
    pub(super) properties: Vec<Property>,
    pub(super) docstring: Option<String>,
    /// Deduplicated live path only: whether this class participates in in-scope
    /// inheritance (has an in-scope ancestor, or is the ancestor of an in-scope class)
    /// and therefore uses the deduplicated object model. An isolated class stays on the
    /// flat model so it never pays the model's per-class overhead (root/marker impls,
    /// forwarders, supertrait indirection) for a hierarchy it cannot exploit -- making
    /// deduplication a strict size win. Set by normalized live-inheritance planning;
    /// always `false` on the external-IR path (which uses the deduplicated model
    /// unconditionally) and the non-deduplicated live path.
    ///
    /// Transient generation scratch, not part of the class's identity: excluded from the
    /// serialized fingerprint (the decision is derived deterministically from the class
    /// hierarchy the fingerprint already captures).
    #[serde(skip)]
    is_dedup_participant: bool,
}

impl Class {
    pub(crate) fn resource_shape(&self) -> crate::resource::StructuralResources {
        let mut resources = crate::resource::StructuralResources {
            definitions: 1,
            recursion_depth: 1 + self.base_classes.len(),
            model_nodes: 1 + self.direct_base_classes.len() + self.base_classes.len(),
        };
        if let Some(segments) = &self.nested_rust_segments {
            // Count the companion namespace, owner namespaces, and terminal class declaration.
            resources.recursion_depth = resources
                .recursion_depth
                .max(segments.len().saturating_sub(1));
        }
        for method in &self.methods {
            let shape = method.resource_shape();
            resources.definitions += shape.definitions;
            resources.model_nodes += shape.model_nodes;
            resources.recursion_depth = resources.recursion_depth.max(shape.recursion_depth);
        }
        for property in &self.properties {
            let shape = property.resource_shape();
            resources.definitions += shape.definitions;
            resources.model_nodes += shape.model_nodes;
            resources.recursion_depth = resources.recursion_depth.max(shape.recursion_depth);
        }
        resources
    }

    /// Exact Python object paths resolved while emitting this class and its enabled members.
    pub(crate) fn required_import_paths(&self, cfg: &Config) -> Vec<Path> {
        let mut paths = vec![self.name.clone()];
        if cfg.generate_functions {
            paths.extend(self.methods.iter().map(Function::import_path));
        }
        if cfg.generate_properties {
            paths.extend(self.properties.iter().map(Property::import_path));
        }
        paths
    }

    /// Read-only live acquisition view used by the private source inventory.
    pub(crate) fn acquired_methods(&self) -> &[Function] {
        &self.methods
    }

    /// Read-only live acquisition view used by the private source inventory.
    pub(crate) fn acquired_properties(&self) -> &[Property] {
        &self.properties
    }
}
