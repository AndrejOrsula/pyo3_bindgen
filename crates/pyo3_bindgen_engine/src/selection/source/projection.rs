//! Candidate model projection and source alias resolution.

use super::super::Graph;
use super::super::meter::{SelectionMeter, SelectionResourceError};
use super::{
    AliasSpec, Availability, CallableKind, Declaration, DeclarationKind, EdgeKind, LiveInventory,
    SelectionError, SourceInventory, SourceProjection, SourceProjectionError,
};
use crate::Config;
use crate::normalized::NormalizedPlan;
use crate::planning::Ident;
use crate::syntax::{Class, ImportMode, ImportModeView, Module, Path};
use std::collections::{BTreeMap, BTreeSet};

fn live_inventory_shape(
    live: &LiveInventory,
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    super::live_facts_shape(&live.facts, meter)?
        .checked_add(live.scopes.len())
        .ok_or_else(|| meter.overflow())
}

fn charge_inventory_shape(
    inventory: &SourceInventory,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    super::charge_declarations_shape(&inventory.declarations, meter)?;
    meter.charge(inventory.aliases.len())?;
    if let Some(live) = &inventory.live {
        let shape = live_inventory_shape(live, meter)?;
        meter.charge(shape)?;
    }
    Ok(())
}

pub(super) fn clone_live_metered(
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

impl SourceInventory {
    pub(in crate::selection) fn declarations(&self) -> impl Iterator<Item = &Declaration> {
        self.declarations.values()
    }

    pub(in crate::selection) fn declaration(&self, path: &str) -> Option<&Declaration> {
        self.declarations.get(&Path::from_live_module(path).ok()?)
    }

    /// Project through one normalized source candidate without changing that candidate.
    #[cfg(test)]
    pub(in crate::selection) fn project<'a>(
        &self,
        modules: &'a [Module],
        cfg: &'a Config,
    ) -> Result<SourceProjection<'a>, SourceProjectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.project_metered(modules, cfg, &mut meter)
    }

    #[cfg(test)]
    pub(in crate::selection) fn project_metered<'a>(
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

    pub(in crate::selection) fn project_plan_metered<'a>(
        &self,
        plan: &'a NormalizedPlan<'_>,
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
        let mut inherited_by_scope = BTreeMap::<Path, Vec<Path>>::new();
        for (class_path, class) in &model.classes {
            if states.get(class_path) != Some(&Availability::Enabled) {
                continue;
            }
            if !class.uses_dedup_model(&ImportModeView::from(&import_mode)) {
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
            let mut names = BTreeSet::<String>::new();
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
                        .map(|path| (owner.clone(), path))
                }) else {
                    continue;
                };
                let lookup_path = class_path.concat(&Path::from(Ident::from_py(&member_name)));
                if declaring_owner == *class_path || declarations.contains_key(&lookup_path) {
                    continue;
                }
                let Some((source_kind, unsupported_reason)) = declarations
                    .get(&source_path)
                    .map(|declaration| (declaration.kind, declaration.unsupported_reason))
                else {
                    continue;
                };
                meter.charge(5).map_err(SourceProjectionError::Resource)?;
                let mut inherited = Declaration::new(
                    lookup_path.clone(),
                    source_kind,
                    Some(declaring_owner),
                    class_path.clone(),
                );
                inherited.inherited_from = Some(source_path.clone());
                inherited.availability = states
                    .get(&source_path)
                    .copied()
                    .unwrap_or(Availability::Unsupported);
                inherited.unsupported_reason = unsupported_reason;
                inherited.add_edge(EdgeKind::Owner, class_path.clone());
                inherited.add_edge(EdgeKind::InheritedMember, source_path);
                meter.charge(1).map_err(SourceProjectionError::Resource)?;
                inherited_by_scope
                    .entry(class_path.clone())
                    .or_default()
                    .push(lookup_path.clone());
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
            meter.visit().map_err(SourceProjectionError::Resource)?;
            let lookup_paths = inherited_by_scope.remove(class_path).unwrap_or_default();
            if let Some(class_declaration) = declarations.get_mut(class_path) {
                for path in lookup_paths {
                    meter.visit().map_err(SourceProjectionError::Resource)?;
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
        meter.charge(1).map_err(SourceProjectionError::Resource)?;
        let lookup_cfg = Config {
            traverse_submodules: true,
            ..cfg.clone()
        };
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
                &lookup_cfg,
                &import_mode,
                AliasProjectionMode::ImportTarget,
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
                &lookup_cfg,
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
            inventory: Self {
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

pub(super) fn graph_from_declarations_metered(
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
        nodes.push(super::super::Node {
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
#[expect(
    clippy::too_many_arguments,
    reason = "keep source and candidate dependencies explicit"
)]
pub(super) fn project_alias(
    declarations: &mut BTreeMap<Path, Declaration>,
    path: &Path,
    modules: &[Module],
    cfg: &Config,
    lookup_cfg: &Config,
    import_mode: &ImportMode,
    mode: AliasProjectionMode,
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
    let mut steps = Vec::new();
    let mut callback_error = None;
    let resolved = Module::resolve_emitted_rust_path_observed(
        modules,
        path,
        lookup_cfg,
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
    let member_lookup = mode == AliasProjectionMode::SelectedRoot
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
    let mut availability = if original_disabled {
        Availability::Disabled
    } else if matches!(resolved, Ok(None))
        && target.availability == Availability::Enabled
        && !member_lookup
    {
        Availability::Unsupported
    } else {
        target.availability
    };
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AliasProjectionMode {
    ImportTarget,
    SelectedRoot,
}

/// Retain an emitted type/value import that shares a spelling with an enabled direct
/// declaration. The resolver intentionally keeps the direct declaration as the lookup winner,
/// while generated Rust can emit both names in separate namespaces.
pub(super) fn project_direct_alias_export(
    declarations: &mut BTreeMap<Path, Declaration>,
    alias: &AliasSpec,
    modules: &[Module],
    cfg: &Config,
    lookup_cfg: &Config,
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
            let mut callback_error = None;
            let resolved = Module::resolve_emitted_rust_path_observed(
                modules,
                &alias.origin,
                lookup_cfg,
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

pub(super) fn direct_class_members_metered(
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
        let owner = declaration
            .owner
            .clone()
            .expect("the guard above skips declarations without an owner");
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
