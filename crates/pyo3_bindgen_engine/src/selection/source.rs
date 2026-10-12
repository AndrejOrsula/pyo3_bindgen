//! Test-only acquired source inventory and candidate projection.
//!
//! The ordinary inventory is built from validated IR headers. It does not inspect ordinary
//! annotations, lower signatures a second time, or mutate the normalized source graph. The
//! overload adapter adds only correlated metadata headers and their annotation dependencies.
//! Normalized modules establish current availability and replay the existing class hierarchy
//! and import-alias decisions.

use super::meter::{SelectionMeter, SelectionResourceError};
use super::{Edge, EdgeKind, Graph, ReferencedTypes, Selection, SelectionError};
use crate::{
    Config,
    schema::{ClassIr, FunctionKindIr, MethodKindIr, ModuleIr},
    schema_validation::ValidatedSchema,
    syntax::{Class, ImportMode, Module, Path},
};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

mod live;
mod overloads;

/// Python callable category. Constructors and callable objects retain their Python identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum CallableKind {
    Function,
    Closure,
    Instance,
    Class,
    Static,
    Constructor,
    Callable,
    Unknown,
}

/// Canonical source declaration kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum DeclarationKind {
    Module,
    Class,
    Function(CallableKind),
    Method(CallableKind),
    Property,
    Enum,
    TypeVariable,
    Alias,
}

/// Current availability under one normalized candidate and configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Availability {
    Enabled,
    Disabled,
    Unsupported,
    Unacquired,
}

impl Availability {
    const fn enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// Immutable source declaration facts used by the private adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Declaration {
    pub(super) path: Path,
    pub(super) kind: DeclarationKind,
    /// Class/module owning the declaration. Inherited lookup identities retain the declaring
    /// class here while scope identifies the class being looked up.
    pub(super) owner: Option<Path>,
    pub(super) scope: Path,
    pub(super) availability: Availability,
    pub(super) alias_origin: Option<Path>,
    pub(super) canonical_origin: Option<Path>,
    pub(super) inherited_from: Option<Path>,
    pub(super) unsupported_reason: Option<&'static str>,
    /// The declaration is backed by validated correlated overload metadata rather than an
    /// ordinary callable in the normalized candidate.
    pub(super) metadata_overload_group: bool,
    pub(super) edges: Vec<Edge>,
}

impl Declaration {
    fn new(path: Path, kind: DeclarationKind, owner: Option<Path>, scope: Path) -> Self {
        Self {
            path,
            kind,
            owner,
            scope,
            availability: Availability::Enabled,
            alias_origin: None,
            canonical_origin: None,
            inherited_from: None,
            unsupported_reason: None,
            metadata_overload_group: false,
            edges: Vec::new(),
        }
    }

    fn add_edge(&mut self, kind: EdgeKind, target: Path) {
        let target = target.to_py();
        if !self
            .edges
            .iter()
            .any(|edge| edge.kind == kind && edge.target == target)
        {
            self.edges.push(Edge { kind, target });
        }
    }
}

/// Headers captured from one validated schema before lowering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceInventory {
    declarations: BTreeMap<Path, Declaration>,
    /// Raw non-identity imports are retained separately when their target spelling also has a
    /// direct declaration. The declaration map cannot represent both source facts at once, but
    /// the resolver still needs the import route when configuration disables that declaration.
    aliases: Vec<AliasSpec>,
    live: Option<LiveInventory>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveInventory {
    facts: super::acquisition::LiveSelectionFacts,
    scopes: BTreeMap<Path, crate::syntax::selected::MemberScope>,
}

fn charge_declarations_shape(
    declarations: &BTreeMap<Path, Declaration>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    meter.charge(declarations.len())?;
    for declaration in declarations.values() {
        meter.visit()?;
        meter.charge(declaration.edges.len())?;
    }
    Ok(())
}

fn live_facts_shape(
    facts: &super::acquisition::LiveSelectionFacts,
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    meter.visit()?;
    let mut shape = facts
        .blocked
        .len()
        .checked_add(facts.enum_headers.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(facts.hierarchies.len())
        .ok_or_else(|| meter.overflow())?;
    for hierarchy in facts.hierarchies.values() {
        meter.visit()?;
        shape = shape
            .checked_add(hierarchy.direct_bases.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(hierarchy.mro.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(hierarchy.owners.len())
            .ok_or_else(|| meter.overflow())?;
    }
    Ok(shape)
}

fn live_inventory_shape(
    live: &LiveInventory,
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    live_facts_shape(&live.facts, meter)?
        .checked_add(live.scopes.len())
        .ok_or_else(|| meter.overflow())
}

fn charge_inventory_shape(
    inventory: &SourceInventory,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    charge_declarations_shape(&inventory.declarations, meter)?;
    meter.charge(inventory.aliases.len())?;
    if let Some(live) = &inventory.live {
        let shape = live_inventory_shape(live, meter)?;
        meter.charge(shape)?;
    }
    Ok(())
}

fn clone_live_metered(
    live: Option<&LiveInventory>,
    meter: &mut SelectionMeter<'_>,
) -> Result<Option<LiveInventory>, SelectionResourceError> {
    let Some(live) = live else {
        return Ok(None);
    };
    let shape = live_inventory_shape(live, meter)?;
    meter.charge(shape)?;
    Ok(Some(live.clone()))
}

/// One source inventory augmented for a selected closure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceSelection {
    pub(super) selection: Selection,
    pub(super) inventory: SourceInventory,
}

/// One normalized candidate's source projection and closure-kernel input.
pub(super) struct SourceProjection<'a> {
    inventory: SourceInventory,
    #[cfg(test)]
    graph: Graph,
    modules: &'a [Module],
    config: &'a Config,
    import_mode: ImportMode,
}

/// Deterministic source-level failures layered over closure-kernel errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourceSelectionError {
    InvalidRoot(String),
    MissingRoot(String),
    DisabledRoot(String),
    UnsupportedRoot(String),
    UnacquiredRoot(String),
    UnsupportedDependency {
        source: String,
        target: String,
        kind: EdgeKind,
    },
    UnacquiredDependency {
        source: String,
        target: String,
        kind: EdgeKind,
    },
    Kernel(SelectionError),
    Resource(SelectionResourceError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourceProjectionError {
    InvalidGraph(SelectionError),
    Resource(SelectionResourceError),
}

impl SourceSelectionError {
    pub(super) fn into_generation(self) -> crate::PyBindgenError {
        match self {
            Self::Resource(error) => error.into_generation(),
            Self::Kernel(SelectionError::Resource(error)) => error.into_generation(),
            error => crate::PyBindgenError::CodegenError(format!("selected source: {error:?}")),
        }
    }
}

impl SourceProjectionError {
    pub(super) fn into_generation(self) -> crate::PyBindgenError {
        match self {
            Self::Resource(error) => error.into_generation(),
            Self::InvalidGraph(SelectionError::Resource(error)) => error.into_generation(),
            error @ Self::InvalidGraph(_) => {
                crate::PyBindgenError::CodegenError(format!("selected projection: {error:?}"))
            }
        }
    }
}

impl SourceInventory {
    /// Capture canonical declarations from a schema that crossed IR validation.
    #[cfg(test)]
    pub(crate) fn from_validated(validated: ValidatedSchema<'_>) -> Self {
        let mut meter = SelectionMeter::unbounded();
        Self::from_validated_metered(validated, &mut meter).expect("unbounded selection meter")
    }

    /// Capture validated declaration headers while charging each derived inventory entity.
    pub(crate) fn from_validated_metered(
        validated: ValidatedSchema<'_>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SelectionResourceError> {
        meter.entry()?;
        let nested_owners = validated.nested_owners().clone();
        let schema = validated.into_schema();
        let mut capture = Capture::default();
        for module in &schema.modules {
            capture.module_metered(module, meter)?;
        }
        meter.charge(nested_owners.len())?;
        for (class_path, owner_path) in nested_owners {
            meter.visit()?;
            let class_path = Path::from_py(&class_path);
            let owner_path = Path::from_py(&owner_path);
            if let Some(class) = capture.declarations.get_mut(&class_path) {
                class.owner = Some(owner_path.clone());
                class.scope = owner_path.clone();
                class.edges.retain(|edge| edge.kind != EdgeKind::Owner);
                class.add_edge(EdgeKind::Owner, owner_path.clone());
                capture.scope_member_metered(&owner_path, &class_path, meter)?;
            }
        }
        capture.inherited_nested_aliases(schema, meter)?;
        let inventory = capture.finish_metered(meter)?;
        meter.exit()?;
        Ok(inventory)
    }

    pub(super) fn declarations(&self) -> impl Iterator<Item = &Declaration> {
        self.declarations.values()
    }

    pub(super) fn declaration(&self, path: &str) -> Option<&Declaration> {
        self.declarations.get(&Path::from_live_module(path).ok()?)
    }

    /// Project through one normalized source candidate without changing that candidate.
    #[cfg(test)]
    pub(super) fn project<'a>(
        &self,
        modules: &'a [Module],
        cfg: &'a Config,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.project_metered(modules, cfg, &mut meter)
    }

    #[allow(dead_code)]
    #[cfg(test)]
    pub(super) fn project_plan<'a>(
        &self,
        plan: &'a crate::normalized::NormalizedPlan<'_>,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.project_plan_metered(plan, &mut meter)
    }

    #[cfg(test)]
    pub(super) fn project_metered<'a>(
        &self,
        modules: &'a [Module],
        cfg: &'a Config,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        meter.entry().map_err(SourceProjectionError::Resource)?;
        let model =
            ModelIndex::new_metered(modules, meter).map_err(SourceProjectionError::Resource)?;
        meter
            .charge(model.modules.len())
            .map_err(SourceProjectionError::Resource)?;
        let import_mode = ImportMode::Static(model.modules.iter().cloned().collect());
        self.project_with_mode_metered(modules, cfg, import_mode, meter)
    }

    pub(super) fn project_plan_metered<'a>(
        &self,
        plan: &'a crate::normalized::NormalizedPlan<'_>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        meter.entry().map_err(SourceProjectionError::Resource)?;
        meter
            .charge(import_mode_shape(plan.import_mode()))
            .map_err(SourceProjectionError::Resource)?;
        self.project_with_mode_metered(
            plan.graph().modules(),
            plan.config(),
            plan.import_mode().clone(),
            meter,
        )
    }

    fn project_with_mode_metered<'a>(
        &self,
        modules: &'a [Module],
        cfg: &'a Config,
        import_mode: ImportMode,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        meter.entry().map_err(SourceProjectionError::Resource)?;
        let model =
            ModelIndex::new_metered(modules, meter).map_err(SourceProjectionError::Resource)?;
        let visible_count = model
            .modules
            .iter()
            .filter(|path| path.len() == 1 || cfg.traverse_submodules)
            .count();
        meter
            .charge(visible_count)
            .map_err(SourceProjectionError::Resource)?;
        let visible_modules = model
            .modules
            .iter()
            .filter(|path| path.len() == 1 || cfg.traverse_submodules)
            .cloned()
            .collect::<BTreeSet<_>>();
        charge_inventory_shape(self, meter).map_err(SourceProjectionError::Resource)?;
        let mut declarations = self.declarations.clone();
        let mut states = BTreeMap::<Path, Availability>::new();

        for declaration in declarations.values() {
            meter.visit().map_err(SourceProjectionError::Resource)?;
            if declaration.kind != DeclarationKind::Module {
                continue;
            }
            let availability = if !visible_modules.contains(&declaration.path) {
                Availability::Disabled
            } else if supported_name(declaration) {
                Availability::Enabled
            } else {
                Availability::Unsupported
            };
            meter.charge(1).map_err(SourceProjectionError::Resource)?;
            states.insert(declaration.path.clone(), availability);
        }
        for declaration in declarations.values() {
            meter.visit().map_err(SourceProjectionError::Resource)?;
            if declaration.kind != DeclarationKind::Class {
                continue;
            }
            let availability = availability_for_member(
                declaration,
                cfg.generate_classes,
                &states,
                model.classes.contains_key(&declaration.path),
            );
            meter.charge(1).map_err(SourceProjectionError::Resource)?;
            states.insert(declaration.path.clone(), availability);
        }
        for declaration in declarations.values() {
            meter.visit().map_err(SourceProjectionError::Resource)?;
            let (enabled, present) = match declaration.kind {
                DeclarationKind::Function(_) => (
                    cfg.generate_functions,
                    model.functions.contains(&declaration.path)
                        || declaration.metadata_overload_group,
                ),
                DeclarationKind::Method(kind) => {
                    (cfg.generate_functions, kind != CallableKind::Unknown)
                }
                DeclarationKind::Property => (
                    cfg.generate_properties,
                    declaration
                        .owner
                        .as_ref()
                        .and_then(|owner| declarations.get(owner))
                        .is_some_and(|owner| owner.kind == DeclarationKind::Class)
                        || model.properties.contains(&declaration.path),
                ),
                DeclarationKind::Enum => {
                    let class_fallback =
                        cfg.enum_ir_class_fallback && model.classes.contains_key(&declaration.path);
                    (
                        cfg.generate_enums && (!class_fallback || cfg.generate_classes),
                        model.enums.contains(&declaration.path) || class_fallback,
                    )
                }
                DeclarationKind::TypeVariable => (
                    cfg.generate_type_vars,
                    model.type_vars.contains(&declaration.path),
                ),
                DeclarationKind::Module | DeclarationKind::Class | DeclarationKind::Alias => {
                    continue;
                }
            };
            let availability = if declaration.metadata_overload_group
                && declaration.availability != Availability::Enabled
            {
                declaration.availability
            } else {
                availability_for_member(declaration, enabled, &states, present)
            };
            meter.charge(1).map_err(SourceProjectionError::Resource)?;
            states.insert(declaration.path.clone(), availability);
        }
        for declaration in declarations.values_mut() {
            meter.visit().map_err(SourceProjectionError::Resource)?;
            if declaration.kind != DeclarationKind::Alias {
                declaration.availability = states
                    .get(&declaration.path)
                    .copied()
                    .unwrap_or(Availability::Unsupported);
            }
            if let Some(live) = &self.live {
                if let Some(availability) = live
                    .blocked_availability(&declaration.path, meter)
                    .map_err(SourceProjectionError::Resource)?
                {
                    if declaration.availability != Availability::Disabled {
                        declaration.availability = availability;
                    }
                }
            }
        }
        meter
            .charge(self.declarations.len())
            .map_err(SourceProjectionError::Resource)?;
        let direct_members = direct_class_members_metered(&self.declarations, meter)
            .map_err(SourceProjectionError::Resource)?;
        for (class_path, class) in &model.classes {
            if states.get(class_path) != Some(&Availability::Enabled) {
                continue;
            }
            if !class.uses_dedup_model(&import_mode) {
                let Some(hierarchy) = self
                    .live
                    .as_ref()
                    .and_then(|live| live.facts.hierarchies.get(class_path))
                    .filter(|hierarchy| hierarchy.complete)
                else {
                    continue;
                };
                meter
                    .charge(
                        1usize
                            .checked_add(hierarchy.direct_bases.len())
                            .ok_or_else(|| meter.overflow())
                            .map_err(SourceProjectionError::Resource)?,
                    )
                    .map_err(SourceProjectionError::Resource)?;
                if let Some(class_declaration) = declarations.get_mut(class_path) {
                    for base in &hierarchy.direct_bases {
                        meter.visit().map_err(SourceProjectionError::Resource)?;
                        if states.get(base) == Some(&Availability::Enabled) {
                            class_declaration.add_edge(EdgeKind::Ancestor, base.clone());
                        }
                    }
                }
                continue;
            }
            meter
                .charge(
                    1usize
                        .checked_add(class.base_class_paths().len())
                        .ok_or_else(|| meter.overflow())
                        .map_err(SourceProjectionError::Resource)?,
                )
                .map_err(SourceProjectionError::Resource)?;
            let mut mro = Vec::with_capacity(1 + class.base_class_paths().len());
            mro.push(class_path.clone());
            mro.extend(
                class
                    .base_class_paths()
                    .iter()
                    .filter(|base| states.get(*base) == Some(&Availability::Enabled))
                    .cloned(),
            );
            let mut names = BTreeSet::new();
            for owner in &mro {
                if let Some(members) = direct_members.get(owner) {
                    meter
                        .charge(members.len())
                        .map_err(SourceProjectionError::Resource)?;
                    names.extend(members.keys().cloned());
                }
            }
            for member_name in names {
                meter.visit().map_err(SourceProjectionError::Resource)?;
                let Some((declaring_owner, source_path)) = mro.iter().find_map(|owner| {
                    direct_members
                        .get(owner)
                        .and_then(|members| members.get(&member_name).cloned())
                        .map(|path| (owner.clone(), path.clone()))
                }) else {
                    continue;
                };
                let lookup_path =
                    class_path.concat(&Path::from(crate::planning::Ident::from_py(&member_name)));
                if declaring_owner == *class_path || declarations.contains_key(&lookup_path) {
                    continue;
                }
                let Some(source_declaration) = declarations.get(&source_path).cloned() else {
                    continue;
                };
                meter.charge(5).map_err(SourceProjectionError::Resource)?;
                let mut inherited = Declaration::new(
                    lookup_path.clone(),
                    source_declaration.kind,
                    Some(declaring_owner),
                    class_path.clone(),
                );
                inherited.inherited_from = Some(source_path.clone());
                inherited.availability = states
                    .get(&source_path)
                    .copied()
                    .unwrap_or(Availability::Unsupported);
                inherited.unsupported_reason = source_declaration.unsupported_reason;
                inherited.add_edge(EdgeKind::Owner, class_path.clone());
                inherited.add_edge(EdgeKind::InheritedMember, source_path);
                declarations.insert(lookup_path, inherited);
            }
            if let Some(class_declaration) = declarations.get_mut(class_path) {
                meter
                    .charge(class.base_class_paths().len())
                    .map_err(SourceProjectionError::Resource)?;
                for base in class.base_class_paths() {
                    class_declaration.add_edge(EdgeKind::Ancestor, base.clone());
                }
            }
            let lookup_count = declarations
                .values()
                .filter(|declaration| {
                    declaration.scope == *class_path && declaration.inherited_from.is_some()
                })
                .count();
            meter
                .charge(lookup_count)
                .map_err(SourceProjectionError::Resource)?;
            let lookup_paths = declarations
                .values()
                .filter(|declaration| {
                    declaration.scope == *class_path && declaration.inherited_from.is_some()
                })
                .map(|declaration| declaration.path.clone())
                .collect::<Vec<_>>();
            if let Some(class_declaration) = declarations.get_mut(class_path) {
                meter
                    .charge(lookup_paths.len())
                    .map_err(SourceProjectionError::Resource)?;
                for path in lookup_paths {
                    class_declaration.add_edge(EdgeKind::ScopeMember, path);
                }
            }
        }

        meter
            .charge(self.aliases.len())
            .map_err(SourceProjectionError::Resource)?;
        meter
            .charge(self.aliases.len())
            .map_err(SourceProjectionError::Resource)?;
        let aliases = self
            .aliases
            .iter()
            .map(|alias| alias.target.clone())
            .collect::<BTreeSet<_>>();
        for path in aliases {
            project_alias(
                &mut declarations,
                &path,
                modules,
                cfg,
                &import_mode,
                false,
                self.live.as_ref(),
                meter,
            )
            .map_err(SourceProjectionError::Resource)?;
        }
        for alias in &self.aliases {
            project_direct_alias_export(
                &mut declarations,
                alias,
                modules,
                cfg,
                &import_mode,
                meter,
            )
            .map_err(SourceProjectionError::Resource)?;
        }
        let graph =
            graph_from_declarations_metered(&declarations, meter).map_err(|error| match error {
                SelectionError::Resource(error) => SourceProjectionError::Resource(error),
                error => SourceProjectionError::InvalidGraph(error),
            })?;
        #[cfg(not(test))]
        drop(graph);
        meter
            .charge(self.aliases.len())
            .map_err(SourceProjectionError::Resource)?;
        let aliases = self.aliases.clone();
        let live = clone_live_metered(self.live.as_ref(), meter)
            .map_err(SourceProjectionError::Resource)?;
        meter.exit().map_err(SourceProjectionError::Resource)?;
        Ok(SourceProjection {
            inventory: SourceInventory {
                declarations,
                aliases,
                live,
            },
            #[cfg(test)]
            graph,
            modules,
            config: cfg,
            import_mode,
        })
    }
}

impl SourceProjection<'_> {
    #[cfg(test)]
    pub(super) fn inventory(&self) -> &SourceInventory {
        &self.inventory
    }

    #[cfg(test)]
    pub(super) fn graph(&self) -> &Graph {
        &self.graph
    }

    #[cfg(test)]
    pub(super) fn declaration(&self, path: &str) -> Option<&Declaration> {
        self.inventory.declaration(path)
    }

    #[cfg(test)]
    pub(super) fn select(
        &self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
    ) -> Result<SourceSelection, SourceSelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.select_metered(roots, referenced_types, &mut meter)
    }

    pub(super) fn select_metered(
        &self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceSelection, SourceSelectionError> {
        meter.entry().map_err(SourceSelectionError::Resource)?;
        let canonical_roots = canonical_roots_metered(roots, meter)?;
        self.inventory
            .validate_live_roots_metered(&canonical_roots, meter)?;
        charge_declarations_shape(&self.inventory.declarations, meter)
            .map_err(SourceSelectionError::Resource)?;
        let mut declarations = self.inventory.declarations.clone();
        for root in &canonical_roots {
            meter.visit().map_err(SourceSelectionError::Resource)?;
            let path = Path::from_py(root);
            let has_alias_route = self
                .inventory
                .aliases
                .iter()
                .any(|alias| path.starts_with(&alias.target));
            if has_alias_route || !declarations.contains_key(&path) {
                project_alias(
                    &mut declarations,
                    &path,
                    self.modules,
                    self.config,
                    &self.import_mode,
                    true,
                    self.inventory.live.as_ref(),
                    meter,
                )
                .map_err(SourceSelectionError::Resource)?;
            }
        }
        validate_source_roots_metered(&declarations, &canonical_roots, meter)?;
        let selection = select_declarations_metered(
            &mut declarations,
            &canonical_roots,
            referenced_types,
            meter,
        )?;
        let aliases = self.inventory.aliases.clone();
        meter
            .charge(aliases.len())
            .map_err(SourceSelectionError::Resource)?;
        let live = clone_live_metered(self.inventory.live.as_ref(), meter)
            .map_err(SourceSelectionError::Resource)?;
        meter.exit().map_err(SourceSelectionError::Resource)?;
        Ok(SourceSelection {
            selection,
            inventory: SourceInventory {
                declarations,
                aliases,
                live,
            },
        })
    }
}

impl SourceSelection {
    /// Add retained type/export edges to this candidate and replay its closure on the same
    /// augmented inventory. No alias resolution is performed here.
    #[cfg(test)]
    pub(super) fn extend_dependencies(
        self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        edges: Vec<(Path, EdgeKind, Path)>,
    ) -> Result<Self, SourceSelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.extend_dependencies_metered(roots, referenced_types, edges, &mut meter)
    }

    pub(super) fn extend_dependencies_metered(
        mut self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        edges: Vec<(Path, EdgeKind, Path)>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SourceSelectionError> {
        meter.entry().map_err(SourceSelectionError::Resource)?;
        let canonical_roots = canonical_roots_metered(roots, meter)?;
        validate_source_roots_metered(&self.inventory.declarations, &canonical_roots, meter)?;
        meter
            .charge(edges.len())
            .map_err(SourceSelectionError::Resource)?;
        for (source, kind, target) in edges {
            meter.visit().map_err(SourceSelectionError::Resource)?;
            let Some(declaration) = self.inventory.declarations.get_mut(&source) else {
                return Err(SourceSelectionError::Kernel(SelectionError::DanglingEdge {
                    source: source.to_py(),
                    target: target.to_py(),
                    kind,
                }));
            };
            declaration.add_edge(kind, target);
        }
        self.selection = select_declarations_metered(
            &mut self.inventory.declarations,
            &canonical_roots,
            referenced_types,
            meter,
        )?;
        meter.exit().map_err(SourceSelectionError::Resource)?;
        Ok(self)
    }
}

fn canonical_roots_metered(
    roots: &[&str],
    meter: &mut SelectionMeter<'_>,
) -> Result<BTreeSet<String>, SourceSelectionError> {
    meter
        .charge(roots.len())
        .map_err(SourceSelectionError::Resource)?;
    let canonical_roots = roots
        .iter()
        .map(|root| (*root).to_owned())
        .collect::<BTreeSet<_>>();
    for root in &canonical_roots {
        meter.visit().map_err(SourceSelectionError::Resource)?;
        if Path::from_live_module(root).is_err() {
            return Err(SourceSelectionError::InvalidRoot(root.clone()));
        }
    }
    if canonical_roots.is_empty() {
        return Err(SourceSelectionError::Kernel(SelectionError::NoRoots));
    }
    Ok(canonical_roots)
}

fn select_declarations_metered(
    declarations: &mut BTreeMap<Path, Declaration>,
    roots: &BTreeSet<String>,
    referenced_types: ReferencedTypes,
    meter: &mut SelectionMeter<'_>,
) -> Result<Selection, SourceSelectionError> {
    meter.entry().map_err(SourceSelectionError::Resource)?;
    let mut selection = select_graph_metered(declarations, roots, referenced_types, meter)?;
    loop {
        meter.charge(1).map_err(SourceSelectionError::Resource)?;
        let mut changed = false;
        for (source, target) in required_shadow_edges_metered(declarations, &selection, meter)? {
            let Some(declaration) = declarations.get_mut(&source) else {
                continue;
            };
            if declaration
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::Shadow && edge.target == target.to_py())
            {
                continue;
            }
            meter.charge(1).map_err(SourceSelectionError::Resource)?;
            declaration.add_edge(EdgeKind::Shadow, target);
            changed = true;
        }
        if !changed {
            meter.exit().map_err(SourceSelectionError::Resource)?;
            return Ok(selection);
        }
        selection = select_graph_metered(declarations, roots, referenced_types, meter)?;
    }
}

fn validate_source_roots_metered(
    declarations: &BTreeMap<Path, Declaration>,
    roots: &BTreeSet<String>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SourceSelectionError> {
    for root in roots {
        meter.visit().map_err(SourceSelectionError::Resource)?;
        let path = Path::from_py(root);
        let Some(declaration) = declarations.get(&path) else {
            return Err(SourceSelectionError::MissingRoot(root.clone()));
        };
        match declaration.availability {
            Availability::Enabled if declaration.kind == DeclarationKind::TypeVariable => {
                return Err(SourceSelectionError::UnsupportedRoot(root.clone()));
            }
            Availability::Enabled => {}
            Availability::Disabled => {
                return Err(SourceSelectionError::DisabledRoot(root.clone()));
            }
            Availability::Unsupported => {
                return Err(SourceSelectionError::UnsupportedRoot(root.clone()));
            }
            Availability::Unacquired => {
                return Err(SourceSelectionError::UnacquiredRoot(root.clone()));
            }
        }
    }
    Ok(())
}

fn select_graph_metered(
    declarations: &BTreeMap<Path, Declaration>,
    roots: &BTreeSet<String>,
    referenced_types: ReferencedTypes,
    meter: &mut SelectionMeter<'_>,
) -> Result<Selection, SourceSelectionError> {
    let selection = graph_from_declarations_metered(declarations, meter)
        .map_err(|error| match error {
            SelectionError::Resource(error) => SourceSelectionError::Resource(error),
            error => SourceSelectionError::Kernel(error),
        })?
        .select_metered(roots.iter().cloned().collect(), referenced_types, meter)
        .map_err(|error| match error {
            SelectionError::Resource(error) => SourceSelectionError::Resource(error),
            SelectionError::DisabledDependency {
                source,
                target,
                kind,
            } if declarations
                .get(&Path::from_py(&target))
                .is_some_and(|declaration| {
                    declaration.availability == Availability::Unacquired
                }) =>
            {
                SourceSelectionError::UnacquiredDependency {
                    source,
                    target,
                    kind,
                }
            }
            SelectionError::DisabledDependency {
                source,
                target,
                kind,
            } if declarations
                .get(&Path::from_py(&target))
                .is_some_and(|declaration| {
                    declaration.availability == Availability::Unsupported
                }) =>
            {
                SourceSelectionError::UnsupportedDependency {
                    source,
                    target,
                    kind,
                }
            }
            error => SourceSelectionError::Kernel(error),
        })?;
    // A parsed live member with missing ownership is not a configuration omission.
    // Traverse its surface edge so selecting the enclosing class reports the missing
    // acquisition evidence instead of silently dropping an otherwise generated member.
    for (visit, cause) in &selection.causes {
        meter.visit().map_err(SourceSelectionError::Resource)?;
        if declarations
            .get(&Path::from_py(&visit.symbol))
            .is_some_and(|declaration| declaration.availability == Availability::Unacquired)
        {
            return Err(match cause {
                super::Cause::Root => SourceSelectionError::UnacquiredRoot(visit.symbol.clone()),
                super::Cause::Dependency { from, kind } => {
                    SourceSelectionError::UnacquiredDependency {
                        source: from.symbol.clone(),
                        target: visit.symbol.clone(),
                        kind: *kind,
                    }
                }
            });
        }
    }
    Ok(selection)
}

fn required_shadow_edges_metered(
    declarations: &BTreeMap<Path, Declaration>,
    selection: &Selection,
    meter: &mut SelectionMeter<'_>,
) -> Result<Vec<(Path, Path)>, SourceSelectionError> {
    meter.entry().map_err(SourceSelectionError::Resource)?;
    meter
        .charge(declarations.len())
        .map_err(SourceSelectionError::Resource)?;
    let direct_members = direct_class_members_metered(declarations, meter)
        .map_err(SourceSelectionError::Resource)?;
    meter
        .charge(direct_members.len())
        .map_err(SourceSelectionError::Resource)?;
    let mut required = BTreeSet::new();
    for (class_path, class) in declarations.iter() {
        meter.visit().map_err(SourceSelectionError::Resource)?;
        if class.kind != DeclarationKind::Class {
            continue;
        }
        if !selection.retained.contains_key(&class_path.to_py()) {
            continue;
        }
        for edge in class
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Ancestor)
        {
            meter.visit().map_err(SourceSelectionError::Resource)?;
            let ancestor = Path::from_py(&edge.target);
            let Some(members) = direct_members.get(&ancestor) else {
                continue;
            };
            for (name, ancestor_member) in members {
                meter.visit().map_err(SourceSelectionError::Resource)?;
                if !selection.retained.contains_key(&ancestor_member.to_py()) {
                    continue;
                }
                let Some(ancestor_declaration) = declarations.get(ancestor_member) else {
                    continue;
                };
                if !trait_member(ancestor_declaration.kind) {
                    continue;
                }
                let lookup = class_path.concat(&Path::from(crate::planning::Ident::from_py(name)));
                let Some(winner) = declarations.get(&lookup) else {
                    continue;
                };
                let canonical = winner
                    .inherited_from
                    .clone()
                    .unwrap_or_else(|| winner.path.clone());
                if canonical != *ancestor_member {
                    meter.charge(1).map_err(SourceSelectionError::Resource)?;
                    required.insert((class_path.clone(), lookup));
                }
            }
        }
    }
    meter
        .charge(required.len())
        .map_err(SourceSelectionError::Resource)?;
    let required = required.into_iter().collect::<Vec<_>>();
    meter.exit().map_err(SourceSelectionError::Resource)?;
    Ok(required)
}

fn trait_member(kind: DeclarationKind) -> bool {
    matches!(
        kind,
        DeclarationKind::Method(CallableKind::Instance | CallableKind::Callable)
            | DeclarationKind::Property
    )
}

fn graph_from_declarations_metered(
    declarations: &BTreeMap<Path, Declaration>,
    meter: &mut SelectionMeter<'_>,
) -> Result<Graph, SelectionError> {
    meter
        .charge(declarations.len())
        .map_err(SelectionError::Resource)?;
    let mut nodes = Vec::with_capacity(declarations.len());
    for declaration in declarations.values() {
        meter.visit().map_err(SelectionError::Resource)?;
        meter
            .charge(declaration.edges.len())
            .map_err(SelectionError::Resource)?;
        nodes.push(super::Node {
            symbol: declaration.path.to_py(),
            enabled: declaration.availability.enabled()
                || declaration.availability == Availability::Unacquired,
            edges: declaration.edges.clone(),
        });
    }
    Graph::new_metered(&mut nodes, meter)
}

/// Resolve only the requested spelling. Enumerating a module's aliases would be infinite
/// for a valid self re-export such as `pkg.loop = pkg`.
#[allow(clippy::too_many_arguments)] // Keep source and candidate dependencies explicit.
fn project_alias(
    declarations: &mut BTreeMap<Path, Declaration>,
    path: &Path,
    modules: &[Module],
    cfg: &Config,
    import_mode: &ImportMode,
    allow_member_root: bool,
    live: Option<&LiveInventory>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    meter.entry()?;
    let original = if let Some(declaration) = declarations.get(path) {
        meter.charge(
            1usize
                .checked_add(declaration.edges.len())
                .ok_or_else(|| meter.overflow())?,
        )?;
        Some(declaration.clone())
    } else {
        None
    };
    let original_disabled = original.as_ref().is_some_and(|declaration| {
        (declaration.kind == DeclarationKind::Alias
            && !cfg.generate_imports
            && (declaration.canonical_origin.is_none()
                || declaration
                    .owner
                    .as_ref()
                    .and_then(|owner| declarations.get(owner))
                    .is_some_and(|owner| owner.kind == DeclarationKind::Module)))
            || declaration.owner.as_ref().is_some_and(|owner| {
                declarations
                    .get(owner)
                    .is_some_and(|owner| owner.availability == Availability::Disabled)
            })
    });
    if let Some(alias) = original
        .as_ref()
        .filter(|declaration| declaration.kind == DeclarationKind::Alias)
        .filter(|declaration| declaration.canonical_origin.is_some())
    {
        if let Some(origin) = alias.alias_origin.as_ref() {
            if let Some(target) = declarations.get(origin) {
                let canonical = target
                    .inherited_from
                    .clone()
                    .unwrap_or_else(|| target.path.clone());
                let availability = if original_disabled {
                    Availability::Disabled
                } else {
                    target.availability
                };
                if let Some(declaration) = declarations.get_mut(path) {
                    declaration.availability = availability;
                    declaration.canonical_origin = Some(canonical);
                    declaration.add_edge(EdgeKind::Alias, origin.clone());
                }
                meter.exit()?;
                return Ok(());
            }
        }
    }
    // Discover source addresses even in untraversed modules, then apply the candidate's
    // already-computed availability. This changes no production namespace or lowering.
    meter.charge(1)?;
    let lookup_cfg = Config {
        traverse_submodules: true,
        ..cfg.clone()
    };
    let mut steps = Vec::new();
    let mut callback_error = None;
    let resolved = Module::resolve_emitted_rust_path_observed(
        modules,
        path,
        &lookup_cfg,
        import_mode,
        &mut Vec::new(),
        &mut Vec::new(),
        &mut |lookup, export, rewritten| {
            if callback_error.is_some() {
                return;
            }
            if let Err(error) = meter.charge(3) {
                callback_error = Some(error);
                return;
            }
            steps.push((lookup.clone(), export.clone(), rewritten.clone()));
        },
    );
    if let Some(error) = callback_error {
        return Err(error);
    }
    let canonical = match &resolved {
        Ok(Some((canonical, _, _))) => {
            meter.charge(1)?;
            Some(canonical.clone())
        }
        Ok(None) => {
            if steps.last().is_some() {
                meter.charge(1)?;
            }
            steps.last().map(|(_, _, rewritten)| rewritten.clone())
        }
        Err(_) => None,
    };
    let target = canonical
        .as_ref()
        .and_then(|canonical| declarations.get(canonical))
        .filter(|target| target.kind != DeclarationKind::Alias);
    let Some(target) = target else {
        let acquisition_gap = if matches!(resolved, Ok(None)) {
            match (canonical.as_ref(), live) {
                (Some(origin), Some(live)) => Some(
                    live.blocked_availability(origin, meter)?
                        .unwrap_or(Availability::Unacquired),
                ),
                _ => None,
            }
        } else {
            None
        };
        if original.is_none() && acquisition_gap.is_some() {
            if let Some((_, export, _)) = steps.first() {
                if declarations.get(export).is_some_and(|alias| {
                    matches!(
                        alias.availability,
                        Availability::Unacquired | Availability::Disabled
                    )
                }) {
                    meter.charge(3)?;
                    let mut declaration = Declaration::new(
                        path.clone(),
                        DeclarationKind::Alias,
                        Some(export.clone()),
                        export.clone(),
                    );
                    declaration.availability = declarations[export].availability;
                    meter.charge(1)?;
                    declaration.add_edge(EdgeKind::Owner, export.clone());
                    declarations.insert(path.clone(), declaration);
                }
            }
        }
        if let Some(declaration) = declarations.get_mut(path) {
            declaration.availability =
                if original_disabled || declaration.availability == Availability::Disabled {
                    Availability::Disabled
                } else {
                    acquisition_gap.unwrap_or(Availability::Unsupported)
                };
            declaration.unsupported_reason = Some("alias is not resolvable");
        }
        meter.exit()?;
        return Ok(());
    };
    meter.charge(1)?;
    let canonical = target
        .inherited_from
        .clone()
        .unwrap_or_else(|| target.path.clone());
    let member_lookup = allow_member_root
        && original.is_none()
        && matches!(
            target.kind,
            DeclarationKind::Method(_) | DeclarationKind::Property
        )
        && target
            .owner
            .as_ref()
            .and_then(|owner| declarations.get(owner))
            .is_some_and(|owner| owner.kind == DeclarationKind::Class);
    let mut availability = if matches!(resolved, Ok(None))
        && target.availability == Availability::Enabled
        && !member_lookup
    {
        Availability::Unsupported
    } else {
        target.availability
    };
    if original_disabled {
        availability = Availability::Disabled;
    }
    for (lookup, export, rewritten) in steps.into_iter().rev() {
        meter.charge(3)?;
        let export_owner = declarations
            .get(&export)
            .and_then(|declaration| declaration.owner.clone());
        if !cfg.generate_imports
            || export_owner
                .as_ref()
                .and_then(|owner| declarations.get(owner))
                .is_some_and(|owner| owner.availability == Availability::Disabled)
        {
            availability = Availability::Disabled;
        }
        let declaration = declarations.entry(lookup.clone()).or_insert_with(|| {
            let mut declaration = Declaration::new(
                lookup.clone(),
                DeclarationKind::Alias,
                Some(export.clone()),
                export.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, export.clone());
            declaration
        });
        if availability == Availability::Enabled && declaration.kind != DeclarationKind::Alias {
            // The resolver selected an emitted import instead of this unavailable direct
            // declaration. Its old class kind, ancestors and surface no longer describe the
            // lookup binding. Preserve those facts only in the immutable raw inventory.
            meter.charge(2)?;
            let owner = if lookup == export {
                declaration.owner.clone()
            } else {
                Some(export.clone())
            };
            *declaration = Declaration::new(
                lookup.clone(),
                DeclarationKind::Alias,
                owner.clone(),
                owner.clone().unwrap_or_default(),
            );
            if let Some(owner) = owner {
                meter.charge(1)?;
                declaration.add_edge(EdgeKind::Owner, owner);
            }
        }
        declaration.availability = availability;
        meter.charge(1)?;
        declaration.alias_origin = Some(rewritten.clone());
        meter.charge(1)?;
        declaration.canonical_origin = Some(canonical.clone());
        meter.charge(1)?;
        declaration.add_edge(EdgeKind::Alias, rewritten);
        if lookup != export {
            meter.charge(1)?;
            declaration.add_edge(EdgeKind::Owner, export);
        }
    }
    meter.exit()?;
    Ok(())
}

/// Retain an emitted type/value import that shares a spelling with an enabled direct
/// declaration. The resolver intentionally keeps the direct declaration as the lookup winner,
/// while generated Rust can emit both names in separate namespaces.
fn project_direct_alias_export(
    declarations: &mut BTreeMap<Path, Declaration>,
    alias: &AliasSpec,
    modules: &[Module],
    cfg: &Config,
    import_mode: &ImportMode,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    let result = match meter.entry() {
        Ok(()) => (|| {
            if !cfg.generate_imports {
                return Ok(());
            }
            let Some(direct) = declarations.get(&alias.target) else {
                return Ok(());
            };
            if direct.kind == DeclarationKind::Alias
                || direct.availability != Availability::Enabled
                || direct.alias_origin.is_some()
            {
                return Ok(());
            }
            meter.charge(1)?;
            let lookup_cfg = Config {
                traverse_submodules: true,
                ..cfg.clone()
            };
            let mut callback_error = None;
            let resolved = Module::resolve_emitted_rust_path_observed(
                modules,
                &alias.origin,
                &lookup_cfg,
                import_mode,
                &mut Vec::new(),
                &mut Vec::new(),
                &mut |_, _, _| {
                    if callback_error.is_none() {
                        if let Err(error) = meter.charge(3) {
                            callback_error = Some(error);
                        }
                    }
                },
            );
            if let Some(error) = callback_error {
                return Err(error);
            }
            let Ok(Some((canonical, _, _))) = resolved else {
                return Ok(());
            };
            let Some(target) = declarations
                .get(&canonical)
                .filter(|target| target.kind != DeclarationKind::Alias)
            else {
                return Ok(());
            };
            if target.availability != Availability::Enabled {
                return Ok(());
            }
            meter.charge(1)?;
            let canonical = target
                .inherited_from
                .clone()
                .unwrap_or_else(|| target.path.clone());
            if canonical == alias.target {
                return Ok(());
            }
            if let Some(direct) = declarations.get_mut(&alias.target) {
                meter.charge(1)?;
                direct.add_edge(EdgeKind::Export, canonical);
            }
            Ok(())
        })(),
        Err(error) => Err(error),
    };
    match meter.exit() {
        Err(error) => Err(error),
        Ok(()) => result,
    }
}

#[derive(Default)]
struct Capture {
    declarations: BTreeMap<Path, Declaration>,
    aliases: Vec<AliasSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AliasSpec {
    origin: Path,
    target: Path,
    owner: Path,
    canonical_origin: Option<Path>,
}

fn collect_classes<'a>(
    module: &'a ModuleIr,
    classes: &mut BTreeMap<String, &'a crate::schema::ClassIr>,
) {
    for class in &module.classes {
        classes.insert(class.name.clone(), class);
    }
    for submodule in &module.submodules {
        collect_classes(submodule, classes);
    }
}

impl Capture {
    fn inherited_nested_aliases(
        &mut self,
        schema: &crate::schema::SchemaIr,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        let mut classes = BTreeMap::<String, &crate::schema::ClassIr>::new();
        for module in &schema.modules {
            collect_classes(module, &mut classes);
        }
        let mut nested = classes
            .keys()
            .filter_map(|path| {
                let (owner, _) = path.rsplit_once('.')?;
                classes
                    .contains_key(owner)
                    .then_some((owner.to_owned(), path.clone()))
            })
            .fold(
                BTreeMap::<String, Vec<String>>::new(),
                |mut map, (owner, child)| {
                    map.entry(owner).or_default().push(child);
                    map
                },
            );
        for children in nested.values_mut() {
            children.sort();
        }
        let mut plans = Vec::<(String, String, String)>::new();
        let mut planned_aliases = BTreeSet::new();
        for (class_path, class) in &classes {
            let mut seen_bases = BTreeSet::new();
            let mut pending = class.base_classes.iter().rev().cloned().collect::<Vec<_>>();
            while let Some(base) = pending.pop() {
                meter.visit()?;
                if !seen_bases.insert(base.clone()) {
                    continue;
                }
                if let Some(base_class) = classes.get(&base) {
                    for ancestor in base_class.base_classes.iter().rev() {
                        pending.push(ancestor.clone());
                    }
                }
                let Some(children) = nested.get(&base) else {
                    continue;
                };
                for child in children {
                    meter.visit()?;
                    let leaf = child.rsplit('.').next().ok_or_else(|| meter.overflow())?;
                    let alias = format!("{class_path}.{leaf}");
                    if classes.contains_key(&alias) || !planned_aliases.insert(alias.clone()) {
                        continue;
                    }
                    plans.push((child.clone(), alias, class_path.clone()));
                }
            }
        }
        meter.charge(plans.len())?;
        for (origin, target, owner) in plans {
            meter.visit()?;
            self.aliases.push(AliasSpec {
                origin: Path::from_py(&origin),
                target: Path::from_py(&target),
                owner: Path::from_py(&owner),
                canonical_origin: Some(Path::from_py(&origin)),
            });
        }
        Ok(())
    }

    fn finish_metered(
        mut self,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceInventory, SelectionResourceError> {
        self.expand_class_aliases(meter)?;
        let additional = self
            .aliases
            .len()
            .checked_mul(4)
            .ok_or_else(|| meter.overflow())?;
        meter.charge(additional)?;
        let aliases = std::mem::take(&mut self.aliases);
        for alias in &aliases {
            meter.visit()?;
            self.insert_alias(
                &alias.target,
                &alias.origin,
                alias.canonical_origin.clone(),
                &alias.owner,
            );
        }
        Ok(SourceInventory {
            declarations: self.declarations,
            aliases,
            live: None,
        })
    }

    /// Give every class alias the same finite descendant surface as its canonical class.
    fn expand_class_aliases(
        &mut self,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        for alias in &mut self.aliases {
            meter.visit()?;
            if self
                .declarations
                .get(&alias.origin)
                .is_some_and(|declaration| declaration.kind == DeclarationKind::Class)
                && alias.canonical_origin.is_none()
            {
                meter.charge(1)?;
                alias.canonical_origin = Some(alias.origin.clone());
            }
        }
        let mut targets = self
            .aliases
            .iter()
            .map(|alias| alias.target.clone())
            .collect::<BTreeSet<_>>();
        let mut plans = Vec::new();
        for alias in &self.aliases {
            meter.visit()?;
            if self
                .declarations
                .get(&alias.origin)
                .is_none_or(|declaration| declaration.kind != DeclarationKind::Class)
            {
                continue;
            }
            for path in self.declarations.keys() {
                meter.visit()?;
                if path == &alias.origin || !path.starts_with(&alias.origin) {
                    continue;
                }
                let suffix = Path::from(&path[alias.origin.len()..]);
                let target = alias.target.concat(&suffix);
                if self.declarations.contains_key(&target) || !targets.insert(target.clone()) {
                    continue;
                }
                let Some(owner) = target.parent() else {
                    continue;
                };
                plans.push(AliasSpec {
                    origin: path.clone(),
                    target,
                    owner,
                    canonical_origin: Some(path.clone()),
                });
            }
        }
        meter.charge(plans.len())?;
        self.aliases.extend(plans);
        Ok(())
    }

    #[allow(dead_code)]
    fn finish(mut self) -> SourceInventory {
        let aliases = std::mem::take(&mut self.aliases);
        for alias in &aliases {
            self.insert_alias(
                &alias.target,
                &alias.origin,
                alias.canonical_origin.clone(),
                &alias.owner,
            );
        }
        SourceInventory {
            declarations: self.declarations,
            aliases,
            live: None,
        }
    }

    fn insert(&mut self, declaration: Declaration) {
        if let Entry::Vacant(entry) = self.declarations.entry(declaration.path.clone()) {
            entry.insert(declaration);
        }
    }

    fn insert_alias(
        &mut self,
        target: &Path,
        origin: &Path,
        canonical_origin: Option<Path>,
        owner: &Path,
    ) {
        if let Some(declaration) = self.declarations.get_mut(target) {
            if declaration.kind == DeclarationKind::Alias {
                declaration
                    .alias_origin
                    .get_or_insert_with(|| origin.clone());
                if canonical_origin.is_some() {
                    declaration.canonical_origin = canonical_origin;
                }
            }
            return;
        }
        let mut declaration = Declaration::new(
            target.clone(),
            DeclarationKind::Alias,
            Some(owner.clone()),
            owner.clone(),
        );
        declaration.alias_origin = Some(origin.clone());
        declaration.canonical_origin = canonical_origin;
        declaration.add_edge(EdgeKind::Owner, owner.clone());
        self.insert(declaration);
        self.scope_member(owner, target);
    }

    #[allow(dead_code)]
    fn ensure_module(&mut self, path: &Path) {
        for length in 1..=path.len() {
            let prefix = Path::from(&path[..length]);
            if !self.declarations.contains_key(&prefix) {
                let owner = prefix.parent();
                let mut declaration = Declaration::new(
                    prefix.clone(),
                    DeclarationKind::Module,
                    owner.clone(),
                    prefix.clone(),
                );
                if let Some(owner) = owner {
                    declaration.add_edge(EdgeKind::Owner, owner.clone());
                }
                self.insert(declaration);
            }
            if let Some(owner) = prefix.parent() {
                if let Some(declaration) = self.declarations.get_mut(&prefix) {
                    declaration.add_edge(EdgeKind::Owner, owner.clone());
                }
                if let Some(parent) = self.declarations.get_mut(&owner) {
                    parent.add_edge(EdgeKind::ScopeMember, prefix.clone());
                }
            }
        }
    }

    #[allow(dead_code)]
    fn module(&mut self, module: &ModuleIr) {
        let module_path = Path::from_py(&module.name);
        self.ensure_module(&module_path);
        for class in &module.classes {
            self.class(module_path.clone(), class);
        }
        for py_enum in &module.enums {
            let path = Path::from_py(&py_enum.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Enum,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member(&module_path, &path);
        }
        for function in &module.functions {
            let path = Path::from_py(&function.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Function(function_kind(&function.kind)),
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member(&module_path, &path);
        }
        for property in &module.properties {
            let path = Path::from_py(&property.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Property,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member(&module_path, &path);
        }
        for type_var in &module.type_vars {
            let path = Path::from_py(type_var);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::TypeVariable,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member(&module_path, &path);
        }
        for import in &module.imports {
            if import.origin == import.target {
                continue;
            }
            self.aliases.push(AliasSpec {
                origin: Path::from_py(&import.origin),
                target: Path::from_py(&import.target),
                owner: module_path.clone(),
                canonical_origin: None,
            });
        }
        for submodule in &module.submodules {
            self.module(submodule);
            let child = Path::from_py(&submodule.name);
            self.scope_member(&module_path, &child);
        }
    }

    fn module_metered(
        &mut self,
        module: &ModuleIr,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        let shape = module_shape(module, meter)?;
        meter.charge(shape)?;
        self.module_metered_inner(module, meter)?;
        Ok(())
    }

    fn module_metered_inner(
        &mut self,
        module: &ModuleIr,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        let module_path = {
            meter.visit()?;
            Path::from_py(&module.name)
        };
        self.ensure_module_metered(&module_path, meter)?;
        for class in &module.classes {
            self.class_metered(module_path.clone(), class, meter)?;
        }
        for py_enum in &module.enums {
            meter.visit()?;
            let path = Path::from_py(&py_enum.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Enum,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&module_path, &path, meter)?;
        }
        for function in &module.functions {
            meter.visit()?;
            let path = Path::from_py(&function.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Function(function_kind(&function.kind)),
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&module_path, &path, meter)?;
        }
        for property in &module.properties {
            meter.visit()?;
            let path = Path::from_py(&property.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Property,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&module_path, &path, meter)?;
        }
        for type_var in &module.type_vars {
            meter.visit()?;
            let path = Path::from_py(type_var);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::TypeVariable,
                Some(module_path.clone()),
                module_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, module_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&module_path, &path, meter)?;
        }
        for import in &module.imports {
            if import.origin == import.target {
                continue;
            }
            meter.visit()?;
            self.aliases.push(AliasSpec {
                origin: Path::from_py(&import.origin),
                target: Path::from_py(&import.target),
                owner: module_path.clone(),
                canonical_origin: None,
            });
        }
        for submodule in &module.submodules {
            self.module_metered_inner(submodule, meter)?;
            meter.visit()?;
            let child = Path::from_py(&submodule.name);
            self.scope_member_metered(&module_path, &child, meter)?;
        }
        Ok(())
    }

    fn ensure_module_metered(
        &mut self,
        path: &Path,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        for length in 1..=path.len() {
            meter.visit()?;
            let prefix = Path::from(&path[..length]);
            if !self.declarations.contains_key(&prefix) {
                let owner = prefix.parent();
                let mut declaration = Declaration::new(
                    prefix.clone(),
                    DeclarationKind::Module,
                    owner.clone(),
                    prefix.clone(),
                );
                if let Some(owner) = owner {
                    declaration.add_edge(EdgeKind::Owner, owner.clone());
                }
                self.insert(declaration);
            }
            if let Some(owner) = prefix.parent() {
                if let Some(declaration) = self.declarations.get_mut(&prefix) {
                    declaration.add_edge(EdgeKind::Owner, owner.clone());
                }
                if let Some(parent) = self.declarations.get_mut(&owner) {
                    parent.add_edge(EdgeKind::ScopeMember, prefix.clone());
                }
            }
        }
        Ok(())
    }

    fn class_metered(
        &mut self,
        module_path: Path,
        class: &ClassIr,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        let class_path = Path::from_py(&class.name);
        let mut declaration = Declaration::new(
            class_path.clone(),
            DeclarationKind::Class,
            Some(module_path.clone()),
            module_path.clone(),
        );
        declaration.add_edge(EdgeKind::Owner, module_path.clone());
        for base in &class.base_classes {
            meter.visit()?;
            declaration.add_edge(EdgeKind::Ancestor, Path::from_py(base));
        }
        self.insert(declaration);
        self.scope_member_metered(&module_path, &class_path, meter)?;
        for method in &class.methods {
            meter.visit()?;
            let path = qualify_member(&class_path, &method.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Method(function_kind(&method.kind)),
                Some(class_path.clone()),
                class_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, class_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&class_path, &path, meter)?;
        }
        for property in &class.properties {
            meter.visit()?;
            let path = qualify_member(&class_path, &property.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Property,
                Some(class_path.clone()),
                class_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, class_path.clone());
            self.insert(declaration);
            self.scope_member_metered(&class_path, &path, meter)?;
        }
        Ok(())
    }

    fn scope_member_metered(
        &mut self,
        scope: &Path,
        member: &Path,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        self.scope_member(scope, member);
        Ok(())
    }

    #[allow(dead_code)]
    fn class(&mut self, module_path: Path, class: &ClassIr) {
        let class_path = Path::from_py(&class.name);
        let mut declaration = Declaration::new(
            class_path.clone(),
            DeclarationKind::Class,
            Some(module_path.clone()),
            module_path.clone(),
        );
        declaration.add_edge(EdgeKind::Owner, module_path.clone());
        for base in &class.base_classes {
            declaration.add_edge(EdgeKind::Ancestor, Path::from_py(base));
        }
        self.insert(declaration);
        self.scope_member(&module_path, &class_path);
        for method in &class.methods {
            let path = qualify_member(&class_path, &method.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Method(function_kind(&method.kind)),
                Some(class_path.clone()),
                class_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, class_path.clone());
            self.insert(declaration);
            self.scope_member(&class_path, &path);
        }
        for property in &class.properties {
            let path = qualify_member(&class_path, &property.name);
            let mut declaration = Declaration::new(
                path.clone(),
                DeclarationKind::Property,
                Some(class_path.clone()),
                class_path.clone(),
            );
            declaration.add_edge(EdgeKind::Owner, class_path.clone());
            self.insert(declaration);
            self.scope_member(&class_path, &path);
        }
    }

    fn scope_member(&mut self, scope: &Path, member: &Path) {
        if let Some(declaration) = self.declarations.get_mut(scope) {
            declaration.add_edge(EdgeKind::ScopeMember, member.clone());
        }
    }
}

fn qualify_member(owner: &Path, member: &str) -> Path {
    let path = Path::from_py(member);
    if member.contains('.') {
        path
    } else {
        owner.concat(&path)
    }
}

fn module_shape(
    module: &ModuleIr,
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    meter.visit()?;
    let mut shape = 1usize;
    shape = shape
        .checked_add(module.classes.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(module.enums.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(module.functions.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(module.properties.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(module.type_vars.len())
        .ok_or_else(|| meter.overflow())?;
    shape = shape
        .checked_add(
            module
                .imports
                .len()
                .checked_mul(2)
                .ok_or_else(|| meter.overflow())?,
        )
        .ok_or_else(|| meter.overflow())?;
    for class in &module.classes {
        meter.visit()?;
        shape = shape.checked_add(1).ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(class.base_classes.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(
                class
                    .methods
                    .len()
                    .checked_mul(2)
                    .ok_or_else(|| meter.overflow())?,
            )
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(
                class
                    .properties
                    .len()
                    .checked_mul(2)
                    .ok_or_else(|| meter.overflow())?,
            )
            .ok_or_else(|| meter.overflow())?;
    }
    for child in &module.submodules {
        shape = shape
            .checked_add(module_shape(child, meter)?)
            .ok_or_else(|| meter.overflow())?;
    }
    Ok(shape)
}

fn function_kind(kind: &FunctionKindIr) -> CallableKind {
    match kind {
        FunctionKindIr::Function => CallableKind::Function,
        FunctionKindIr::Closure => CallableKind::Closure,
        FunctionKindIr::Method { method_type } => method_kind(method_type),
    }
}

fn method_kind(kind: &MethodKindIr) -> CallableKind {
    match kind {
        MethodKindIr::Instance => CallableKind::Instance,
        MethodKindIr::Class => CallableKind::Class,
        MethodKindIr::Static => CallableKind::Static,
        MethodKindIr::Constructor => CallableKind::Constructor,
        MethodKindIr::Callable => CallableKind::Callable,
        MethodKindIr::Unknown => CallableKind::Unknown,
    }
}

fn supported_name(declaration: &Declaration) -> bool {
    use crate::syntax::naming::{SymbolKind, rust_ident};
    let kind = match declaration.kind {
        DeclarationKind::Module => SymbolKind::Module,
        DeclarationKind::Class => SymbolKind::Class,
        DeclarationKind::Enum => SymbolKind::Enum,
        DeclarationKind::TypeVariable => SymbolKind::TypeVar,
        DeclarationKind::Function(_) | DeclarationKind::Method(_) | DeclarationKind::Property => {
            SymbolKind::Function
        }
        DeclarationKind::Alias => return true,
    };
    rust_ident(declaration.path.name(), kind).is_some()
}

fn availability_for_member(
    declaration: &Declaration,
    enabled_by_config: bool,
    states: &BTreeMap<Path, Availability>,
    present: bool,
) -> Availability {
    if !enabled_by_config {
        return Availability::Disabled;
    }
    match declaration
        .owner
        .as_ref()
        .and_then(|owner| states.get(owner))
    {
        Some(Availability::Enabled) if present && supported_name(declaration) => {
            Availability::Enabled
        }
        Some(Availability::Enabled | Availability::Unsupported) => Availability::Unsupported,
        _ => Availability::Disabled,
    }
}

fn direct_class_members_metered(
    declarations: &BTreeMap<Path, Declaration>,
    meter: &mut SelectionMeter<'_>,
) -> Result<BTreeMap<Path, BTreeMap<String, Path>>, SelectionResourceError> {
    let mut members = BTreeMap::<Path, BTreeMap<String, Path>>::new();
    for declaration in declarations.values() {
        meter.visit()?;
        if declaration
            .owner
            .as_ref()
            .is_none_or(|owner| declaration.scope != *owner)
            || !matches!(
                declaration.kind,
                DeclarationKind::Method(_) | DeclarationKind::Property
            )
            || declaration.inherited_from.is_some()
        {
            continue;
        }
        let owner = declaration.owner.clone().unwrap_or_else(|| unreachable!());
        members.entry(owner).or_default().insert(
            declaration.path.name().as_py().to_owned(),
            declaration.path.clone(),
        );
    }
    Ok(members)
}

#[derive(Default)]
struct ModelIndex<'a> {
    modules: BTreeSet<Path>,
    classes: BTreeMap<Path, &'a Class>,
    enums: BTreeSet<Path>,
    functions: BTreeSet<Path>,
    properties: BTreeSet<Path>,
    type_vars: BTreeSet<Path>,
}

impl<'a> ModelIndex<'a> {
    #[allow(dead_code)]
    fn new(modules: &'a [Module]) -> Self {
        let mut index = Self::default();
        index.modules_recursive(modules);
        index
    }

    fn new_metered(
        modules: &'a [Module],
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SelectionResourceError> {
        meter.visit()?;
        let shape = model_index_shape(modules, meter)?;
        meter.charge(shape)?;
        let mut index = Self::default();
        index.modules_recursive_metered(modules, meter)?;
        Ok(index)
    }

    #[allow(dead_code)]
    fn modules_recursive(&mut self, modules: &'a [Module]) {
        for module in modules {
            self.modules.insert(module.name.clone());
            self.enums
                .extend(module.enums.iter().map(|py_enum| py_enum.name.clone()));
            self.classes.extend(
                module
                    .classes
                    .iter()
                    .map(|class| (class.name.clone(), class)),
            );
            self.functions.extend(
                module
                    .functions
                    .iter()
                    .map(|function| function.name.clone()),
            );
            self.properties.extend(
                module
                    .properties
                    .iter()
                    .map(|property| property.name.clone()),
            );
            self.type_vars.extend(
                module
                    .type_vars
                    .iter()
                    .map(|type_var| type_var.name.clone()),
            );
            self.modules_recursive(&module.submodules);
        }
    }

    fn modules_recursive_metered(
        &mut self,
        modules: &'a [Module],
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        for module in modules {
            meter.visit()?;
            self.modules.insert(module.name.clone());
            for py_enum in &module.enums {
                meter.visit()?;
                self.enums.insert(py_enum.name.clone());
            }
            for class in &module.classes {
                meter.visit()?;
                self.classes.insert(class.name.clone(), class);
            }
            for function in &module.functions {
                meter.visit()?;
                self.functions.insert(function.name.clone());
            }
            for property in &module.properties {
                meter.visit()?;
                self.properties.insert(property.name.clone());
            }
            for type_var in &module.type_vars {
                meter.visit()?;
                self.type_vars.insert(type_var.name.clone());
            }
            self.modules_recursive_metered(&module.submodules, meter)?;
        }
        Ok(())
    }
}

fn model_index_shape(
    modules: &[Module],
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    let mut shape = 0usize;
    for module in modules {
        meter.visit()?;
        shape = shape.checked_add(1).ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(module.classes.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(module.enums.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(module.functions.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(module.properties.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(module.type_vars.len())
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(model_index_shape(&module.submodules, meter)?)
            .ok_or_else(|| meter.overflow())?;
    }
    Ok(shape)
}

fn import_mode_shape(mode: &ImportMode) -> usize {
    match mode {
        ImportMode::Live { .. } => 1,
        ImportMode::Static(paths) => paths.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::{Cause, Extent, Visit, acquisition::BlockedKind};
    use crate::{
        annotation::AnnotationFacts,
        normalized::{AcquisitionFacts, NormalizationInput, normalize},
        resource::{BudgetTracker, GenerationBudget},
        schema::{
            ClassIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
            MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
        },
        schema_validation::validate_schema,
        syntax::{IrSchemaAnnotations, Module},
    };

    fn function(name: &str, kind: FunctionKindIr) -> FunctionIr {
        FunctionIr {
            name: name.to_owned(),
            kind,
            params: Vec::new(),
            return_type: String::new(),
            docstring: None,
        }
    }

    fn method(name: &str, kind: MethodKindIr) -> FunctionIr {
        let params = match kind {
            MethodKindIr::Instance | MethodKindIr::Constructor | MethodKindIr::Callable => {
                vec![ParameterIr {
                    name: "self".to_owned(),
                    kind: ParameterKindIr::PositionalOrKeyword,
                    annotation: String::new(),
                    has_default: false,
                }]
            }
            MethodKindIr::Class | MethodKindIr::Static | MethodKindIr::Unknown => Vec::new(),
        };
        FunctionIr {
            name: name.to_owned(),
            kind: FunctionKindIr::Method { method_type: kind },
            params,
            return_type: String::new(),
            docstring: None,
        }
    }

    fn property(name: &str) -> PropertyIr {
        PropertyIr {
            name: name.to_owned(),
            py_type: String::new(),
            setter_type: None,
            readonly: true,
            docstring: None,
            setter_docstring: None,
        }
    }

    fn class(
        name: &str,
        bases: &[&str],
        methods: Vec<FunctionIr>,
        properties: Vec<PropertyIr>,
    ) -> ClassIr {
        ClassIr {
            name: name.to_owned(),
            base_classes: bases.iter().map(|base| (*base).to_owned()).collect(),
            docstring: None,
            methods,
            properties,
        }
    }

    fn module(
        name: &str,
        classes: Vec<ClassIr>,
        enums: Vec<EnumIr>,
        functions: Vec<FunctionIr>,
        properties: Vec<PropertyIr>,
        imports: Vec<ImportIr>,
    ) -> ModuleIr {
        ModuleIr {
            name: name.to_owned(),
            docstring: None,
            is_package: true,
            classes,
            enums,
            functions,
            properties,
            submodules: Vec::new(),
            prelude: Vec::new(),
            imports,
            type_vars: Vec::new(),
        }
    }

    fn fixture() -> SchemaIr {
        let mut backend = module(
            "backend",
            vec![
                class(
                    "backend.Base",
                    &[],
                    vec![method("base", MethodKindIr::Instance)],
                    vec![property("base_value")],
                ),
                class(
                    "backend.Child",
                    &["backend.Base"],
                    vec![
                        method("base", MethodKindIr::Static),
                        method("__init__", MethodKindIr::Constructor),
                        method("__call__", MethodKindIr::Callable),
                        method("unknown", MethodKindIr::Unknown),
                    ],
                    vec![property("value")],
                ),
            ],
            vec![EnumIr {
                name: "backend.Color".to_owned(),
                kind: EnumKindIr::Enum,
                variants: vec![EnumVariantIr {
                    py_name: "RED".to_owned(),
                    value_repr: "1".to_owned(),
                }],
                aliases: Vec::new(),
                docstring: None,
                is_flag: false,
                is_open: false,
                string_backed: false,
                plain_mirror: false,
            }],
            vec![function("backend.run", FunctionKindIr::Function)],
            vec![property("backend.answer")],
            Vec::new(),
        );
        backend.type_vars.push("backend.T".to_owned());
        SchemaIr {
            modules: vec![
                backend,
                module(
                    "api",
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    vec![
                        ImportIr {
                            origin: "backend.Child".to_owned(),
                            target: "api.PublicChild".to_owned(),
                        },
                        ImportIr {
                            origin: "backend.T".to_owned(),
                            target: "api.PublicT".to_owned(),
                        },
                        ImportIr {
                            origin: "missing.External".to_owned(),
                            target: "api.Missing".to_owned(),
                        },
                    ],
                ),
            ],
        }
    }

    fn shadow_fixture(ancestor_kind: MethodKindIr, own_kind: Option<MethodKindIr>) -> SchemaIr {
        let mut own_methods = vec![method("bar", MethodKindIr::Instance)];
        if let Some(kind) = own_kind {
            own_methods.push(method("foo", kind));
        }
        SchemaIr {
            modules: vec![module(
                "shadow",
                vec![
                    class(
                        "shadow.A",
                        &[],
                        vec![
                            method("foo", ancestor_kind),
                            method("unrelated", MethodKindIr::Instance),
                        ],
                        Vec::new(),
                    ),
                    class("shadow.B", &["shadow.A"], own_methods, Vec::new()),
                ],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
        }
    }

    fn c3_shadow_fixture() -> SchemaIr {
        SchemaIr {
            modules: vec![module(
                "c3",
                vec![
                    class(
                        "c3.A",
                        &[],
                        vec![method("foo", MethodKindIr::Instance)],
                        Vec::new(),
                    ),
                    class(
                        "c3.B",
                        &["c3.A"],
                        vec![method("foo", MethodKindIr::Instance)],
                        Vec::new(),
                    ),
                    class("c3.C", &["c3.A"], Vec::new(), Vec::new()),
                    class(
                        "c3.D",
                        &["c3.B", "c3.C"],
                        vec![method("bar", MethodKindIr::Instance)],
                        Vec::new(),
                    ),
                ],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
        }
    }

    fn prepared(schema: SchemaIr, cfg: &Config) -> (SourceInventory, Vec<Module>) {
        let validated = validate_schema(&schema, cfg).unwrap();
        let inventory = SourceInventory::from_validated(validated);
        let annotations = IrSchemaAnnotations::new(&schema.modules);
        let mut facts = AnnotationFacts::default();
        let modules = schema
            .modules
            .iter()
            .map(|module| Module::from_ir_in_schema(cfg, module, &annotations, &mut facts))
            .collect::<crate::Result<Vec<_>>>()
            .unwrap();
        let normalized = normalize(
            NormalizationInput {
                acquisition: AcquisitionFacts::external_ir(vec!["selection-test".to_owned()], None)
                    .with_annotations(facts),
                config: cfg.clone(),
                modules,
                dependency_diagnostics: Vec::new(),
                live_parents: Vec::new(),
            },
            &BudgetTracker::new(GenerationBudget::default()),
        )
        .unwrap();
        (inventory, normalized.primary().graph().modules().to_vec())
    }

    #[test]
    fn source_inventory_has_canonical_roots_and_callable_kinds() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(fixture(), &cfg);
        assert!(
            inventory
                .declarations()
                .any(|declaration| declaration.path.to_py() == "backend.Color")
        );
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert!(projection.graph().nodes.contains_key("backend"));
        assert_eq!(
            projection
                .inventory()
                .declaration("backend.Color")
                .unwrap()
                .kind,
            DeclarationKind::Enum
        );
        assert_eq!(projection.declaration("backend.__missing__"), None);
        assert_eq!(
            projection
                .declaration("backend.Child.__init__")
                .unwrap()
                .kind,
            DeclarationKind::Method(CallableKind::Constructor)
        );
        assert_eq!(
            projection
                .declaration("backend.Child.__call__")
                .unwrap()
                .kind,
            DeclarationKind::Method(CallableKind::Callable)
        );
        assert_eq!(
            projection
                .declaration("backend.Child.unknown")
                .unwrap()
                .kind,
            DeclarationKind::Method(CallableKind::Unknown)
        );
        assert_eq!(
            projection
                .declaration("backend.Child.unknown")
                .unwrap()
                .availability,
            Availability::Unsupported
        );
        assert_eq!(
            projection.declaration("backend.Child.value").unwrap().kind,
            DeclarationKind::Property
        );
        assert_eq!(
            projection.declaration("backend.Color").unwrap().kind,
            DeclarationKind::Enum
        );
        assert_eq!(
            projection.declaration("backend.T").unwrap().availability,
            Availability::Enabled
        );
        assert!(projection.declaration("backend.Color.RED").is_none());
    }

    #[test]
    fn enum_class_fallback_uses_the_class_generation_gate() {
        let cfg = Config {
            enum_ir_class_fallback: true,
            ..Config::default()
        };
        let schema = SchemaIr {
            modules: vec![module(
                "fallback",
                Vec::new(),
                vec![EnumIr {
                    name: "fallback.Empty".to_owned(),
                    kind: EnumKindIr::Enum,
                    variants: Vec::new(),
                    aliases: Vec::new(),
                    docstring: None,
                    is_flag: false,
                    is_open: false,
                    string_backed: false,
                    plain_mirror: false,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
        };
        let (inventory, modules) = prepared(schema.clone(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection
                .declaration("fallback.Empty")
                .unwrap()
                .availability,
            Availability::Enabled
        );
        assert!(
            projection
                .select(&["fallback.Empty"], ReferencedTypes::Include)
                .is_ok()
        );
        let cfg = Config {
            generate_classes: false,
            ..cfg
        };
        let (inventory, modules) = prepared(schema, &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection.select(&["fallback.Empty"], ReferencedTypes::Include),
            Err(SourceSelectionError::DisabledRoot(
                "fallback.Empty".to_owned()
            ))
        );
    }

    #[test]
    fn source_projection_replays_c3_owner_and_shadow_facts() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let own_shadow = projection.declaration("backend.Child.base").unwrap();
        assert_eq!(own_shadow.owner.as_ref().unwrap().to_py(), "backend.Child");
        assert_eq!(own_shadow.scope.to_py(), "backend.Child");
        assert!(own_shadow.inherited_from.is_none());
        let inherited = projection.declaration("backend.Child.base_value").unwrap();
        assert_eq!(inherited.owner.as_ref().unwrap().to_py(), "backend.Base");
        assert_eq!(inherited.scope.to_py(), "backend.Child");
        assert_eq!(
            inherited.inherited_from.as_ref().unwrap().to_py(),
            "backend.Base.base_value"
        );
        let selection = projection
            .select(&["backend.Child"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(
            selection.selection.retained,
            BTreeMap::from(
                [
                    ("backend", Extent::Structure),
                    ("backend.Base", Extent::Structure),
                    ("backend.Base.base_value", Extent::Surface),
                    ("backend.Child", Extent::Surface),
                    ("backend.Child.base", Extent::Surface),
                    ("backend.Child.base_value", Extent::Surface),
                    ("backend.Child.value", Extent::Surface),
                    ("backend.Child.__init__", Extent::Surface),
                    ("backend.Child.__call__", Extent::Surface),
                ]
                .map(|(path, extent)| (path.to_owned(), extent))
            )
        );
    }

    #[test]
    fn retained_ancestor_trait_requires_its_own_shadow_only() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(
            shadow_fixture(MethodKindIr::Instance, Some(MethodKindIr::Instance)),
            &cfg,
        );
        let projection = inventory.project(&modules, &cfg).unwrap();
        let selection = projection
            .select(&["shadow.A.foo", "shadow.B.bar"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(
            selection.selection.retained["shadow.A.foo"],
            Extent::Surface
        );
        assert_eq!(
            selection.selection.retained["shadow.B.foo"],
            Extent::Surface
        );
        assert!(
            !selection
                .selection
                .retained
                .contains_key("shadow.B.unrelated")
        );
        let reasons = selection.selection.reason_chain("shadow.B.foo").unwrap();
        assert!(matches!(
            reasons.last().map(|(_, cause)| cause),
            Some(Cause::Dependency {
                from,
                kind: EdgeKind::Shadow,
            }) if from.symbol == "shadow.B"
        ));
    }

    #[test]
    fn disabled_or_unsupported_shadows_reject_the_candidate() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(
            shadow_fixture(MethodKindIr::Instance, Some(MethodKindIr::Unknown)),
            &cfg,
        );
        let projection = inventory.project(&modules, &cfg).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                projection.select(&["shadow.A.foo", "shadow.B.bar"], policy),
                Err(SourceSelectionError::UnsupportedDependency {
                    source: "shadow.B".to_owned(),
                    target: "shadow.B.foo".to_owned(),
                    kind: EdgeKind::Shadow,
                })
            );
        }

        let mut schema = shadow_fixture(MethodKindIr::Instance, None);
        schema.modules[0].classes[1]
            .properties
            .push(property("foo"));
        let cfg = Config {
            generate_properties: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(schema, &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                projection.select(&["shadow.A.foo", "shadow.B.bar"], policy),
                Err(SourceSelectionError::Kernel(
                    SelectionError::DisabledDependency {
                        source: "shadow.B".to_owned(),
                        target: "shadow.B.foo".to_owned(),
                        kind: EdgeKind::Shadow,
                    }
                ))
            );
        }
    }

    #[test]
    fn nearer_c3_shadow_winner_is_retained_without_unrelated_surface() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(c3_shadow_fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let selection = projection
            .select(&["c3.A.foo", "c3.D.bar"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(selection.selection.retained["c3.B.foo"], Extent::Surface);
        assert_eq!(selection.selection.retained["c3.D.foo"], Extent::Surface);
        assert!(!selection.selection.retained.contains_key("c3.C.foo"));
        assert_eq!(
            selection
                .inventory
                .declaration("c3.D.foo")
                .unwrap()
                .inherited_from
                .as_ref()
                .unwrap()
                .to_py(),
            "c3.B.foo"
        );
        let reasons = selection.selection.reason_chain("c3.D.foo").unwrap();
        assert!(reasons.iter().any(|(_, cause)| matches!(
            cause,
            Cause::Dependency {
                kind: EdgeKind::Shadow,
                ..
            }
        )));
    }

    #[test]
    fn static_ancestor_members_do_not_create_shadows() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(shadow_fixture(MethodKindIr::Static, None), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let selection = projection
            .select(&["shadow.A.foo", "shadow.B.bar"], ReferencedTypes::Include)
            .unwrap();
        assert!(!selection.selection.retained.contains_key("shadow.B.foo"));
    }

    #[test]
    fn dependency_extensions_reuse_inventory_and_keep_permutations_stable() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(
            shadow_fixture(MethodKindIr::Instance, Some(MethodKindIr::Instance)),
            &cfg,
        );
        let projection = inventory.project(&modules, &cfg).unwrap();
        let ordinary = projection
            .select(&["shadow.A.foo", "shadow.B.bar"], ReferencedTypes::Include)
            .unwrap();
        let permuted = projection
            .select(&["shadow.B.bar", "shadow.A.foo"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(ordinary.selection, permuted.selection);

        let left = projection
            .select(&["shadow.B.bar"], ReferencedTypes::Dynamic)
            .unwrap()
            .extend_dependencies(
                &["shadow.B.bar"],
                ReferencedTypes::Dynamic,
                vec![
                    (
                        Path::from_py("shadow.B.bar"),
                        EdgeKind::Export,
                        Path::from_py("shadow.A.foo"),
                    ),
                    (
                        Path::from_py("shadow.B.bar"),
                        EdgeKind::Export,
                        Path::from_py("shadow.A.unrelated"),
                    ),
                ],
            )
            .unwrap();
        let right = projection
            .select(&["shadow.B.bar"], ReferencedTypes::Dynamic)
            .unwrap()
            .extend_dependencies(
                &["shadow.B.bar"],
                ReferencedTypes::Dynamic,
                vec![
                    (
                        Path::from_py("shadow.B.bar"),
                        EdgeKind::Export,
                        Path::from_py("shadow.A.unrelated"),
                    ),
                    (
                        Path::from_py("shadow.B.bar"),
                        EdgeKind::Export,
                        Path::from_py("shadow.A.foo"),
                    ),
                ],
            )
            .unwrap();
        assert_eq!(left.selection, right.selection);
        assert_eq!(left.selection.retained["shadow.A.foo"], Extent::Structure);
        assert_eq!(left.selection.retained["shadow.B.foo"], Extent::Surface);
        assert!(
            left.inventory
                .declaration("shadow.B.bar")
                .unwrap()
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::Export)
        );
    }

    #[test]
    fn source_projection_reports_missing_disabled_and_unsupported_roots() {
        let cfg = Config {
            generate_enums: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection.select(&["missing.Root"], ReferencedTypes::Include),
            Err(SourceSelectionError::MissingRoot("missing.Root".to_owned()))
        );
        assert_eq!(
            projection.select(&["backend.Color"], ReferencedTypes::Include),
            Err(SourceSelectionError::DisabledRoot(
                "backend.Color".to_owned()
            ))
        );
        assert_eq!(
            projection.select(&["api.Missing"], ReferencedTypes::Include),
            Err(SourceSelectionError::UnsupportedRoot(
                "api.Missing".to_owned()
            ))
        );
        assert_eq!(
            projection.select(&["backend::Child"], ReferencedTypes::Include),
            Err(SourceSelectionError::InvalidRoot(
                "backend::Child".to_owned()
            ))
        );
        let classes_disabled = Config {
            generate_classes: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(fixture(), &classes_disabled);
        let projection = inventory.project(&modules, &classes_disabled).unwrap();
        assert_eq!(
            projection.select(&["backend.Child.unknown"], ReferencedTypes::Include),
            Err(SourceSelectionError::DisabledRoot(
                "backend.Child.unknown".to_owned()
            ))
        );
    }

    #[test]
    fn disabled_unresolved_aliases_report_disabled_before_unsupported() {
        let cfg = Config {
            generate_imports: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                projection.select(&["api.Missing"], policy),
                Err(SourceSelectionError::DisabledRoot("api.Missing".to_owned()))
            );
            assert_eq!(
                projection.select(&["api.Missing.member"], policy),
                Err(SourceSelectionError::MissingRoot(
                    "api.Missing.member".to_owned()
                ))
            );
        }
    }

    #[test]
    fn aliases_of_disabled_definitions_are_disabled() {
        for (cfg, origin) in [
            (
                Config {
                    generate_classes: false,
                    ..Config::default()
                },
                "backend.Child",
            ),
            (
                Config {
                    generate_functions: false,
                    ..Config::default()
                },
                "backend.run",
            ),
            (
                Config {
                    generate_properties: false,
                    ..Config::default()
                },
                "backend.answer",
            ),
            (
                Config {
                    generate_enums: false,
                    ..Config::default()
                },
                "backend.Color",
            ),
            (
                Config {
                    generate_type_vars: false,
                    ..Config::default()
                },
                "backend.T",
            ),
            (
                Config {
                    generate_imports: false,
                    ..Config::default()
                },
                "backend.Child",
            ),
        ] {
            let mut schema = fixture();
            schema.modules[1].imports.extend([
                ImportIr {
                    origin: origin.to_owned(),
                    target: "api.Target".to_owned(),
                },
                ImportIr {
                    origin: "api.Target".to_owned(),
                    target: "api.Chain".to_owned(),
                },
            ]);
            let (inventory, modules) = prepared(schema, &cfg);
            let projection = inventory.project(&modules, &cfg).unwrap();
            for root in ["api.Target", "api.Chain"] {
                let declaration = projection.declaration(root).unwrap();
                assert_eq!(
                    declaration.canonical_origin.as_ref().unwrap().to_py(),
                    origin,
                    "{origin} through {root}"
                );
                assert!(
                    declaration.alias_origin.is_some(),
                    "missing alias route metadata for {origin} through {root}"
                );
                assert_eq!(
                    projection.select(&[root], ReferencedTypes::Include),
                    Err(SourceSelectionError::DisabledRoot(root.to_owned())),
                    "{origin} through {root}"
                );
            }
        }
    }

    #[test]
    fn disabled_direct_declaration_keeps_enabled_import_route() {
        let schema = SchemaIr {
            modules: vec![
                module(
                    "other",
                    vec![class("other.Target", &[], Vec::new(), Vec::new())],
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                ),
                module(
                    "api",
                    Vec::new(),
                    Vec::new(),
                    vec![function("api.Target", FunctionKindIr::Function)],
                    Vec::new(),
                    vec![ImportIr {
                        origin: "other.Target".to_owned(),
                        target: "api.Target".to_owned(),
                    }],
                ),
            ],
        };
        let cfg = Config {
            generate_functions: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(schema, &cfg);
        let before = format!("{inventory:?}");
        assert_eq!(
            inventory.declaration("api.Target").unwrap().kind,
            DeclarationKind::Function(CallableKind::Function)
        );
        let projection = inventory.project(&modules, &cfg).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            let selection = projection.select(&["api.Target"], policy).unwrap();
            assert_eq!(
                selection.selection.retained,
                BTreeMap::from(
                    [
                        ("api", Extent::Structure),
                        ("api.Target", Extent::Surface),
                        ("other", Extent::Structure),
                        ("other.Target", Extent::Surface),
                    ]
                    .map(|(path, extent)| (path.to_owned(), extent))
                )
            );
            let alias = selection.inventory.declaration("api.Target").unwrap();
            assert_eq!(alias.availability, Availability::Enabled);
            assert_eq!(alias.alias_origin.as_ref().unwrap().to_py(), "other.Target");
            assert_eq!(
                alias.canonical_origin.as_ref().unwrap().to_py(),
                "other.Target"
            );
        }
        assert_eq!(format!("{inventory:?}"), before);
        assert_eq!(
            projection.select(&["api.Target"], ReferencedTypes::Include),
            projection.select(&["api.Target"], ReferencedTypes::Include)
        );

        let imports_disabled = Config {
            generate_functions: false,
            generate_imports: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(
            SchemaIr {
                modules: vec![
                    module(
                        "other",
                        vec![class("other.Target", &[], Vec::new(), Vec::new())],
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    ),
                    module(
                        "api",
                        Vec::new(),
                        Vec::new(),
                        vec![function("api.Target", FunctionKindIr::Function)],
                        Vec::new(),
                        vec![ImportIr {
                            origin: "other.Target".to_owned(),
                            target: "api.Target".to_owned(),
                        }],
                    ),
                ],
            },
            &imports_disabled,
        );
        let projection = inventory.project(&modules, &imports_disabled).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                projection.select(&["api.Target"], policy),
                Err(SourceSelectionError::DisabledRoot("api.Target".to_owned()))
            );
        }
    }

    #[test]
    fn disabled_direct_class_routes_requested_members_through_module_alias() {
        let schema = SchemaIr {
            modules: vec![
                module(
                    "other",
                    Vec::new(),
                    Vec::new(),
                    vec![function("other.run", FunctionKindIr::Function)],
                    Vec::new(),
                    Vec::new(),
                ),
                module(
                    "api",
                    vec![class(
                        "api.Target",
                        &[],
                        vec![method("run", MethodKindIr::Instance)],
                        Vec::new(),
                    )],
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    vec![ImportIr {
                        origin: "other".to_owned(),
                        target: "api.Target".to_owned(),
                    }],
                ),
            ],
        };
        let cfg = Config {
            generate_classes: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(schema, &cfg);
        let before = format!("{inventory:?}");
        let projection = inventory.project(&modules, &cfg).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            let selection = projection.select(&["api.Target.run"], policy).unwrap();
            assert_eq!(
                selection.selection.retained,
                BTreeMap::from(
                    [
                        ("api", Extent::Structure),
                        ("api.Target", Extent::Structure),
                        ("api.Target.run", Extent::Surface),
                        ("other", Extent::Structure),
                        ("other.run", Extent::Surface),
                    ]
                    .map(|(path, extent)| (path.to_owned(), extent))
                )
            );
            assert_eq!(
                selection
                    .inventory
                    .declaration("api.Target.run")
                    .unwrap()
                    .alias_origin
                    .as_ref()
                    .unwrap()
                    .to_py(),
                "other.run"
            );
        }
        assert_eq!(format!("{inventory:?}"), before);

        let imports_disabled = Config {
            generate_classes: false,
            generate_imports: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(
            SchemaIr {
                modules: vec![
                    module(
                        "other",
                        Vec::new(),
                        Vec::new(),
                        vec![function("other.run", FunctionKindIr::Function)],
                        Vec::new(),
                        Vec::new(),
                    ),
                    module(
                        "api",
                        vec![class(
                            "api.Target",
                            &[],
                            vec![method("run", MethodKindIr::Instance)],
                            Vec::new(),
                        )],
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        vec![ImportIr {
                            origin: "other".to_owned(),
                            target: "api.Target".to_owned(),
                        }],
                    ),
                ],
            },
            &imports_disabled,
        );
        let projection = inventory.project(&modules, &imports_disabled).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                projection.select(&["api.Target.run"], policy),
                Err(SourceSelectionError::DisabledRoot(
                    "api.Target.run".to_owned()
                ))
            );
        }
    }

    #[test]
    fn enabled_direct_lookup_precedes_colliding_import_route() {
        let schema = SchemaIr {
            modules: vec![
                module(
                    "other",
                    vec![class("other.Target", &[], Vec::new(), Vec::new())],
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                ),
                module(
                    "api",
                    Vec::new(),
                    Vec::new(),
                    vec![function("api.Target", FunctionKindIr::Function)],
                    Vec::new(),
                    vec![ImportIr {
                        origin: "other.Target".to_owned(),
                        target: "api.Target".to_owned(),
                    }],
                ),
            ],
        };
        let cfg = Config::default();
        let (inventory, modules) = prepared(schema, &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let selection = projection
            .select(&["api.Target"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(
            selection.selection.retained,
            BTreeMap::from(
                [
                    ("api", Extent::Structure),
                    ("api.Target", Extent::Surface),
                    ("other", Extent::Structure),
                    ("other.Target", Extent::Structure),
                ]
                .map(|(path, extent)| (path.to_owned(), extent))
            )
        );
        let declaration = selection.inventory.declaration("api.Target").unwrap();
        assert_eq!(
            declaration.kind,
            DeclarationKind::Function(CallableKind::Function)
        );
        assert!(declaration.alias_origin.is_none());
        assert!(
            declaration
                .edges
                .iter()
                .any(|edge| { edge.kind == EdgeKind::Export && edge.target == "other.Target" })
        );
        assert!(selection.inventory.declaration("other.Target").is_some());

        let imports_disabled = Config {
            generate_imports: false,
            ..Config::default()
        };
        let (inventory, modules) = prepared(
            SchemaIr {
                modules: vec![
                    module(
                        "other",
                        vec![class("other.Target", &[], Vec::new(), Vec::new())],
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                    ),
                    module(
                        "api",
                        Vec::new(),
                        Vec::new(),
                        vec![function("api.Target", FunctionKindIr::Function)],
                        Vec::new(),
                        vec![ImportIr {
                            origin: "other.Target".to_owned(),
                            target: "api.Target".to_owned(),
                        }],
                    ),
                ],
            },
            &imports_disabled,
        );
        let projection = inventory.project(&modules, &imports_disabled).unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            let selection = projection.select(&["api.Target"], policy).unwrap();
            assert_eq!(
                selection.selection.retained,
                BTreeMap::from(
                    [("api", Extent::Structure), ("api.Target", Extent::Surface),]
                        .map(|(path, extent)| (path.to_owned(), extent))
                )
            );
            let direct = selection.inventory.declaration("api.Target").unwrap();
            assert_eq!(
                direct.kind,
                DeclarationKind::Function(CallableKind::Function)
            );
            assert!(direct.alias_origin.is_none());
        }
    }

    #[test]
    fn direct_alias_export_charges_each_resolver_route_step() {
        let schema = SchemaIr {
            modules: vec![
                module(
                    "other",
                    vec![class("other.Target", &[], Vec::new(), Vec::new())],
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                ),
                module(
                    "bridge",
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    vec![ImportIr {
                        origin: "other.Target".to_owned(),
                        target: "bridge.Source".to_owned(),
                    }],
                ),
                module(
                    "bridge2",
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    vec![ImportIr {
                        origin: "bridge.Source".to_owned(),
                        target: "bridge2.Source".to_owned(),
                    }],
                ),
                module(
                    "api",
                    Vec::new(),
                    Vec::new(),
                    vec![function("api.Target", FunctionKindIr::Function)],
                    Vec::new(),
                    vec![ImportIr {
                        origin: "bridge2.Source".to_owned(),
                        target: "api.Target".to_owned(),
                    }],
                ),
            ],
        };
        let cfg = Config::default();
        let (inventory, modules) = prepared(schema, &cfg);
        let alias = inventory
            .aliases
            .iter()
            .find(|alias| {
                alias.origin.to_py() == "bridge2.Source" && alias.target.to_py() == "api.Target"
            })
            .cloned()
            .expect("colliding direct alias route");
        let mut declarations = inventory.declarations.clone();
        let import_mode =
            ImportMode::Static(modules.iter().map(|module| module.name.clone()).collect());
        let mut meter = SelectionMeter::unbounded();
        project_direct_alias_export(
            &mut declarations,
            &alias,
            &modules,
            &cfg,
            &import_mode,
            &mut meter,
        )
        .unwrap();

        // One direct lookup (1), two observed rewrites (3 each), canonical target (1), and the
        // resulting export edge (1). A no-op resolver callback would report only three nodes.
        assert_eq!(meter.nodes(), 9);
        assert!(
            declarations[&Path::from_py("api.Target")]
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::Export && edge.target == "other.Target")
        );
    }

    #[test]
    fn blocked_prefix_lookup_charges_every_entry_for_each_declaration() {
        const BLOCKED_COUNT: usize = 257;
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let selection = facts.selection_mut().expect("selection sidecar");
        for index in 0..BLOCKED_COUNT {
            selection.record_blocked(
                Path::from_py(&format!("blocked.item{index}")),
                BlockedKind::Unacquired,
                false,
            );
        }
        let live = LiveInventory {
            facts: facts.selection().expect("selection sidecar").clone(),
            scopes: BTreeMap::new(),
        };
        let mut meter = SelectionMeter::unbounded();
        assert_eq!(
            live.blocked_availability(&Path::from_py("requested.item"), &mut meter)
                .unwrap(),
            None
        );
        assert_eq!(
            live.blocked_availability(&Path::from_py("requested.other"), &mut meter)
                .unwrap(),
            None
        );
        assert_eq!(meter.nodes(), BLOCKED_COUNT * 2);
    }

    #[test]
    fn requested_alias_descendants_reuse_finite_resolver_routes() {
        let cfg = Config::default();
        let mut schema = fixture();
        schema.modules[0].imports.push(ImportIr {
            origin: "backend".to_owned(),
            target: "backend.loop".to_owned(),
        });
        schema.modules[1].imports.extend([
            ImportIr {
                origin: "backend".to_owned(),
                target: "api.public".to_owned(),
            },
            ImportIr {
                origin: "api.public".to_owned(),
                target: "api.chain".to_owned(),
            },
        ]);
        let (inventory, modules) = prepared(schema, &cfg);
        assert!(inventory.declaration("backend.loop.loop").is_none());
        let projection = inventory.project(&modules, &cfg).unwrap();
        let before_graph = format!("{:?}", projection.graph());
        let before_inventory = format!("{:?}", projection.inventory());
        let first = projection
            .select(
                &["api.chain.loop.loop.Child.base_value"],
                ReferencedTypes::Include,
            )
            .unwrap();
        assert_eq!(
            first.selection.retained,
            BTreeMap::from(
                [
                    ("api", Extent::Structure),
                    ("api.chain", Extent::Structure),
                    ("api.chain.loop.loop.Child.base_value", Extent::Surface),
                    ("api.public", Extent::Structure),
                    ("api.public.loop.loop.Child.base_value", Extent::Surface),
                    ("backend", Extent::Structure),
                    ("backend.loop", Extent::Structure),
                    ("backend.loop.loop.Child.base_value", Extent::Surface),
                    ("backend.loop.Child.base_value", Extent::Surface),
                    ("backend.Child", Extent::Structure),
                    ("backend.Child.base_value", Extent::Surface),
                    ("backend.Base", Extent::Structure),
                    ("backend.Base.base_value", Extent::Surface),
                ]
                .map(|(path, extent)| (path.to_owned(), extent))
            )
        );
        let reasons = first
            .selection
            .reason_chain("backend.Base.base_value")
            .unwrap();
        assert_eq!(reasons.len(), 6);
        assert_eq!(reasons[0].0.symbol, "api.chain.loop.loop.Child.base_value");
        assert_eq!(reasons[0].1, Cause::Root);
        assert!(reasons[1..5].iter().all(|(_, cause)| matches!(
            cause,
            Cause::Dependency {
                kind: EdgeKind::Alias,
                ..
            }
        )));
        assert!(matches!(
            &reasons[5].1,
            Cause::Dependency {
                kind: EdgeKind::InheritedMember,
                ..
            }
        ));
        for (path, origin) in [
            (
                "api.chain.loop.loop.Child.base_value",
                "api.public.loop.loop.Child.base_value",
            ),
            (
                "api.public.loop.loop.Child.base_value",
                "backend.loop.loop.Child.base_value",
            ),
            (
                "backend.loop.loop.Child.base_value",
                "backend.loop.Child.base_value",
            ),
            ("backend.loop.Child.base_value", "backend.Child.base_value"),
        ] {
            let declaration = first.inventory.declaration(path).unwrap();
            assert_eq!(declaration.kind, DeclarationKind::Alias);
            assert_eq!(declaration.alias_origin.as_ref().unwrap().to_py(), origin);
            assert_eq!(
                declaration.canonical_origin.as_ref().unwrap().to_py(),
                "backend.Base.base_value"
            );
        }
        assert!(
            first
                .inventory
                .declaration("backend.loop.loop.loop.Child.base_value")
                .is_none()
        );

        let second = projection
            .select(
                &["api.chain.loop.Child.base_value"],
                ReferencedTypes::Include,
            )
            .unwrap();
        assert!(
            second
                .selection
                .retained
                .contains_key("api.chain.loop.Child.base_value")
        );
        assert!(
            second
                .selection
                .retained
                .contains_key("backend.Child.base_value")
        );
        for (path, origin) in [
            (
                "api.chain.loop.Child.base_value",
                "api.public.loop.Child.base_value",
            ),
            (
                "api.public.loop.Child.base_value",
                "backend.loop.Child.base_value",
            ),
            ("backend.loop.Child.base_value", "backend.Child.base_value"),
        ] {
            let declaration = second.inventory.declaration(path).unwrap();
            assert_eq!(declaration.kind, DeclarationKind::Alias);
            assert_eq!(declaration.alias_origin.as_ref().unwrap().to_py(), origin);
            assert_eq!(
                declaration.canonical_origin.as_ref().unwrap().to_py(),
                "backend.Base.base_value"
            );
        }
        assert!(
            second
                .inventory
                .declaration("api.chain.loop.loop.Child.base_value")
                .is_none()
        );
        assert!(
            first
                .inventory
                .declaration("api.chain.loop.Child.base_value")
                .is_none()
        );

        assert_eq!(format!("{:?}", projection.graph()), before_graph);
        assert_eq!(format!("{:?}", projection.inventory()), before_inventory);
        assert_eq!(
            projection.select(&["api.public.Missing"], ReferencedTypes::Include),
            Err(SourceSelectionError::MissingRoot(
                "api.public.Missing".to_owned()
            ))
        );
        for invalid in ["backend..Child", "backend::Child", ""] {
            assert!(inventory.declaration(invalid).is_none());
        }
    }

    #[test]
    fn source_projection_resolves_only_existing_aliases() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let alias = projection.declaration("api.PublicChild").unwrap();
        assert_eq!(alias.availability, Availability::Enabled);
        assert_eq!(
            alias.alias_origin.as_ref().unwrap().to_py(),
            "backend.Child"
        );
        let selection = projection
            .select(&["api.PublicChild"], ReferencedTypes::Include)
            .unwrap();
        assert!(selection.selection.retained.contains_key("backend.Child"));
        assert!(
            selection
                .selection
                .retained
                .contains_key("backend.Child.__call__")
        );
        assert_eq!(
            projection.declaration("api.Missing").unwrap().availability,
            Availability::Unsupported
        );
        assert_eq!(
            projection.select(&["backend.T"], ReferencedTypes::Include),
            Err(SourceSelectionError::UnsupportedRoot(
                "backend.T".to_owned()
            ))
        );
        let module_selection = projection
            .select(&["backend"], ReferencedTypes::Include)
            .unwrap();
        assert!(
            module_selection
                .selection
                .retained
                .contains_key("backend.T")
        );
        let alias_selection = projection
            .select(&["api.PublicT"], ReferencedTypes::Include)
            .unwrap();
        assert!(alias_selection.selection.retained.contains_key("backend.T"));
    }

    #[test]
    fn source_projection_is_permutation_stable() {
        let cfg = Config::default();
        let mut schema = fixture();
        schema.modules.reverse();
        schema.modules[0].imports.reverse();
        let (inventory, modules) = prepared(schema, &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let retained = projection
            .select(
                &["api.PublicChild", "backend.Child"],
                ReferencedTypes::Dynamic,
            )
            .unwrap()
            .selection
            .retained
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            retained,
            projection
                .select(
                    &["backend.Child", "api.PublicChild"],
                    ReferencedTypes::Dynamic,
                )
                .unwrap()
                .selection
                .retained
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        );
        assert_eq!(
            projection.select(&["missing.Z", "backend::Child"], ReferencedTypes::Dynamic),
            Err(SourceSelectionError::InvalidRoot(
                "backend::Child".to_owned()
            ))
        );
        assert_eq!(
            projection.select(&["backend::Child", "missing.Z"], ReferencedTypes::Dynamic),
            Err(SourceSelectionError::InvalidRoot(
                "backend::Child".to_owned()
            ))
        );
    }

    #[test]
    fn inherited_member_root_has_complete_closure_and_reason_chain() {
        let cfg = Config::default();
        let (inventory, modules) = prepared(fixture(), &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        let selection = projection
            .select(&["backend.Child.base_value"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(
            selection.selection.retained,
            BTreeMap::from([
                ("backend".to_owned(), Extent::Structure),
                ("backend.Base".to_owned(), Extent::Structure),
                ("backend.Base.base_value".to_owned(), Extent::Surface),
                ("backend.Child".to_owned(), Extent::Structure),
                ("backend.Child.base_value".to_owned(), Extent::Surface),
            ])
        );
        assert_eq!(
            selection.selection.reason_chain("backend.Base.base_value"),
            Some(vec![
                (
                    Visit {
                        symbol: "backend.Child.base_value".to_owned(),
                        extent: Extent::Surface,
                    },
                    Cause::Root,
                ),
                (
                    Visit {
                        symbol: "backend.Base.base_value".to_owned(),
                        extent: Extent::Surface,
                    },
                    Cause::Dependency {
                        from: Visit {
                            symbol: "backend.Child.base_value".to_owned(),
                            extent: Extent::Surface,
                        },
                        kind: EdgeKind::InheritedMember,
                    },
                ),
            ])
        );
    }

    #[test]
    fn dotted_source_root_has_synthetic_parent_and_surface_closure() {
        let cfg = Config::default();
        let schema = SchemaIr {
            modules: vec![module(
                "pkg.sub",
                vec![class(
                    "pkg.sub.Widget",
                    &[],
                    vec![method("run", MethodKindIr::Static)],
                    Vec::new(),
                )],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
        };
        let (inventory, modules) = prepared(schema, &cfg);
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection
                .declaration("pkg.sub")
                .unwrap()
                .owner
                .as_ref()
                .unwrap()
                .to_py(),
            "pkg"
        );
        let selection = projection
            .select(&["pkg"], ReferencedTypes::Include)
            .unwrap();
        assert_eq!(
            selection.selection.retained,
            BTreeMap::from([
                ("pkg".to_owned(), Extent::Surface),
                ("pkg.sub".to_owned(), Extent::Surface),
                ("pkg.sub.Widget".to_owned(), Extent::Surface),
                ("pkg.sub.Widget.run".to_owned(), Extent::Surface),
            ])
        );
    }
}
