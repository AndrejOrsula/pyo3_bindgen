//! Opt-in exact Python symbol selection and its semantic result.

use crate::planning::Path;
use meter::{SelectionMeter, SelectionResourceError};
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};

pub(crate) mod acquisition;
#[cfg(test)]
mod budget_tests;
pub(crate) mod emission;
pub(crate) mod enum_facts;
#[cfg(test)]
mod live_acquisition_tests;
#[cfg(test)]
mod live_candidate_tests;
#[cfg(test)]
mod live_tests;
pub(crate) mod manifest;
pub(crate) mod meter;
mod output;
pub use output::{
    ProducerAssessment, SelectionOutput, SelectionOutputFailure, SelectionOutputOptions,
};
pub(crate) mod precision;
mod public;
pub use public::{SelectedArtifact, SelectionOptions, SemanticManifest};
#[cfg(test)]
mod semantic_tests;
pub(crate) mod source;
#[cfg(test)]
mod tests;

/// Ordering matches the stable reason spellings, then each edge's exact target spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EdgeKind {
    Alias,
    Ancestor,
    Export,
    InheritedMember,
    Owner,
    ScopeMember,
    Shadow,
    TypeReference,
}

impl EdgeKind {
    const fn code(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::Ancestor => "ancestor",
            Self::Export => "export",
            Self::InheritedMember => "inherited_member",
            Self::Owner => "owner",
            Self::ScopeMember => "scope_member",
            Self::Shadow => "shadow",
            Self::TypeReference => "type_reference",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Edge {
    kind: EdgeKind,
    target: String,
}

#[derive(Debug, Clone)]
struct Node {
    symbol: String,
    enabled: bool,
    edges: Vec<Edge>,
}

#[derive(Debug)]
struct Graph {
    nodes: BTreeMap<String, Node>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Extent {
    Structure,
    Surface,
}

/// How selected signatures treat references to other local definitions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReferencedTypes {
    /// Retain referenced definitions and their required structural dependencies.
    #[default]
    Include,
    /// Use dynamic mappings for references whose targets are not otherwise retained.
    Dynamic,
}

/// Internal request, preserving raw roots until the terminal meters and canonicalizes them.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub(crate) roots: Vec<String>,
    pub(crate) referenced_types: ReferencedTypes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SelectionError {
    InvalidSymbol(String),
    DuplicateSymbol(String),
    DanglingEdge {
        source: String,
        target: String,
        kind: EdgeKind,
    },
    NoRoots,
    MissingRoot(String),
    DisabledRoot(String),
    DisabledDependency {
        source: String,
        target: String,
        kind: EdgeKind,
    },
    Resource(SelectionResourceError),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Visit {
    symbol: String,
    extent: Extent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Cause {
    Root,
    Dependency { from: Visit, kind: EdgeKind },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FallbackReason {
    NotSelected,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Fallback {
    source: String,
    target: String,
    reason: FallbackReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Selection {
    retained: BTreeMap<String, Extent>,
    causes: BTreeMap<Visit, Cause>,
    fallbacks: BTreeSet<Fallback>,
}

impl Graph {
    #[cfg(test)]
    fn new(mut nodes: Vec<Node>) -> Result<Self, SelectionError> {
        let mut meter = SelectionMeter::unbounded();
        Self::new_metered(&mut nodes, &mut meter)
    }

    fn new_metered(
        nodes: &mut Vec<Node>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SelectionError> {
        let result = match meter.entry().map_err(SelectionError::Resource) {
            Ok(()) => {
                (|| {
                    meter
                        .charge(nodes.len())
                        .map_err(SelectionError::Resource)?;
                    nodes.sort_by(|left, right| left.symbol.cmp(&right.symbol));
                    let mut canonical = BTreeMap::new();
                    for mut node in nodes.drain(..) {
                        meter.visit().map_err(SelectionError::Resource)?;
                        // Reuse the existing pure qualified-path validator, preserving Python spellings.
                        if Path::from_live_module(&node.symbol).is_err() {
                            return Err(SelectionError::InvalidSymbol(node.symbol));
                        }
                        node.edges.sort();
                        node.edges.dedup();
                        meter.charge(1).map_err(SelectionError::Resource)?;
                        match canonical.entry(node.symbol.clone()) {
                            Entry::Vacant(entry) => entry.insert(node),
                            Entry::Occupied(_) => {
                                return Err(SelectionError::DuplicateSymbol(node.symbol));
                            }
                        };
                    }
                    for (source, node) in &canonical {
                        meter.visit().map_err(SelectionError::Resource)?;
                        for edge in &node.edges {
                            meter.visit().map_err(SelectionError::Resource)?;
                            if !canonical.contains_key(&edge.target) {
                                return Err(SelectionError::DanglingEdge {
                                    source: source.clone(),
                                    target: edge.target.clone(),
                                    kind: edge.kind,
                                });
                            }
                        }
                    }
                    Ok(Self { nodes: canonical })
                })()
            }
            Err(error) => Err(error),
        };
        match meter.exit().map_err(SelectionError::Resource) {
            Err(error) => Err(error),
            Ok(()) => result,
        }
    }

    #[cfg(test)]
    fn select(
        &self,
        roots: Vec<String>,
        types: ReferencedTypes,
    ) -> Result<Selection, SelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.select_metered(roots, types, &mut meter)
    }

    fn select_metered(
        &self,
        roots: Vec<String>,
        types: ReferencedTypes,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Selection, SelectionError> {
        let result = match meter.entry().map_err(SelectionError::Resource) {
            Ok(()) => {
                (|| {
                    meter
                        .charge(roots.len())
                        .map_err(SelectionError::Resource)?;
                    let roots: BTreeSet<_> = roots.into_iter().collect();
                    if roots.is_empty() {
                        return Err(SelectionError::NoRoots);
                    }
                    for root in &roots {
                        meter.visit().map_err(SelectionError::Resource)?;
                        match self.nodes.get(root) {
                            None => return Err(SelectionError::MissingRoot(root.clone())),
                            Some(node) if !node.enabled => {
                                return Err(SelectionError::DisabledRoot(root.clone()));
                            }
                            Some(_) => {}
                        }
                    }

                    let mut causes = BTreeMap::new();
                    let mut pending = VecDeque::new();
                    for root in roots {
                        meter.charge(2).map_err(SelectionError::Resource)?;
                        let visit = Visit {
                            symbol: root,
                            extent: Extent::Surface,
                        };
                        causes.insert(visit.clone(), Cause::Root);
                        pending.push_back(visit);
                    }
                    while let Some(current) = pending.pop_front() {
                        meter.visit().map_err(SelectionError::Resource)?;
                        // All roots and edge targets were validated before this immutable traversal.
                        for edge in &self.nodes[&current.symbol].edges {
                            meter.visit().map_err(SelectionError::Resource)?;
                            let target = &self.nodes[&edge.target];
                            let extent = match edge.kind {
                                EdgeKind::ScopeMember => {
                                    if current.extent == Extent::Structure || !target.enabled {
                                        continue;
                                    }
                                    Extent::Surface
                                }
                                EdgeKind::Alias => current.extent,
                                EdgeKind::Ancestor | EdgeKind::Owner => Extent::Structure,
                                EdgeKind::InheritedMember => Extent::Surface,
                                EdgeKind::TypeReference => {
                                    if types == ReferencedTypes::Dynamic {
                                        continue;
                                    }
                                    Extent::Structure
                                }
                                EdgeKind::Shadow => Extent::Surface,
                                EdgeKind::Export => Extent::Structure,
                            };
                            if !target.enabled {
                                return Err(SelectionError::DisabledDependency {
                                    source: current.symbol,
                                    target: edge.target.clone(),
                                    kind: edge.kind,
                                });
                            }
                            meter.charge(2).map_err(SelectionError::Resource)?;
                            let next = Visit {
                                symbol: edge.target.clone(),
                                extent,
                            };
                            if let Entry::Vacant(entry) = causes.entry(next.clone()) {
                                entry.insert(Cause::Dependency {
                                    from: current.clone(),
                                    kind: edge.kind,
                                });
                                pending.push_back(next);
                            }
                        }
                    }

                    let mut retained = BTreeMap::new();
                    for visit in causes.keys() {
                        meter.visit().map_err(SelectionError::Resource)?;
                        retained
                            .entry(visit.symbol.clone())
                            .and_modify(|extent: &mut Extent| *extent = (*extent).max(visit.extent))
                            .or_insert(visit.extent);
                    }
                    let mut fallbacks = BTreeSet::new();
                    if types == ReferencedTypes::Dynamic {
                        // A different root or mandatory edge may have retained the referenced type.
                        // Reconcile only after the complete mandatory closure reaches its fixed point.
                        for source in retained.keys() {
                            meter.visit().map_err(SelectionError::Resource)?;
                            for edge in &self.nodes[source].edges {
                                meter.visit().map_err(SelectionError::Resource)?;
                                if edge.kind == EdgeKind::TypeReference
                                    && !retained.contains_key(&edge.target)
                                {
                                    meter.charge(1).map_err(SelectionError::Resource)?;
                                    fallbacks.insert(Fallback {
                                        source: source.clone(),
                                        target: edge.target.clone(),
                                        reason: if self.nodes[&edge.target].enabled {
                                            FallbackReason::NotSelected
                                        } else {
                                            FallbackReason::Disabled
                                        },
                                    });
                                }
                            }
                        }
                    }
                    Ok(Selection {
                        retained,
                        causes,
                        fallbacks,
                    })
                })()
            }
            Err(error) => Err(error),
        };
        match meter.exit().map_err(SelectionError::Resource) {
            Err(error) => Err(error),
            Ok(()) => result,
        }
    }
}

impl Selection {
    /// One canonical witness for the strongest retained extent, allocated only on request.
    #[cfg(test)]
    fn reason_chain(&self, symbol: &str) -> Option<Vec<(Visit, Cause)>> {
        let mut meter = SelectionMeter::unbounded();
        self.reason_chain_metered(symbol, &mut meter).ok().flatten()
    }

    /// Return one finite predecessor witness while charging each retained reason node.
    #[cfg(test)]
    pub(super) fn reason_chain_metered(
        &self,
        symbol: &str,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Option<Vec<(Visit, Cause)>>, SelectionResourceError> {
        meter.entry()?;
        meter.charge(1)?;
        let mut current = Visit {
            symbol: symbol.to_owned(),
            extent: match self.retained.get(symbol) {
                Some(extent) => *extent,
                None => {
                    meter.exit()?;
                    return Ok(None);
                }
            },
        };
        let mut chain = Vec::new();
        loop {
            let Some(cause) = self.causes.get(&current) else {
                meter.exit()?;
                return Ok(None);
            };
            meter.visit()?;
            let cause = cause.clone();
            chain.push((current, cause.clone()));
            match cause {
                Cause::Root => break,
                Cause::Dependency { from, .. } => current = from,
            }
        }
        chain.reverse();
        meter.exit()?;
        Ok(Some(chain))
    }
}

#[cfg(test)]
mod edge_kind_tests {
    use super::*;

    #[test]
    fn shadow_and_export_keep_required_extents_under_dynamic_policy() {
        let graph = Graph::new(vec![
            Node {
                symbol: "pkg.run".to_owned(),
                enabled: true,
                edges: vec![
                    Edge {
                        kind: EdgeKind::Shadow,
                        target: "pkg.shadow".to_owned(),
                    },
                    Edge {
                        kind: EdgeKind::Export,
                        target: "pkg.export".to_owned(),
                    },
                ],
            },
            Node {
                symbol: "pkg.shadow".to_owned(),
                enabled: true,
                edges: Vec::new(),
            },
            Node {
                symbol: "pkg.export".to_owned(),
                enabled: true,
                edges: Vec::new(),
            },
        ])
        .unwrap();
        let selection = graph
            .select(vec!["pkg.run".to_owned()], ReferencedTypes::Dynamic)
            .unwrap();
        assert_eq!(selection.retained["pkg.shadow"], Extent::Surface);
        assert_eq!(selection.retained["pkg.export"], Extent::Structure);
        assert_eq!(EdgeKind::Shadow.code(), "shadow");
        assert_eq!(EdgeKind::Export.code(), "export");
    }
}
