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
mod tests {
    use super::*;

    thread_local! {
        pub(super) static EDGE_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The scan `add_edge` replaced: one comparison per existing edge.
    fn scanned_insert(edges: &mut Vec<Edge>, edge: Edge, comparisons: &mut u64) {
        for existing in edges.iter() {
            *comparisons += 1;
            if *existing == edge {
                return;
            }
        }
        edges.push(edge);
    }

    fn adversarial_edges(count: usize) -> Vec<(EdgeKind, Path)> {
        // Distinct targets defeat early exits; repeats and a second kind exercise dedup.
        let mut edges = (0..count)
            .map(|index| {
                (
                    EdgeKind::TypeReference,
                    Path::from_py(&format!("pkg.T{index}")),
                )
            })
            .collect::<Vec<_>>();
        edges.push((EdgeKind::TypeReference, Path::from_py("pkg.T0")));
        edges.push((EdgeKind::Ancestor, Path::from_py("pkg.T0")));
        edges
    }

    #[test]
    fn edge_insertion_is_one_probe_per_edge_and_keeps_first_seen_order() {
        let mut counts = Vec::new();
        for count in [128, 256] {
            let mut declaration = Declaration::new(
                Path::from_py("pkg.f"),
                DeclarationKind::Function(CallableKind::Function),
                None,
                Path::from_py("pkg"),
            );
            let mut scanned = Vec::new();
            let mut comparisons = 0;
            EDGE_PROBES.with(|probes| probes.set(0));
            for (kind, target) in adversarial_edges(count) {
                let edge = Edge {
                    kind,
                    target: target.to_py(),
                };
                scanned_insert(&mut scanned, edge, &mut comparisons);
                declaration.add_edge(kind, target);
            }
            assert_eq!(declaration.edges, scanned);
            assert_eq!(declaration.edges.len(), count + 1);
            counts.push((comparisons, EDGE_PROBES.with(std::cell::Cell::get)));
        }
        // The scan grows quadratically; the index grows with the insertions.
        assert_eq!(counts, [(8_257, 130), (32_897, 258)]);

        let mut declaration = Declaration::new(
            Path::from_py("pkg.C"),
            DeclarationKind::Class,
            None,
            Path::from_py("pkg"),
        );
        declaration.add_edge(EdgeKind::Owner, Path::from_py("pkg"));
        declaration.remove_edges(EdgeKind::Owner);
        declaration.add_edge(EdgeKind::Owner, Path::from_py("pkg.outer"));
        declaration.add_edge(EdgeKind::Owner, Path::from_py("pkg"));
        assert_eq!(
            declaration
                .edges
                .iter()
                .map(|edge| edge.target.as_str())
                .collect::<Vec<_>>(),
            ["pkg.outer", "pkg"]
        );
    }
    use crate::annotation::AnnotationFacts;
    use crate::normalized::{AcquisitionFacts, NormalizationInput};
    use crate::resource::{BudgetTracker, GenerationBudget};
    use crate::schema::{
        ClassIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
        MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
    };
    use crate::selection::acquisition::{BlockedKind, DescendantScope};
    use crate::selection::{Cause, Extent, Visit};
    use crate::syntax::{IrSchemaAnnotations, Module};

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
        let validated = crate::schema_validation::validate_schema(&schema, cfg).unwrap();
        let inventory = SourceInventory::from_validated(&validated);
        let annotations = IrSchemaAnnotations::new(&schema.modules);
        let mut facts = AnnotationFacts::default();
        let modules = schema
            .modules
            .iter()
            .map(|module| Module::from_ir_in_schema(cfg, module, &annotations, &mut facts))
            .collect::<crate::Result<Vec<_>>>()
            .unwrap();
        let normalized = crate::normalized::normalize(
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
        (inventory, normalized.graph().modules().to_vec())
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
                    SourceDependency {
                        source: Path::from_py("shadow.B.bar"),
                        kind: EdgeKind::Export,
                        target: Path::from_py("shadow.A.foo"),
                    },
                    SourceDependency {
                        source: Path::from_py("shadow.B.bar"),
                        kind: EdgeKind::Export,
                        target: Path::from_py("shadow.A.unrelated"),
                    },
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
                    SourceDependency {
                        source: Path::from_py("shadow.B.bar"),
                        kind: EdgeKind::Export,
                        target: Path::from_py("shadow.A.unrelated"),
                    },
                    SourceDependency {
                        source: Path::from_py("shadow.B.bar"),
                        kind: EdgeKind::Export,
                        target: Path::from_py("shadow.A.foo"),
                    },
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
        let mut declarations = inventory.declarations;
        let import_mode =
            ImportMode::Static(modules.iter().map(|module| module.name.clone()).collect());
        let lookup_cfg = Config {
            traverse_submodules: true,
            ..cfg.clone()
        };
        let mut meter = SelectionMeter::unbounded();
        projection::project_direct_alias_export(
            &mut declarations,
            &alias,
            &modules,
            &cfg,
            &lookup_cfg,
            &import_mode,
            &mut meter,
        )
        .unwrap();

        // Two observed rewrites (3 each), canonical target (1), and the resulting export edge
        // (1). A no-op resolver callback would report only three nodes.
        assert_eq!(meter.nodes(), 8);
        assert!(
            declarations[&Path::from_py("api.Target")]
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::Export && edge.target == "other.Target")
        );
    }

    #[test]
    fn blocked_prefix_lookup_work_is_bounded_by_path_depth() {
        const BLOCKED_COUNT: usize = 257;
        let mut facts = AnnotationFacts::default();
        facts.enable_selection();
        let selection = facts.selection_mut().expect("selection sidecar");
        for index in 0..BLOCKED_COUNT {
            selection.record_blocked(
                Path::from_py(&format!("blocked.item{index}")),
                BlockedKind::Unacquired,
                DescendantScope::Exact,
            );
        }
        selection.record_blocked(
            Path::from_py("requested"),
            BlockedKind::Unacquired,
            DescendantScope::Subtree,
        );
        selection.record_blocked(
            Path::from_py("requested.exact"),
            BlockedKind::Disabled,
            DescendantScope::Exact,
        );
        selection.record_blocked(
            Path::from_py("other.closed"),
            BlockedKind::Unsupported,
            DescendantScope::Exact,
        );
        let live = LiveInventory {
            facts: facts.selection().expect("selection sidecar").clone(),
            scopes: BTreeMap::new(),
        };
        let mut meter = SelectionMeter::unbounded();
        assert_eq!(
            live.blocked_availability(&Path::from_py("requested.exact"), &mut meter)
                .unwrap(),
            Some(Availability::Disabled)
        );
        assert_eq!(meter.nodes(), 1);
        assert_eq!(
            live.blocked_availability(&Path::from_py("requested.child"), &mut meter)
                .unwrap(),
            Some(Availability::Unacquired)
        );
        assert_eq!(meter.nodes(), 3);
        assert_eq!(
            live.blocked_availability(&Path::from_py("other.closed.child"), &mut meter)
                .unwrap(),
            None
        );
        assert_eq!(meter.nodes(), 6);
        assert_eq!(
            live.blocked_availability(&Path::from_py("other.closed"), &mut meter)
                .unwrap(),
            Some(Availability::Unsupported)
        );
        assert_eq!(meter.nodes(), 7);
        assert!(meter.nodes() < BLOCKED_COUNT);

        let tracker = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 1,
            ..GenerationBudget::default()
        });
        let mut low_budget =
            SelectionMeter::new(&tracker, crate::resource::ResourcePhase::Emission);
        assert!(matches!(
            live.blocked_availability(&Path::from_py("requested.child"), &mut low_budget),
            Err(SelectionResourceError::Limit(
                crate::resource::ResourceLimitExceeded {
                    kind: crate::resource::ResourceKind::ModelNodes,
                    observed: 2,
                    limit: 1,
                    ..
                }
            ))
        ));
    }

    #[test]
    fn inherited_scope_index_work_is_metered_once() {
        const CLASS_COUNT: usize = 32;
        const UNRELATED_COUNT: usize = 32;
        let cfg = Config::default();
        let mut schema = fixture();
        let backend = &mut schema.modules[0];
        for index in 0..CLASS_COUNT {
            backend.classes.push(class(
                &format!("backend.Inherited{index}"),
                &["backend.Base"],
                Vec::new(),
                Vec::new(),
            ));
        }
        backend.functions.extend((0..UNRELATED_COUNT).map(|index| {
            function(
                &format!("backend.unrelated{index}"),
                FunctionKindIr::Function,
            )
        }));
        let (inventory, modules) = prepared(schema, &cfg);
        let tracker = BudgetTracker::new(GenerationBudget::default());
        let mut meter = SelectionMeter::new(&tracker, crate::resource::ResourcePhase::Emission);
        let projection = inventory
            .project_metered(&modules, &cfg, &mut meter)
            .unwrap();
        for index in 0..CLASS_COUNT {
            assert!(
                projection
                    .declaration(&format!("backend.Inherited{index}.base"))
                    .is_some()
            );
            assert!(
                projection
                    .declaration(&format!("backend.Inherited{index}.base_value"))
                    .is_some()
            );
        }
        assert_eq!(meter.nodes(), 3801);

        let tracker = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 3800,
            ..GenerationBudget::default()
        });
        let mut low_budget =
            SelectionMeter::new(&tracker, crate::resource::ResourcePhase::Emission);
        assert!(matches!(
            inventory.project_metered(&modules, &cfg, &mut low_budget),
            Err(SourceProjectionError::Resource(
                SelectionResourceError::Limit(crate::resource::ResourceLimitExceeded {
                    kind: crate::resource::ResourceKind::ModelNodes,
                    observed: 3801,
                    limit: 3800,
                    ..
                })
            ))
        ));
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
