//! Live headers captured before candidate inheritance transformation.

use super::{
    AliasSpec, Availability, BTreeMap, BTreeSet, CallableKind, Capture, Declaration,
    DeclarationKind, EdgeKind, LiveInventory, Module, Path, SelectionMeter, SelectionResourceError,
    SourceInventory, SourceSelectionError,
};
use crate::{
    annotation::AnnotationFacts,
    selection::acquisition::{BlockedKind, BlockedLookup},
    syntax::{FunctionType, MethodType, selected::MemberScope},
};

impl LiveInventory {
    pub(super) fn blocked_availability(
        &self,
        path: &Path,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Option<Availability>, SelectionResourceError> {
        let mut best: Option<(&Path, &BlockedLookup)> = None;
        for (blocked, fact) in &self.facts.blocked {
            // This lookup is repeated for every projected declaration. Charge each entry so a
            // large blocked sidecar cannot hide unbounded prefix work behind one declaration.
            meter.visit()?;
            if (blocked == path || (fact.descendants && path.starts_with(blocked)))
                && best.is_none_or(|(best_path, _)| blocked.len() > best_path.len())
            {
                best = Some((blocked, fact));
            }
        }
        Ok(best.map(|(blocked, fact)| match fact.kind {
            BlockedKind::Disabled if blocked == path => Availability::Disabled,
            BlockedKind::Unsupported if blocked == path => Availability::Unsupported,
            BlockedKind::Disabled | BlockedKind::Unacquired | BlockedKind::Unsupported => {
                Availability::Unacquired
            }
        }))
    }
}

impl SourceInventory {
    /// Build from the complete acquired model, before either candidate removes inherited
    /// copies. Failed/unvisited declarations remain observations, never synthetic type nodes.
    #[allow(dead_code)]
    pub(crate) fn from_live(modules: &[Module], facts: &AnnotationFacts) -> Option<Self> {
        let mut meter = SelectionMeter::unbounded();
        Self::from_live_metered(modules, facts, &mut meter).expect("unbounded selection meter")
    }

    /// Build live selection headers while charging the sidecar and derived inventory shape.
    pub(crate) fn from_live_metered(
        modules: &[Module],
        facts: &AnnotationFacts,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Option<Self>, SelectionResourceError> {
        meter.entry()?;
        let Some(observations) = facts.selection() else {
            meter.exit()?;
            return Ok(None);
        };
        let shape = super::live_facts_shape(observations, meter)?;
        meter.charge(shape)?;
        let observations = observations.clone();
        let mut capture = Capture::default();
        let mut property_scopes = BTreeMap::new();
        let mut class_modules = BTreeMap::new();
        for module in modules {
            collect_class_modules(module, &mut class_modules, meter)?;
        }
        for module in modules {
            capture.live_module_metered(module, meter)?;
            let shape = live_property_scope_shape(module, meter)?;
            meter.charge(shape)?;
            collect_property_scopes(module, facts, &class_modules, &mut property_scopes, meter)?;
        }
        meter.charge(observations.enum_headers.len())?;
        for path in &observations.enum_headers {
            if let Some(owner) = path.parent() {
                meter.charge(2)?;
                capture.live_member(path.clone(), DeclarationKind::Enum, &owner);
            }
        }
        capture.inherited_live_nested_aliases(&observations, meter)?;
        let mut inventory = capture.finish_metered(meter)?;
        let mut live = LiveInventory {
            facts: observations,
            scopes: BTreeMap::new(),
        };
        super::charge_declarations_shape(&inventory.declarations, meter)?;
        for (path, hierarchy) in &live.facts.hierarchies {
            meter.visit()?;
            if !hierarchy.complete {
                meter.charge(1)?;
                live.facts.blocked.insert(
                    path.clone(),
                    BlockedLookup {
                        kind: BlockedKind::Unacquired,
                        descendants: true,
                    },
                );
            }
        }
        let declarations = inventory.declarations.clone();
        for (path, declaration) in &mut inventory.declarations {
            meter.visit()?;
            let is_method = matches!(declaration.kind, DeclarationKind::Method(_));
            let is_class_property = declaration.kind == DeclarationKind::Property
                && declaration
                    .owner
                    .as_ref()
                    .and_then(|owner| declarations.get(owner))
                    .is_some_and(|owner| owner.kind == DeclarationKind::Class);
            let is_function = matches!(declaration.kind, DeclarationKind::Function(_));
            if !is_method
                && !is_class_property
                && !is_function
                && declaration.kind != DeclarationKind::Property
            {
                continue;
            }
            let acquired_source = if is_method || is_class_property {
                facts.member_owner(&path.to_py()).map(Path::from_py)
            } else if is_function {
                let kind = if matches!(
                    declaration.kind,
                    DeclarationKind::Function(CallableKind::Closure)
                ) {
                    crate::annotation::CallableKind::Closure
                } else {
                    crate::annotation::CallableKind::Function
                };
                facts
                    .get_callable(&path.to_py(), kind)
                    .map(|observation| Path::from_py(&observation.source_member))
            } else {
                facts
                    .get_property(&path.to_py())
                    .map(|observation| Path::from_py(&observation.source_member))
            };
            let Some(source_member) = acquired_source else {
                meter.charge(1)?;
                live.facts.blocked.insert(
                    path.clone(),
                    BlockedLookup {
                        kind: BlockedKind::Unacquired,
                        descendants: false,
                    },
                );
                continue;
            };
            let source_owner = source_member
                .parent()
                .expect("acquired members have an owner");
            let mut annotation_scope = if is_method || is_class_property {
                enclosing_module(&declarations, &source_owner)
                    .or_else(|| source_owner.parent())
                    .unwrap_or_else(|| Path::from_py("builtins"))
            } else {
                source_owner.clone()
            };
            if declaration.kind == DeclarationKind::Property {
                match property_scopes.get(path) {
                    Some(Ok(Some(scope))) => annotation_scope = scope.clone(),
                    Some(Ok(None)) => {
                        // Intrinsic/untyped accessors do not depend on the unobserved
                        // defining module. Keep their acquired binding's namespace.
                        let owner = declaration.owner.as_ref().expect("property owner");
                        annotation_scope = if is_class_property {
                            enclosing_module(&declarations, owner).expect("class module")
                        } else {
                            owner.clone()
                        };
                    }
                    Some(Err(_)) | None => {
                        meter.charge(1)?;
                        live.facts.blocked.insert(
                            path.clone(),
                            BlockedLookup {
                                kind: BlockedKind::Unacquired,
                                descendants: false,
                            },
                        );
                        continue;
                    }
                }
            }
            if annotation_scope != Path::from_py("builtins")
                && declarations
                    .get(&annotation_scope)
                    .is_none_or(|owner| owner.kind != DeclarationKind::Module)
            {
                meter.charge(1)?;
                live.facts.blocked.insert(
                    path.clone(),
                    BlockedLookup {
                        kind: BlockedKind::Unacquired,
                        descendants: false,
                    },
                );
            }
            meter.charge(1)?;
            live.scopes.insert(
                path.clone(),
                MemberScope {
                    source_member: source_member.clone(),
                    annotation_scope,
                },
            );
            if (is_method || is_class_property)
                && source_member != *path
                && declarations.contains_key(&source_member)
            {
                meter.charge(2)?;
                declaration.owner = Some(source_owner);
                declaration.inherited_from = Some(source_member.clone());
                declaration.add_edge(EdgeKind::InheritedMember, source_member);
            }
        }
        meter.charge(1)?;
        inventory.live = Some(live);
        meter.exit()?;
        Ok(Some(inventory))
    }

    #[allow(dead_code)]
    pub(crate) fn member_scopes(&self) -> BTreeMap<Path, MemberScope> {
        let mut meter = SelectionMeter::unbounded();
        self.member_scopes_metered(&mut meter)
            .expect("unbounded selection meter")
    }

    pub(crate) fn member_scopes_metered(
        &self,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<BTreeMap<Path, MemberScope>, SelectionResourceError> {
        let Some(live) = &self.live else {
            return Ok(BTreeMap::new());
        };
        meter.charge(live.scopes.len())?;
        Ok(live.scopes.clone())
    }

    #[allow(dead_code)]
    pub(super) fn validate_live_roots(
        &self,
        roots: &BTreeSet<String>,
    ) -> Result<(), SourceSelectionError> {
        let mut meter = SelectionMeter::unbounded();
        self.validate_live_roots_metered(roots, &mut meter)
    }

    pub(super) fn validate_live_roots_metered(
        &self,
        roots: &BTreeSet<String>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SourceSelectionError> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        for root in roots {
            meter.visit().map_err(SourceSelectionError::Resource)?;
            // Projected typed declarations already combine generation policy and
            // acquisition evidence. This fallback covers addresses without a header.
            if self.declarations.contains_key(&Path::from_py(root)) {
                continue;
            }
            match live
                .blocked_availability(&Path::from_py(root), meter)
                .map_err(SourceSelectionError::Resource)?
            {
                Some(Availability::Disabled) => {
                    return Err(SourceSelectionError::DisabledRoot(root.clone()));
                }
                Some(Availability::Unacquired) => {
                    return Err(SourceSelectionError::UnacquiredRoot(root.clone()));
                }
                Some(Availability::Unsupported) => {
                    return Err(SourceSelectionError::UnsupportedRoot(root.clone()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Capture {
    /// Preserve inherited nested-class attributes as aliases to the defining class.
    fn inherited_live_nested_aliases(
        &mut self,
        facts: &crate::selection::acquisition::LiveSelectionFacts,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        let mut class_paths = BTreeSet::new();
        for declaration in self.declarations.values() {
            meter.visit()?;
            if declaration.kind == DeclarationKind::Class {
                meter.charge(1)?;
                class_paths.insert(declaration.path.clone());
            }
        }
        let mut nested = BTreeMap::<Path, Vec<Path>>::new();
        for child in self.declarations.values() {
            meter.visit()?;
            if child.kind == DeclarationKind::Class
                && child
                    .owner
                    .as_ref()
                    .is_some_and(|owner| class_paths.contains(owner))
            {
                meter.charge(1)?;
                nested
                    .entry(child.owner.as_ref().expect("class owner").clone())
                    .or_default()
                    .push(child.path.clone());
            }
        }
        let declared = self
            .declarations
            .values()
            .filter(|declaration| declaration.kind == DeclarationKind::Class)
            .map(|declaration| declaration.path.clone())
            .collect::<BTreeSet<_>>();
        let mut plans = Vec::new();
        let mut planned_targets = BTreeSet::new();
        for (class, hierarchy) in &facts.hierarchies {
            meter.visit()?;
            for base in &hierarchy.mro {
                meter.visit()?;
                let Some(children) = nested.get(base) else {
                    continue;
                };
                for child in children {
                    meter.visit()?;
                    let leaf = child.name();
                    let target = class.join(&leaf.clone().into());
                    if declared.contains(&target) || !planned_targets.insert(target.clone()) {
                        continue;
                    }
                    plans.push((child.clone(), target, class.clone()));
                }
            }
        }
        meter.charge(plans.len())?;
        for (origin, target, owner) in plans {
            meter.visit()?;
            self.aliases.push(AliasSpec {
                origin: origin.clone(),
                target,
                owner,
                canonical_origin: Some(origin),
            });
        }
        Ok(())
    }
}

fn enclosing_module(declarations: &BTreeMap<Path, Declaration>, start: &Path) -> Option<Path> {
    let mut cursor = start.clone();
    loop {
        let declaration = declarations.get(&cursor)?;
        match declaration.kind {
            DeclarationKind::Module => return Some(cursor),
            DeclarationKind::Class => {
                let owner = declaration.owner.as_ref()?;
                let owner_declaration = declarations.get(owner)?;
                match owner_declaration.kind {
                    DeclarationKind::Module => return Some(owner.clone()),
                    DeclarationKind::Class => cursor = owner.clone(),
                    _ => return None,
                }
            }
            _ => return None,
        }
    }
}

fn collect_property_scopes(
    module: &Module,
    facts: &AnnotationFacts,
    class_modules: &BTreeMap<Path, Option<Path>>,
    scopes: &mut BTreeMap<Path, Result<Option<Path>, &'static str>>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    meter.visit()?;
    for class in &module.classes {
        for property in class.acquired_properties() {
            meter.visit()?;
            let path = class.name.concat(&Path::from(property.name.name().clone()));
            scopes.insert(
                path.clone(),
                property.selection_annotation_scope(&path, facts, class_modules),
            );
        }
    }
    for property in &module.properties {
        meter.visit()?;
        scopes.insert(
            property.name.clone(),
            property.selection_annotation_scope(&property.name, facts, class_modules),
        );
    }
    for child in &module.submodules {
        collect_property_scopes(child, facts, class_modules, scopes, meter)?;
    }
    Ok(())
}

fn collect_class_modules(
    module: &Module,
    class_modules: &mut BTreeMap<Path, Option<Path>>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    meter.visit()?;
    for class in &module.classes {
        meter.visit()?;
        meter.charge(1)?;
        class_modules
            .entry(class.name.clone())
            .and_modify(|existing| {
                if existing.as_ref().is_some_and(|owner| owner != &module.name) {
                    *existing = None;
                }
            })
            .or_insert_with(|| Some(module.name.clone()));
    }
    for child in &module.submodules {
        collect_class_modules(child, class_modules, meter)?;
    }
    Ok(())
}

impl Capture {
    fn live_module_metered(
        &mut self,
        module: &Module,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        let shape = live_module_shape(module, meter)?;
        meter.charge(shape)?;
        self.live_module_metered_inner(module, meter)?;
        Ok(())
    }

    fn live_module_metered_inner(
        &mut self,
        module: &Module,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        meter.visit()?;
        self.ensure_module_metered(&module.name, meter)?;
        for class in &module.classes {
            meter.visit()?;
            let class_owner = class
                .name
                .parent()
                .filter(|owner| owner != &module.name)
                .unwrap_or_else(|| module.name.clone());
            self.live_member(class.name.clone(), DeclarationKind::Class, &class_owner);
            for method in class.acquired_methods() {
                meter.visit()?;
                let kind = live_callable_kind(&method.typ);
                let path = class.name.concat(&Path::from(method.name.name().clone()));
                self.live_member(path, DeclarationKind::Method(kind), &class.name);
            }
            for property in class.acquired_properties() {
                meter.visit()?;
                let path = class.name.concat(&Path::from(property.name.name().clone()));
                self.live_member(path, DeclarationKind::Property, &class.name);
            }
        }
        for py_enum in &module.enums {
            meter.visit()?;
            self.live_member(py_enum.name.clone(), DeclarationKind::Enum, &module.name);
        }
        for function in &module.functions {
            meter.visit()?;
            self.live_member(
                function.name.clone(),
                DeclarationKind::Function(live_callable_kind(&function.typ)),
                &module.name,
            );
        }
        for property in &module.properties {
            meter.visit()?;
            self.live_member(
                property.name.clone(),
                DeclarationKind::Property,
                &module.name,
            );
        }
        for type_var in &module.type_vars {
            meter.visit()?;
            self.live_member(
                type_var.name.clone(),
                DeclarationKind::TypeVariable,
                &module.name,
            );
        }
        for import in &module.imports {
            if import.origin != import.target {
                meter.visit()?;
                self.aliases.push(AliasSpec {
                    origin: import.origin.clone(),
                    target: import.target.clone(),
                    owner: module.name.clone(),
                    canonical_origin: None,
                });
            }
        }
        for child in &module.submodules {
            self.live_module_metered_inner(child, meter)?;
        }
        Ok(())
    }

    fn live_member(&mut self, path: Path, kind: DeclarationKind, owner: &Path) {
        let mut declaration =
            Declaration::new(path.clone(), kind, Some(owner.clone()), owner.clone());
        declaration.add_edge(EdgeKind::Owner, owner.clone());
        self.insert(declaration);
        self.scope_member(owner, &path);
    }

    #[allow(dead_code)]
    fn live_module(&mut self, module: &Module) {
        self.ensure_module(&module.name);
        for class in &module.classes {
            let class_owner = class
                .name
                .parent()
                .filter(|owner| owner != &module.name)
                .unwrap_or_else(|| module.name.clone());
            self.live_member(class.name.clone(), DeclarationKind::Class, &class_owner);
            for method in class.acquired_methods() {
                let kind = live_callable_kind(&method.typ);
                let path = class.name.concat(&Path::from(method.name.name().clone()));
                self.live_member(path, DeclarationKind::Method(kind), &class.name);
            }
            for property in class.acquired_properties() {
                let path = class.name.concat(&Path::from(property.name.name().clone()));
                self.live_member(path, DeclarationKind::Property, &class.name);
            }
        }
        for py_enum in &module.enums {
            self.live_member(py_enum.name.clone(), DeclarationKind::Enum, &module.name);
        }
        for function in &module.functions {
            self.live_member(
                function.name.clone(),
                DeclarationKind::Function(live_callable_kind(&function.typ)),
                &module.name,
            );
        }
        for property in &module.properties {
            self.live_member(
                property.name.clone(),
                DeclarationKind::Property,
                &module.name,
            );
        }
        for type_var in &module.type_vars {
            self.live_member(
                type_var.name.clone(),
                DeclarationKind::TypeVariable,
                &module.name,
            );
        }
        for import in &module.imports {
            if import.origin != import.target {
                self.aliases.push(AliasSpec {
                    origin: import.origin.clone(),
                    target: import.target.clone(),
                    owner: module.name.clone(),
                    canonical_origin: None,
                });
            }
        }
        for child in &module.submodules {
            self.live_module(child);
        }
    }
}

fn live_module_shape(
    module: &Module,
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
            .checked_add(
                class
                    .acquired_methods()
                    .len()
                    .checked_mul(2)
                    .ok_or_else(|| meter.overflow())?,
            )
            .ok_or_else(|| meter.overflow())?;
        shape = shape
            .checked_add(
                class
                    .acquired_properties()
                    .len()
                    .checked_mul(2)
                    .ok_or_else(|| meter.overflow())?,
            )
            .ok_or_else(|| meter.overflow())?;
    }
    for child in &module.submodules {
        shape = shape
            .checked_add(live_module_shape(child, meter)?)
            .ok_or_else(|| meter.overflow())?;
    }
    Ok(shape)
}

fn live_property_scope_shape(
    module: &Module,
    meter: &mut SelectionMeter<'_>,
) -> Result<usize, SelectionResourceError> {
    meter.visit()?;
    let mut shape = module.properties.len();
    for class in &module.classes {
        meter.visit()?;
        shape = shape
            .checked_add(class.acquired_properties().len())
            .ok_or_else(|| meter.overflow())?;
    }
    for child in &module.submodules {
        shape = shape
            .checked_add(live_property_scope_shape(child, meter)?)
            .ok_or_else(|| meter.overflow())?;
    }
    Ok(shape)
}

fn live_callable_kind(kind: &FunctionType) -> CallableKind {
    match kind {
        FunctionType::Function => CallableKind::Function,
        FunctionType::Closure => CallableKind::Closure,
        FunctionType::Method { typ, .. } => match typ {
            MethodType::InstanceMethod => CallableKind::Instance,
            MethodType::ClassMethod => CallableKind::Class,
            MethodType::StaticMethod => CallableKind::Static,
            MethodType::Constructor => CallableKind::Constructor,
            MethodType::Callable => CallableKind::Callable,
            MethodType::Unknown => CallableKind::Unknown,
        },
    }
}
