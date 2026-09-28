//! Dependency-closure selection over planned paths.

use crate::planning::Path;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};

mod tests;

/// Ordering matches the stable reason spellings, then each edge's exact target spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EdgeKind {
    Alias,
    Ancestor,
    InheritedMember,
    Owner,
    ScopeMember,
    TypeReference,
}

impl EdgeKind {
    const fn code(self) -> &'static str {
        match self {
            Self::Alias => "alias",
            Self::Ancestor => "ancestor",
            Self::InheritedMember => "inherited_member",
            Self::Owner => "owner",
            Self::ScopeMember => "scope_member",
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReferencedTypes {
    Include,
    Dynamic,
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

#[derive(Debug, PartialEq, Eq)]
struct Selection {
    retained: BTreeMap<String, Extent>,
    causes: BTreeMap<Visit, Cause>,
    fallbacks: BTreeSet<Fallback>,
}

impl Graph {
    fn new(mut nodes: Vec<Node>) -> Result<Self, SelectionError> {
        nodes.sort_by(|left, right| left.symbol.cmp(&right.symbol));
        let mut canonical = BTreeMap::new();
        for mut node in nodes {
            // Reuse the existing pure qualified-path validator, preserving Python spellings.
            if Path::from_live_module(&node.symbol).is_err() {
                return Err(SelectionError::InvalidSymbol(node.symbol));
            }
            node.edges.sort();
            node.edges.dedup();
            match canonical.entry(node.symbol.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(node);
                }
                Entry::Occupied(_) => {
                    return Err(SelectionError::DuplicateSymbol(node.symbol));
                }
            }
        }
        for (source, node) in &canonical {
            for edge in &node.edges {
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
    }

    fn select(
        &self,
        roots: Vec<String>,
        types: ReferencedTypes,
    ) -> Result<Selection, SelectionError> {
        let roots: BTreeSet<_> = roots.into_iter().collect();
        if roots.is_empty() {
            return Err(SelectionError::NoRoots);
        }
        for root in &roots {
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
            let visit = Visit {
                symbol: root,
                extent: Extent::Surface,
            };
            causes.insert(visit.clone(), Cause::Root);
            pending.push_back(visit);
        }
        while let Some(current) = pending.pop_front() {
            // All roots and edge targets were validated before this immutable traversal.
            for edge in &self.nodes[&current.symbol].edges {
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
                };
                if !target.enabled {
                    return Err(SelectionError::DisabledDependency {
                        source: current.symbol,
                        target: edge.target.clone(),
                        kind: edge.kind,
                    });
                }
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
                for edge in &self.nodes[source].edges {
                    if edge.kind == EdgeKind::TypeReference && !retained.contains_key(&edge.target)
                    {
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
    }
}

impl Selection {
    /// One canonical witness for the strongest retained extent, allocated only on request.
    fn reason_chain(&self, symbol: &str) -> Option<Vec<(Visit, Cause)>> {
        let mut current = Visit {
            symbol: symbol.to_owned(),
            extent: *self.retained.get(symbol)?,
        };
        let mut chain = Vec::new();
        loop {
            let cause = self.causes.get(&current)?.clone();
            chain.push((current, cause.clone()));
            match cause {
                Cause::Root => break,
                Cause::Dependency { from, .. } => current = from,
            }
        }
        chain.reverse();
        Some(chain)
    }
}
