//! Root validation and closure selection over a projected source inventory.

#[cfg(test)]
use super::super::Graph;
use super::super::meter::SelectionMeter;
use super::super::{Cause, ReferencedTypes};
use super::projection::AliasProjectionMode;
use super::{
    Availability, CallableKind, Declaration, DeclarationKind, EdgeKind, Selection, SelectionError,
    SourceDependency, SourceInventory, SourceProjection, SourceSelection, SourceSelectionError,
};
use crate::Config;
use crate::planning::Ident;
use crate::syntax::Path;
use std::collections::{BTreeMap, BTreeSet};

impl SourceProjection<'_> {
    #[cfg(test)]
    pub(in crate::selection) fn inventory(&self) -> &SourceInventory {
        &self.inventory
    }

    #[cfg(test)]
    pub(in crate::selection) fn graph(&self) -> &Graph {
        &self.graph
    }

    #[cfg(test)]
    pub(in crate::selection) fn declaration(&self, path: &str) -> Option<&Declaration> {
        self.inventory.declaration(path)
    }

    #[cfg(test)]
    pub(in crate::selection) fn select(
        &self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
    ) -> Result<SourceSelection, SourceSelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.select_metered(roots, referenced_types, &mut meter)
    }

    pub(in crate::selection) fn select_metered(
        &self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<SourceSelection, SourceSelectionError> {
        meter.entry().map_err(SourceSelectionError::Resource)?;
        let canonical_roots = canonical_roots_metered(roots, meter)?;
        self.inventory
            .validate_live_roots_metered(&canonical_roots, meter)?;
        super::charge_declarations_shape(&self.inventory.declarations, meter)
            .map_err(SourceSelectionError::Resource)?;
        let mut declarations = self.inventory.declarations.clone();
        meter.charge(1).map_err(SourceSelectionError::Resource)?;
        let lookup_cfg = Config {
            traverse_submodules: true,
            ..self.config.clone()
        };
        for root in &canonical_roots {
            meter.visit().map_err(SourceSelectionError::Resource)?;
            let path = Path::from_py(root);
            let mut has_alias_route = false;
            for alias in &self.inventory.aliases {
                meter.visit().map_err(SourceSelectionError::Resource)?;
                if path.starts_with(&alias.target) {
                    has_alias_route = true;
                    break;
                }
            }
            if has_alias_route || !declarations.contains_key(&path) {
                super::projection::project_alias(
                    &mut declarations,
                    &path,
                    self.modules,
                    self.config,
                    &lookup_cfg,
                    &self.import_mode,
                    AliasProjectionMode::SelectedRoot,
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
        let live = super::projection::clone_live_metered(self.inventory.live.as_ref(), meter)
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
    pub(in crate::selection) fn extend_dependencies(
        self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        edges: Vec<SourceDependency>,
    ) -> Result<Self, SourceSelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.extend_dependencies_metered(roots, referenced_types, edges, &mut meter)
    }

    pub(in crate::selection) fn extend_dependencies_metered(
        mut self,
        roots: &[&str],
        referenced_types: ReferencedTypes,
        edges: Vec<SourceDependency>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SourceSelectionError> {
        meter.entry().map_err(SourceSelectionError::Resource)?;
        let canonical_roots = canonical_roots_metered(roots, meter)?;
        validate_source_roots_metered(&self.inventory.declarations, &canonical_roots, meter)?;
        meter
            .charge(edges.len())
            .map_err(SourceSelectionError::Resource)?;
        for SourceDependency {
            source,
            kind,
            target,
        } in edges
        {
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
    let selection = super::projection::graph_from_declarations_metered(declarations, meter)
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
                Cause::Root => SourceSelectionError::UnacquiredRoot(visit.symbol.clone()),
                Cause::Dependency { from, kind } => SourceSelectionError::UnacquiredDependency {
                    source: from.symbol.clone(),
                    target: visit.symbol.clone(),
                    kind: *kind,
                },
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
    let direct_members = super::projection::direct_class_members_metered(declarations, meter)
        .map_err(SourceSelectionError::Resource)?;
    meter
        .charge(direct_members.len())
        .map_err(SourceSelectionError::Resource)?;
    let mut required = BTreeSet::new();
    for (class_path, class) in declarations {
        meter.visit().map_err(SourceSelectionError::Resource)?;
        if class.kind != DeclarationKind::Class {
            continue;
        }
        if !selection.retained.contains_key(&class_path.to_py()) {
            continue;
        }
        let ancestor_edges = class
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Ancestor);
        for edge in ancestor_edges {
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
                let lookup = class_path.concat(&Path::from(Ident::from_py(name)));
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
