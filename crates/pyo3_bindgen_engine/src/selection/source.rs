//! Acquired source inventory and candidate projection for member selection.
//!
//! The ordinary inventory is built from validated IR headers. It does not inspect ordinary
//! annotations, lower signatures a second time, or mutate the normalized source graph. The
//! overload adapter adds only correlated metadata headers and their annotation dependencies.
//! Normalized modules establish current availability and replay the existing class hierarchy
//! and import-alias decisions.

use super::meter::{SelectionMeter, SelectionResourceError};
use super::{Edge, EdgeKind, Selection, SelectionError};
#[cfg(test)]
use super::{Graph, ReferencedTypes};
use crate::Config;
use crate::syntax::{ImportMode, Module, Path};
use std::collections::{BTreeMap, BTreeSet};

mod closure;
mod inventory;
mod live;
mod overloads;
mod projection;
use crate::syntax::selected::MemberScope;
pub(super) use inventory::Capture;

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
    /// Membership index over `edges`; insertion order stays in the vector.
    edge_set: BTreeSet<Edge>,
}

/// One dependency discovered while lowering a selected signature.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct SourceDependency {
    pub(super) source: Path,
    pub(super) kind: EdgeKind,
    pub(super) target: Path,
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
            edge_set: BTreeSet::new(),
        }
    }

    /// Append an edge unless an equal edge exists, with one indexed lookup per insertion.
    fn add_edge(&mut self, kind: EdgeKind, target: Path) {
        let edge = Edge {
            kind,
            target: target.to_py(),
        };
        #[cfg(test)]
        tests::EDGE_PROBES.with(|probes| probes.set(probes.get() + 1));
        if self.edge_set.insert(edge.clone()) {
            self.edges.push(edge);
        }
    }

    fn remove_edges(&mut self, kind: EdgeKind) {
        self.edges.retain(|edge| edge.kind != kind);
        self.edge_set.retain(|edge| edge.kind != kind);
    }
}

/// One source import route retained alongside declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AliasSpec {
    origin: Path,
    target: Path,
    owner: Path,
    canonical_origin: Option<Path>,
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
    scopes: BTreeMap<Path, MemberScope>,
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

impl From<SourceSelectionError> for crate::PyBindgenError {
    fn from(error: SourceSelectionError) -> Self {
        match error {
            SourceSelectionError::Resource(error)
            | SourceSelectionError::Kernel(SelectionError::Resource(error)) => {
                error.into_generation()
            }
            error => Self::CodegenError(format!("selected source: {error:?}")),
        }
    }
}

impl From<SourceProjectionError> for crate::PyBindgenError {
    fn from(error: SourceProjectionError) -> Self {
        match error {
            SourceProjectionError::Resource(error)
            | SourceProjectionError::InvalidGraph(SelectionError::Resource(error)) => {
                error.into_generation()
            }
            error @ SourceProjectionError::InvalidGraph(_) => {
                Self::CodegenError(format!("selected projection: {error:?}"))
            }
        }
    }
}

#[cfg(test)]
mod tests;
