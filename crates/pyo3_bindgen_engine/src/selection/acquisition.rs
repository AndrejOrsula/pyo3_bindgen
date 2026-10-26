//! Facts retained by the trusted live acquisition pass for member selection.
//!
//! The legacy syntax model remains the source of ordinary generation.  This sidecar only
//! records facts which the live parser already observed before a declaration, child, or
//! hierarchy branch was filtered or discarded.  It is deliberately Python-free so later
//! selection cannot trigger another acquisition.

use crate::planning::Path;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

/// The reason a known lookup address is unavailable to a selected candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BlockedKind {
    /// Existing configuration or traversal policy excluded the address.
    Disabled,
    /// Acquisition stopped before the address could be classified completely.
    Unacquired,
    /// The existing parser classified the address but has no supported model for it.
    Unsupported,
}

/// Whether a blocked lookup covers only its address or its descendants too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DescendantScope {
    /// The unavailable lookup applies only to the recorded address.
    Exact,
    /// The unavailable lookup also covers every descendant address.
    Subtree,
}

/// A known unavailable lookup address and whether its descendants are covered too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BlockedLookup {
    pub(crate) kind: BlockedKind,
    pub(crate) descendants: bool,
}

/// Hierarchy and owner facts already returned by the live class ownership path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveHierarchy {
    pub(crate) direct_bases: Vec<Path>,
    /// Ancestors in the existing nearest-first MRO order. The class keyed by the map entry is
    /// omitted, matching `Class::capture_live_hierarchy`'s existing return value.
    pub(crate) mro: Vec<Path>,
    pub(crate) owners: BTreeMap<String, Path>,
    pub(crate) complete: bool,
}

/// Bounded source facts retained beside [`crate::annotation::AnnotationFacts`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LiveSelectionFacts {
    pub(crate) blocked: BTreeMap<Path, BlockedLookup>,
    pub(crate) enum_headers: BTreeSet<Path>,
    pub(crate) hierarchies: BTreeMap<Path, LiveHierarchy>,
}

impl LiveSelectionFacts {
    /// Record a known policy or acquisition boundary without inventing a declaration kind.
    pub(crate) fn record_blocked(&mut self, path: Path, kind: BlockedKind, scope: DescendantScope) {
        let descendants = matches!(scope, DescendantScope::Subtree);
        self.blocked
            .entry(path)
            .and_modify(|existing| {
                // Disabled is stronger evidence than an earlier failed/unvisited attempt.
                if matches!(kind, BlockedKind::Disabled) {
                    existing.kind = BlockedKind::Disabled;
                } else if matches!(kind, BlockedKind::Unsupported)
                    && matches!(existing.kind, BlockedKind::Unacquired)
                {
                    existing.kind = BlockedKind::Unsupported;
                }
                existing.descendants |= descendants;
            })
            .or_insert(BlockedLookup { kind, descendants });
    }

    pub(crate) fn record_enum_header(&mut self, path: Path) {
        self.enum_headers.insert(path);
    }

    /// Store a successful ownership result while preserving an earlier incomplete marker.
    pub(crate) fn record_hierarchy(
        &mut self,
        path: Path,
        direct_bases: Vec<Path>,
        mro: Vec<Path>,
        owners: BTreeMap<String, Path>,
    ) {
        let complete = self
            .hierarchies
            .get(&path)
            .is_none_or(|hierarchy| hierarchy.complete);
        self.hierarchies.insert(
            path,
            LiveHierarchy {
                direct_bases,
                mro,
                owners,
                complete,
            },
        );
    }

    /// Mark an already observed hierarchy as incomplete. A placeholder is retained when an
    /// existing branch failed before it could return any structure.
    pub(crate) fn mark_hierarchy_incomplete(&mut self, path: Path) {
        self.hierarchies
            .entry(path)
            .and_modify(|hierarchy| hierarchy.complete = false)
            .or_insert_with(|| LiveHierarchy {
                direct_bases: Vec::new(),
                mro: Vec::new(),
                owners: BTreeMap::new(),
                complete: false,
            });
    }

    /// Merge one committed child scope into its parent without allowing a complete retry to
    /// erase a previously observed incomplete hierarchy.
    pub(crate) fn extend(&mut self, other: Self) {
        for (path, blocked) in other.blocked {
            self.record_blocked(
                path,
                blocked.kind,
                if blocked.descendants {
                    DescendantScope::Subtree
                } else {
                    DescendantScope::Exact
                },
            );
        }
        self.enum_headers.extend(other.enum_headers);
        for (path, hierarchy) in other.hierarchies {
            match self.hierarchies.entry(path) {
                Entry::Vacant(entry) => {
                    entry.insert(hierarchy);
                }
                Entry::Occupied(mut entry) => {
                    merge_hierarchy(entry.get_mut(), hierarchy);
                }
            }
        }
    }

    /// Rebind facts retained by import recovery. `descendants` follows the corresponding
    /// legacy recovery operation: classes move their member surface, while individual members
    /// move only their exact address.
    pub(crate) fn recover(
        &mut self,
        source: &mut Self,
        original: &Path,
        target: &Path,
        descendants: bool,
    ) {
        let blocked = source
            .blocked
            .keys()
            .filter(|path| same_or_descendant(path, original, descendants))
            .cloned()
            .collect::<Vec<_>>();
        for path in blocked {
            if let Some(value) = source.blocked.remove(&path) {
                self.record_blocked(
                    rebind(&path, original, target),
                    value.kind,
                    if value.descendants {
                        DescendantScope::Subtree
                    } else {
                        DescendantScope::Exact
                    },
                );
            }
        }

        let enum_headers = source
            .enum_headers
            .iter()
            .filter(|path| same_or_descendant(path, original, descendants))
            .cloned()
            .collect::<Vec<_>>();
        for path in enum_headers {
            source.enum_headers.remove(&path);
            self.enum_headers.insert(rebind(&path, original, target));
        }

        let hierarchies = source
            .hierarchies
            .keys()
            .filter(|path| same_or_descendant(path, original, descendants))
            .cloned()
            .collect::<Vec<_>>();
        for path in hierarchies {
            if let Some(value) = source.hierarchies.remove(&path) {
                let target_path = rebind(&path, original, target);
                match self.hierarchies.entry(target_path) {
                    Entry::Vacant(entry) => {
                        entry.insert(value);
                    }
                    Entry::Occupied(mut entry) => {
                        merge_hierarchy(entry.get_mut(), value);
                    }
                }
            }
        }
    }
}

fn merge_hierarchy(existing: &mut LiveHierarchy, incoming: LiveHierarchy) {
    if existing.direct_bases.is_empty() {
        existing.direct_bases = incoming.direct_bases;
    }
    if existing.mro.is_empty() {
        existing.mro = incoming.mro;
    }
    for (name, owner) in incoming.owners {
        existing.owners.entry(name).or_insert(owner);
    }
    existing.complete &= incoming.complete;
}

fn same_or_descendant(path: &Path, original: &Path, descendants: bool) -> bool {
    path == original || (descendants && path.starts_with(original))
}

fn rebind(path: &Path, original: &Path, target: &Path) -> Path {
    if path == original {
        return target.clone();
    }
    target.concat(&Path::from(&path[original.len()..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_evidence_prefers_disabled_and_preserves_descendant_coverage() {
        let path = Path::from_py("pkg.child");
        let mut facts = LiveSelectionFacts::default();
        facts.record_blocked(
            path.clone(),
            BlockedKind::Unacquired,
            DescendantScope::Exact,
        );
        facts.record_blocked(
            path.clone(),
            BlockedKind::Disabled,
            DescendantScope::Subtree,
        );
        assert_eq!(
            facts.blocked[&path],
            BlockedLookup {
                kind: BlockedKind::Disabled,
                descendants: true,
            }
        );
    }

    #[test]
    fn blocked_evidence_orders_unsupported_above_unacquired() {
        let path = Path::from_py("pkg.value");
        let mut facts = LiveSelectionFacts::default();
        facts.record_blocked(
            path.clone(),
            BlockedKind::Unacquired,
            DescendantScope::Exact,
        );
        facts.record_blocked(
            path.clone(),
            BlockedKind::Unsupported,
            DescendantScope::Exact,
        );
        assert_eq!(facts.blocked[&path].kind, BlockedKind::Unsupported);
        facts.record_blocked(path.clone(), BlockedKind::Disabled, DescendantScope::Exact);
        assert_eq!(facts.blocked[&path].kind, BlockedKind::Disabled);
        facts.record_blocked(
            path.clone(),
            BlockedKind::Unacquired,
            DescendantScope::Exact,
        );
        assert_eq!(facts.blocked[&path].kind, BlockedKind::Disabled);
    }

    #[test]
    fn recovery_rebinds_class_surface_without_losing_hierarchy_completeness() {
        let original = Path::from_py("pkg.source");
        let target = Path::from_py("pkg.bound");
        let mut source = LiveSelectionFacts::default();
        source.record_enum_header(Path::from_py("pkg.source.Mode"));
        source.record_hierarchy(
            original.clone(),
            vec![Path::from_py("pkg.Base")],
            vec![Path::from_py("pkg.Base")],
            BTreeMap::from([(String::from("value"), Path::from_py("pkg.source"))]),
        );
        source.mark_hierarchy_incomplete(original.clone());
        let mut destination = LiveSelectionFacts::default();
        destination.recover(&mut source, &original, &target, true);
        assert!(source.enum_headers.is_empty());
        assert!(
            destination
                .enum_headers
                .contains(&Path::from_py("pkg.bound.Mode"))
        );
        assert!(!destination.hierarchies[&target].complete);
    }
}
