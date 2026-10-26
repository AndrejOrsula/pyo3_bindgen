//! Correlated callable declarations added from validated overload metadata.
//!
//! Overload signatures remain grouped in their source metadata. This adapter contributes only
//! canonical callable headers and the union of their local annotation dependencies to the
//! private selection graph.

use super::{
    Availability, CallableKind, Declaration, DeclarationKind, EdgeKind, SourceInventory, inventory,
};
use crate::overload::{CallableOwner, ResolvedOverloadGroup};
use crate::schema::FunctionKindIr;
use crate::selection::meter::{SelectionMeter, SelectionResourceError};
use crate::syntax::Path;
use crate::typing::Type;

impl SourceInventory {
    /// Add enabled awaited-result dependencies without changing raw callable declarations.
    pub(crate) fn add_async_facts<'a>(
        &mut self,
        facts: impl IntoIterator<Item = &'a crate::annotation::AsyncCallableFact>,
        enabled: bool,
        enum_alias_identity: bool,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        if !enabled {
            return Ok(());
        }
        for fact in facts {
            self.add_async_type(
                &fact.source_path,
                &fact.source_module,
                &fact.awaited_type,
                enum_alias_identity,
                meter,
            )?;
        }
        Ok(())
    }

    /// Add dependencies from the canonical external async sidecar in the current schema scope.
    pub(crate) fn add_async_metadata(
        &mut self,
        metadata: Option<&crate::async_metadata::AsyncMetadata>,
        schema: &crate::SchemaIr,
        enabled: bool,
        enum_alias_identity: bool,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        if !enabled {
            return Ok(());
        }
        let Some(metadata) = metadata else {
            return Ok(());
        };
        let modules = ModuleNames::new(schema);
        for callable in &metadata.callables {
            let Some(annotation) = callable.awaited_return.as_deref() else {
                continue;
            };
            meter.visit()?;
            let mut parse_nodes = 1usize;
            let mut in_identifier = false;
            for character in annotation.chars() {
                let identifier = character.is_alphanumeric() || matches!(character, '_' | '~');
                if identifier && !in_identifier || matches!(character, '[' | '|' | ',') {
                    parse_nodes = parse_nodes.checked_add(1).ok_or_else(|| meter.overflow())?;
                }
                in_identifier = identifier;
            }
            meter.charge(parse_nodes)?;
            let Ok(ty) = Type::parse_str(annotation, &mut crate::annotation::ParseFacts::default())
            else {
                continue;
            };
            let scope = modules.scope(&callable.path);
            self.add_async_type(&callable.path, &scope, &ty, enum_alias_identity, meter)?;
        }
        Ok(())
    }

    fn add_async_type(
        &mut self,
        source: &str,
        scope: &str,
        ty: &Type,
        enum_alias_identity: bool,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        let (nodes, _) = ty.resource_shape();
        meter.charge(nodes)?;
        let (Some(source), Some(scope)) = (
            Path::from_live_module(source).ok(),
            Path::from_live_module(scope).ok(),
        ) else {
            return Ok(());
        };
        visit_type_references(ty, &mut |name| {
            let Some(mut target) = resolve_local_reference(self, &scope, name, meter)? else {
                return Ok(());
            };
            if enum_alias_identity {
                meter.visit()?;
                if let Some(alias) = self.declarations.get(&target) {
                    if alias.kind == DeclarationKind::Alias {
                        meter.visit()?;
                        if let Some(origin) = alias.alias_origin.as_ref() {
                            meter.visit()?;
                            if self.declarations.get(origin).is_some_and(|declaration| {
                                declaration.kind == DeclarationKind::Enum
                            }) {
                                target = origin.clone();
                            }
                        }
                    }
                }
            }
            meter.charge(1)?;
            if let Some(declaration) = self.declarations.get_mut(&source) {
                declaration.add_edge(EdgeKind::TypeReference, target);
            }
            Ok(())
        })
    }

    /// Add callable headers and every local annotation dependency in enabled overload metadata.
    pub(crate) fn add_overload_groups(
        &mut self,
        groups: &[ResolvedOverloadGroup],
        enabled: bool,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.entry()?;
        meter.charge(groups.len())?;

        // Register every header before resolving annotations so forward references between
        // metadata-only callables resolve independently of source group order.
        for group in groups {
            meter.visit()?;
            meter.charge(2)?;
            let Some(path) = Path::from_live_module(&group.path).ok() else {
                continue;
            };
            let (owner, is_class) = match &group.owner {
                CallableOwner::Module(owner) => {
                    meter.charge(1)?;
                    let Some(owner) = Path::from_live_module(owner).ok() else {
                        continue;
                    };
                    (owner, false)
                }
                CallableOwner::Class(owner) => {
                    meter.charge(1)?;
                    let Some(owner) = Path::from_live_module(owner).ok() else {
                        continue;
                    };
                    (owner, true)
                }
            };
            if path.parent().as_ref() != Some(&owner) {
                // Validated metadata always names the immediate canonical owner. Keep this
                // adapter defensive if a caller supplies a resolved group from another source.
                continue;
            }
            if !self.declarations.contains_key(&owner) {
                // Resolved metadata is expected to have a canonical owner. Avoid adding a
                // dangling graph edge if a future caller bypasses that validation boundary.
                continue;
            }

            let (kind_matches_owner, callable_kind) = match (is_class, group.kind.as_ref()) {
                (false, Some(kind @ (FunctionKindIr::Function | FunctionKindIr::Closure)))
                | (true, Some(kind @ FunctionKindIr::Method { .. })) => {
                    (true, inventory::function_kind(kind))
                }
                _ => (false, CallableKind::Unknown),
            };
            let declaration_kind = if is_class {
                DeclarationKind::Method(callable_kind)
            } else {
                DeclarationKind::Function(callable_kind)
            };

            let existing_callable =
                self.declarations
                    .get(&path)
                    .is_some_and(|declaration| match declaration.kind {
                        DeclarationKind::Function(existing) if !is_class => {
                            kind_matches_owner && existing == callable_kind
                        }
                        DeclarationKind::Method(existing) if is_class => {
                            kind_matches_owner && existing == callable_kind
                        }
                        _ => false,
                    });
            if !existing_callable {
                if self.declarations.contains_key(&path) {
                    // The validator rejects collisions with non-callable declarations. Retain
                    // the original declaration defensively rather than overwriting its identity.
                    continue;
                }
                meter.charge(1)?;
                let mut declaration = Declaration::new(
                    path.clone(),
                    declaration_kind,
                    Some(owner.clone()),
                    owner.clone(),
                );
                declaration.metadata_overload_group = true;
                declaration.availability = if !enabled {
                    Availability::Disabled
                } else if kind_matches_owner {
                    Availability::Enabled
                } else {
                    Availability::Unacquired
                };
                meter.charge(1)?;
                declaration.add_edge(EdgeKind::Owner, owner.clone());
                self.declarations.insert(path.clone(), declaration);
                if let Some(owner_declaration) = self.declarations.get_mut(&owner) {
                    meter.charge(1)?;
                    owner_declaration.add_edge(EdgeKind::ScopeMember, path.clone());
                }
            } else if enabled && kind_matches_owner {
                if let Some(declaration) = self.declarations.get_mut(&path) {
                    // Existing ordinary declarations keep their kind, owner and availability.
                    // The marker only authorizes the metadata-backed presence exception.
                    declaration.metadata_overload_group = true;
                }
            }
        }

        if enabled {
            for group in groups {
                meter.visit()?;
                let Some(source) = Path::from_live_module(&group.path).ok() else {
                    continue;
                };
                let Some((scope, availability, metadata_group)) =
                    self.declarations.get(&source).map(|declaration| {
                        (
                            annotation_scope(self, declaration)
                                .unwrap_or_else(|| declaration.scope.clone()),
                            declaration.availability,
                            declaration.metadata_overload_group,
                        )
                    })
                else {
                    continue;
                };
                if !metadata_group || availability != Availability::Enabled {
                    continue;
                }
                for signature in &group.signatures {
                    meter.visit()?;
                    meter.charge(1)?;
                    for parameter in &signature.parameters {
                        collect_annotation_edges(
                            self,
                            &source,
                            &scope,
                            &parameter.annotation,
                            meter,
                        )?;
                    }
                    collect_annotation_edges(self, &source, &scope, &signature.return_type, meter)?;
                }
            }
        }

        meter.exit()
    }
}

fn annotation_scope(inventory: &SourceInventory, declaration: &Declaration) -> Option<Path> {
    if !matches!(declaration.kind, DeclarationKind::Method(_)) {
        return Some(declaration.scope.clone());
    }
    let mut owner = declaration.owner.clone()?;
    loop {
        let owner_declaration = inventory.declarations.get(&owner)?;
        if owner_declaration.kind == DeclarationKind::Module {
            return Some(owner);
        }
        owner = owner_declaration.owner.clone()?;
    }
}

fn collect_annotation_edges(
    inventory: &mut SourceInventory,
    source: &Path,
    scope: &Path,
    annotation: &str,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    meter.visit()?;
    if annotation.is_empty() {
        return Ok(());
    }
    // Each identifier can introduce a leaf, while brackets and separators can introduce a
    // container or union node. Charge this conservative syntax bound before parsing allocates
    // the type tree.
    let mut parse_nodes = 1usize;
    let mut in_identifier = false;
    for character in annotation.chars() {
        let identifier = character.is_alphanumeric() || matches!(character, '_' | '~');
        if identifier && !in_identifier || matches!(character, '[' | '|' | ',') {
            parse_nodes = parse_nodes.checked_add(1).ok_or_else(|| meter.overflow())?;
        }
        in_identifier = identifier;
    }
    meter.charge(parse_nodes)?;
    let Ok(ty) = Type::parse_str(annotation, &mut crate::annotation::ParseFacts::default()) else {
        return Ok(());
    };
    visit_type_references(&ty, &mut |name| {
        let Some(target) = resolve_local_reference(inventory, scope, name, meter)? else {
            return Ok(());
        };
        meter.charge(1)?;
        if let Some(declaration) = inventory.declarations.get_mut(source) {
            declaration.add_edge(EdgeKind::TypeReference, target);
        }
        Ok(())
    })
}

/// Every module name in a schema, indexed once so each callable resolves its enclosing
/// module by probing its own dotted ancestors.
struct ModuleNames<'a>(std::collections::BTreeSet<&'a str>);

impl<'a> ModuleNames<'a> {
    fn new(schema: &'a crate::SchemaIr) -> Self {
        fn visit<'a>(
            modules: &'a [crate::ModuleIr],
            names: &mut std::collections::BTreeSet<&'a str>,
        ) {
            for module in modules {
                names.insert(&module.name);
                visit(&module.submodules, names);
            }
        }
        let mut names = std::collections::BTreeSet::new();
        visit(&schema.modules, &mut names);
        Self(names)
    }

    /// The longest module name that is a dotted ancestor of `callable_path`, else the
    /// path's own parent spelling.
    fn scope(&self, callable_path: &str) -> String {
        callable_path
            .rmatch_indices('.')
            .map(|(dot, _)| &callable_path[..dot])
            .find(|ancestor| {
                #[cfg(test)]
                tests::SCOPE_PROBES.with(|probes| probes.set(probes.get() + 1));
                self.0.contains(ancestor)
            })
            .unwrap_or_else(|| {
                callable_path
                    .rsplit_once('.')
                    .map_or(callable_path, |(parent, _)| parent)
            })
            .to_owned()
    }
}

fn resolve_local_reference(
    inventory: &SourceInventory,
    scope: &Path,
    name: &str,
    meter: &mut SelectionMeter<'_>,
) -> Result<Option<Path>, SelectionResourceError> {
    meter.visit()?;
    let name = name.split_once('[').map_or(name, |(base, _)| base);
    let Some(reference) = Path::from_live_module(name).ok() else {
        return Ok(None);
    };
    meter.visit()?;
    let scoped = scope.concat(&reference);
    if inventory.declarations.contains_key(&scoped) {
        return Ok(Some(scoped));
    }
    meter.visit()?;
    if inventory.declarations.contains_key(&reference) {
        return Ok(Some(reference));
    }
    Ok(None)
}

fn visit_type_references(
    ty: &Type,
    visit: &mut impl FnMut(&str) -> Result<(), SelectionResourceError>,
) -> Result<(), SelectionResourceError> {
    match ty {
        Type::Other(name) => visit(name),
        Type::Optional(inner)
        | Type::Collection(inner)
        | Type::FixedArray(inner, _)
        | Type::PyFrozenSet(inner)
        | Type::PyList(inner)
        | Type::PySet(inner) => visit_type_references(inner, visit),
        Type::Union(items) | Type::PyTuple(items) => {
            for item in items {
                visit_type_references(item, visit)?;
            }
            Ok(())
        }
        Type::PyDict {
            key_type,
            value_type,
        } => {
            visit_type_references(key_type, visit)?;
            visit_type_references(value_type, visit)
        }
        Type::PyFunction {
            param_types,
            return_annotation,
        } => {
            for parameter in param_types {
                visit_type_references(parameter, visit)?;
            }
            visit_type_references(return_annotation, visit)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static SCOPE_PROBES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The per-callable module scan that `ModuleNames` replaced, counting module visits.
    fn scanned_scope(schema: &SchemaIr, callable_path: &str, visits: &mut u64) -> String {
        fn visit<'a>(
            modules: &'a [ModuleIr],
            callable_path: &str,
            selected: &mut Option<&'a str>,
            visits: &mut u64,
        ) {
            for module in modules {
                *visits += 1;
                if callable_path
                    .strip_prefix(&module.name)
                    .is_some_and(|suffix| suffix.starts_with('.'))
                    && selected.is_none_or(|current| module.name.len() > current.len())
                {
                    *selected = Some(&module.name);
                }
                visit(&module.submodules, callable_path, selected, visits);
            }
        }
        let mut selected = None;
        visit(&schema.modules, callable_path, &mut selected, visits);
        selected
            .unwrap_or_else(|| {
                callable_path
                    .rsplit_once('.')
                    .map_or(callable_path, |(parent, _)| parent)
            })
            .to_owned()
    }

    fn module(name: &str, submodules: Vec<ModuleIr>) -> ModuleIr {
        serde_json::from_value(serde_json::json!({"name": name, "is_package": true}))
            .map(|module: ModuleIr| ModuleIr {
                submodules,
                ..module
            })
            .unwrap()
    }

    #[test]
    fn callable_scopes_probe_ancestors_instead_of_scanning_every_module() {
        let mut counts = Vec::new();
        for count in [64, 128] {
            let schema = SchemaIr {
                modules: (0..count)
                    .map(|index| {
                        module(
                            &format!("m{index}"),
                            vec![module(&format!("m{index}.sub"), Vec::new())],
                        )
                    })
                    .collect(),
            };
            let modules = ModuleNames::new(&schema);
            let mut visits = 0;
            SCOPE_PROBES.with(|probes| probes.set(0));
            for index in 0..count {
                for path in [
                    format!("m{index}.sub.f"),
                    format!("m{index}.sub.C.method"),
                    format!("m{index}.missing.f"),
                    format!("elsewhere{index}.f"),
                ] {
                    assert_eq!(
                        modules.scope(&path),
                        scanned_scope(&schema, &path, &mut visits),
                        "{path}"
                    );
                }
            }
            counts.push((visits, SCOPE_PROBES.with(std::cell::Cell::get)));
        }
        // Each query scanned all 2n modules; the index probes at most each path's dots.
        assert_eq!(counts, [(4 * 64 * 128, 6 * 64), (4 * 128 * 256, 6 * 128)]);
        assert_eq!(
            ModuleNames::new(&SchemaIr {
                modules: Vec::new()
            })
            .scope("bare"),
            "bare"
        );
    }
    use crate::Config;
    use crate::annotation::AnnotationFacts;
    use crate::normalized::{AcquisitionFacts, NormalizationInput, normalize};
    use crate::overload::OverloadSignature;
    use crate::resource::{BudgetTracker, GenerationBudget, ResourceKind};
    use crate::schema::{ClassIr, FunctionIr, ModuleIr, ParameterIr, ParameterKindIr, SchemaIr};
    use crate::schema_validation::validate_schema;
    use crate::selection::ReferencedTypes;
    use crate::selection::source::SourceSelectionError;
    use crate::syntax::{IrSchemaAnnotations, Module};

    fn schema() -> SchemaIr {
        SchemaIr {
            modules: vec![ModuleIr {
                name: "pkg".to_owned(),
                docstring: None,
                is_package: true,
                classes: vec![
                    ClassIr {
                        name: "pkg.Widget".to_owned(),
                        base_classes: Vec::new(),
                        docstring: None,
                        methods: Vec::new(),
                        properties: Vec::new(),
                    },
                    ClassIr {
                        name: "pkg.Record".to_owned(),
                        base_classes: Vec::new(),
                        docstring: None,
                        methods: Vec::new(),
                        properties: Vec::new(),
                    },
                ],
                enums: Vec::new(),
                functions: vec![FunctionIr {
                    name: "pkg.ordinary".to_owned(),
                    kind: FunctionKindIr::Function,
                    params: Vec::new(),
                    return_type: String::new(),
                    docstring: None,
                }],
                properties: Vec::new(),
                submodules: Vec::new(),
                prelude: Vec::new(),
                imports: Vec::new(),
                type_vars: Vec::new(),
            }],
        }
    }

    fn group(
        path: &str,
        owner: CallableOwner,
        kind: Option<FunctionKindIr>,
        annotations: &[&str],
    ) -> ResolvedOverloadGroup {
        ResolvedOverloadGroup {
            path: path.to_owned(),
            owner,
            kind,
            signatures: annotations
                .iter()
                .map(|annotation| OverloadSignature {
                    parameters: vec![ParameterIr {
                        name: "value".to_owned(),
                        kind: ParameterKindIr::PositionalOrKeyword,
                        annotation: (*annotation).to_owned(),
                        has_default: false,
                    }],
                    return_type: (*annotation).to_owned(),
                })
                .collect(),
            capture_representable: true,
        }
    }

    fn prepared() -> (SourceInventory, Vec<Module>, Config) {
        let schema = schema();
        let cfg = Config::default();
        let validated = validate_schema(&schema, &cfg).unwrap();
        let inventory = SourceInventory::from_validated(&validated);
        let annotations = IrSchemaAnnotations::new(&schema.modules);
        let mut facts = AnnotationFacts::default();
        let modules = schema
            .modules
            .iter()
            .map(|module| Module::from_ir_in_schema(&cfg, module, &annotations, &mut facts))
            .collect::<crate::Result<Vec<_>>>()
            .unwrap();
        let normalized = normalize(
            NormalizationInput {
                acquisition: AcquisitionFacts::external_ir(vec!["overload-test".to_owned()], None)
                    .with_annotations(facts),
                config: cfg.clone(),
                modules,
                dependency_diagnostics: Vec::new(),
                live_parents: Vec::new(),
            },
            &BudgetTracker::new(GenerationBudget::default()),
        )
        .unwrap();
        (inventory, normalized.graph().modules().to_vec(), cfg)
    }

    #[test]
    fn async_enum_alias_edges_use_canonical_owner_only_when_opted_in() {
        fn inventory() -> SourceInventory {
            let module = Path::from_py("pkg");
            let enum_path = Path::from_py("owner.Mode");
            let alias_path = Path::from_py("pkg.PublicMode");
            let source_path = Path::from_py("pkg.Owner.finish");
            let mut enum_declaration = Declaration::new(
                enum_path.clone(),
                DeclarationKind::Enum,
                Some(Path::from_py("owner")),
                Path::from_py("owner"),
            );
            enum_declaration.availability = Availability::Enabled;
            let mut alias = Declaration::new(
                alias_path,
                DeclarationKind::Alias,
                Some(module.clone()),
                module.clone(),
            );
            alias.alias_origin = Some(enum_path);
            let source = Declaration::new(
                source_path,
                DeclarationKind::Method(CallableKind::Instance),
                Some(Path::from_py("pkg.Owner")),
                module.clone(),
            );
            SourceInventory {
                declarations: [
                    (
                        module.clone(),
                        Declaration::new(module.clone(), DeclarationKind::Module, None, module),
                    ),
                    (
                        Path::from_py("owner"),
                        Declaration::new(
                            Path::from_py("owner"),
                            DeclarationKind::Module,
                            None,
                            Path::from_py("owner"),
                        ),
                    ),
                    (enum_declaration.path.clone(), enum_declaration),
                    (alias.path.clone(), alias),
                    (source.path.clone(), source),
                ]
                .into_iter()
                .collect(),
                aliases: Vec::new(),
                live: None,
            }
        }

        let ty =
            Type::parse_str("PublicMode", &mut crate::annotation::ParseFacts::default()).unwrap();
        let mut ordinary = inventory();
        ordinary
            .add_async_type(
                "pkg.Owner.finish",
                "pkg",
                &ty,
                false,
                &mut SelectionMeter::unbounded(),
            )
            .unwrap();
        assert!(ordinary
            .declaration("pkg.Owner.finish")
            .unwrap()
            .edges
            .iter()
            .any(|edge| edge.kind == EdgeKind::TypeReference && edge.target == "pkg.PublicMode"));

        let mut canonical = inventory();
        canonical
            .add_async_type(
                "pkg.Owner.finish",
                "pkg",
                &ty,
                true,
                &mut SelectionMeter::unbounded(),
            )
            .unwrap();
        assert!(
            canonical
                .declaration("pkg.Owner.finish")
                .unwrap()
                .edges
                .iter()
                .any(|edge| edge.kind == EdgeKind::TypeReference && edge.target == "owner.Mode")
        );
    }

    #[test]
    fn metadata_only_root_uses_every_signature_dependency_without_duplicating_ordinary_callable() {
        let (mut inventory, modules, cfg) = prepared();
        let ordinary_before = inventory.declaration("pkg.ordinary").unwrap().clone();
        let groups = [
            group(
                "pkg.from_stub",
                CallableOwner::Module("pkg".to_owned()),
                Some(FunctionKindIr::Function),
                &["int", "pkg.Widget"],
            ),
            group(
                "pkg.ordinary",
                CallableOwner::Module("pkg".to_owned()),
                Some(FunctionKindIr::Function),
                &["pkg.Widget"],
            ),
        ];
        inventory
            .add_overload_groups(&groups, true, &mut SelectionMeter::unbounded())
            .unwrap();
        let ordinary = inventory.declaration("pkg.ordinary").unwrap();
        assert_eq!(ordinary.kind, ordinary_before.kind);
        assert_eq!(ordinary.owner, ordinary_before.owner);
        assert_eq!(
            inventory
                .declarations()
                .filter(|declaration| declaration.path.to_py() == "pkg.ordinary")
                .count(),
            1
        );

        let projection = inventory.project(&modules, &cfg).unwrap();
        let selected = projection
            .select(&["pkg.from_stub"], ReferencedTypes::Include)
            .unwrap();
        assert!(selected.selection.retained.contains_key("pkg.from_stub"));
        assert!(selected.selection.retained.contains_key("pkg.Widget"));
        let ordinary = projection
            .select(&["pkg.ordinary"], ReferencedTypes::Include)
            .unwrap();
        assert!(ordinary.selection.retained.contains_key("pkg.Widget"));
    }

    #[test]
    fn dynamic_policy_sees_nonfirst_signature_reference_and_disabled_groups_stay_unavailable() {
        let (mut inventory, modules, cfg) = prepared();
        let groups = [group(
            "pkg.from_stub",
            CallableOwner::Module("pkg".to_owned()),
            Some(FunctionKindIr::Function),
            &["int", "pkg.Widget"],
        )];
        inventory
            .add_overload_groups(&groups, true, &mut SelectionMeter::unbounded())
            .unwrap();
        let projection = inventory.project(&modules, &cfg).unwrap();
        let dynamic = projection
            .select(&["pkg.from_stub"], ReferencedTypes::Dynamic)
            .unwrap();
        assert!(!dynamic.selection.retained.contains_key("pkg.Widget"));

        let (mut disabled, modules, cfg) = prepared();
        disabled
            .add_overload_groups(&groups, false, &mut SelectionMeter::unbounded())
            .unwrap();
        let projection = disabled.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection
                .declaration("pkg.from_stub")
                .unwrap()
                .availability,
            Availability::Disabled
        );
        assert!(matches!(
            projection.select(&["pkg.from_stub"], ReferencedTypes::Include),
            Err(SourceSelectionError::DisabledRoot(path)) if path == "pkg.from_stub"
        ));
        assert!(matches!(
            projection.select(&["pkg.unknown"], ReferencedTypes::Include),
            Err(SourceSelectionError::MissingRoot(path)) if path == "pkg.unknown"
        ));
    }

    #[test]
    fn unresolved_legacy_kind_is_unacquired_and_bad_owner_kind_is_defensive() {
        let (mut inventory, modules, cfg) = prepared();
        let groups = [
            group(
                "pkg.Widget.legacy",
                CallableOwner::Class("pkg.Widget".to_owned()),
                None,
                &["pkg.Widget"],
            ),
            group(
                "pkg.Widget.bad_kind",
                CallableOwner::Class("pkg.Widget".to_owned()),
                Some(FunctionKindIr::Function),
                &["int"],
            ),
            group(
                "pkg.Widget.static_call",
                CallableOwner::Class("pkg.Widget".to_owned()),
                Some(FunctionKindIr::Method {
                    method_type: crate::schema::MethodKindIr::Static,
                }),
                &["int"],
            ),
            group(
                "pkg.Widget.classmethod_dependency",
                CallableOwner::Class("pkg.Widget".to_owned()),
                Some(FunctionKindIr::Method {
                    method_type: crate::schema::MethodKindIr::Static,
                }),
                &["int", "Record"],
            ),
        ];
        inventory
            .add_overload_groups(&groups, true, &mut SelectionMeter::unbounded())
            .unwrap();
        let projection = inventory.project(&modules, &cfg).unwrap();
        assert_eq!(
            projection
                .declaration("pkg.Widget.legacy")
                .unwrap()
                .availability,
            Availability::Unacquired
        );
        assert_eq!(
            projection
                .declaration("pkg.Widget.bad_kind")
                .unwrap()
                .availability,
            Availability::Unacquired
        );
        let static_call = projection.declaration("pkg.Widget.static_call").unwrap();
        assert_eq!(static_call.owner.as_ref().unwrap().to_py(), "pkg.Widget");
        assert_eq!(
            static_call.kind,
            DeclarationKind::Method(CallableKind::Static)
        );
        let class_method = projection
            .select(
                &["pkg.Widget.classmethod_dependency"],
                ReferencedTypes::Include,
            )
            .unwrap();
        assert!(class_method.selection.retained.contains_key("pkg.Record"));
    }

    #[test]
    fn inventory_augmentation_charges_before_adding_derived_nodes() {
        let (mut inventory, _, _) = prepared();
        let groups = [group(
            "pkg.from_stub",
            CallableOwner::Module("pkg".to_owned()),
            Some(FunctionKindIr::Function),
            &["int"],
        )];
        let budget = BudgetTracker::new(GenerationBudget {
            max_model_nodes: 1,
            ..GenerationBudget::default()
        });
        let mut meter = SelectionMeter::new(&budget, crate::resource::ResourcePhase::Emission);
        let result = inventory.add_overload_groups(&groups, true, &mut meter);
        assert!(matches!(
            result,
            Err(SelectionResourceError::Limit(ref error))
                if error.kind == ResourceKind::ModelNodes
        ));
        assert!(inventory.declaration("pkg.from_stub").is_none());
    }
}
