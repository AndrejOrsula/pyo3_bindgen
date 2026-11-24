//! Schema-to-source declaration inventory capture.

use super::super::meter::{SelectionMeter, SelectionResourceError};
use super::{AliasSpec, CallableKind, Declaration, DeclarationKind, EdgeKind, SourceInventory};
use crate::schema::{ClassIr, FunctionKindIr, MethodKindIr, ModuleIr, SchemaIr};
use crate::schema_validation::ValidatedSchema;
use crate::syntax::Path;
use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;

impl SourceInventory {
    /// Capture canonical declarations from a schema that crossed IR validation.
    #[cfg(test)]
    pub(crate) fn from_validated(validated: &ValidatedSchema<'_>) -> Self {
        let mut meter = SelectionMeter::unbounded();
        Self::from_validated_metered(validated, &mut meter).expect("unbounded selection meter")
    }

    /// Capture borrowed validated declaration headers while charging each derived entity.
    pub(crate) fn from_validated_metered(
        validated: &ValidatedSchema<'_>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<Self, SelectionResourceError> {
        meter.entry()?;
        let nested_owners = validated.nested_owners();
        let c3_linearizations = validated.c3_linearizations();
        let schema = validated.schema();
        let mut capture = Capture::default();
        for module in &schema.modules {
            capture.module_metered(module, meter)?;
        }
        let nested = capture.attach_nested_owners(nested_owners, meter)?;
        if !nested.is_empty() {
            capture.inherited_nested_aliases(schema, &nested, c3_linearizations, meter)?;
        }
        let inventory = capture.finish_metered(meter)?;
        meter.exit()?;
        Ok(inventory)
    }
}

#[derive(Default)]
pub(in crate::selection) struct Capture {
    pub(super) declarations: BTreeMap<Path, Declaration>,
    pub(super) aliases: Vec<AliasSpec>,
}

fn collect_classes<'a>(module: &'a ModuleIr, classes: &mut BTreeMap<&'a str, &'a ClassIr>) {
    for class in &module.classes {
        classes.insert(class.name.as_str(), class);
    }
    for submodule in &module.submodules {
        collect_classes(submodule, classes);
    }
}

fn resolve_ancestors<'a>(
    class: &ClassIr,
    classes: &BTreeMap<&str, &ClassIr>,
    c3_linearizations: Option<&'a BTreeMap<String, Vec<String>>>,
    meter: &mut SelectionMeter<'_>,
) -> Result<Cow<'a, [String]>, SelectionResourceError> {
    if let Some(linearizations) = c3_linearizations {
        return Ok(Cow::Borrowed(
            linearizations
                .get(class.name.as_str())
                .and_then(|mro| mro.get(1..))
                .unwrap_or_default(),
        ));
    }

    let mut seen_bases = BTreeSet::new();
    let mut pending = class.base_classes.iter().rev().cloned().collect::<Vec<_>>();
    let mut ancestors = Vec::new();
    while let Some(base) = pending.pop() {
        meter.visit()?;
        if !seen_bases.insert(base.clone()) {
            continue;
        }
        if let Some(base_class) = classes.get(base.as_str()) {
            for ancestor in base_class.base_classes.iter().rev() {
                pending.push(ancestor.clone());
            }
        }
        ancestors.push(base);
    }
    Ok(Cow::Owned(ancestors))
}

fn plan_nested_aliases<'children, 'class>(
    class_path: &'class str,
    ancestors: &[String],
    nested: &BTreeMap<&'children str, Vec<&'children str>>,
    classes: &BTreeMap<&str, &ClassIr>,
    plans: &mut Vec<(&'children str, String, &'class str)>,
    meter: &mut SelectionMeter<'_>,
) -> Result<(), SelectionResourceError> {
    let mut planned_aliases = BTreeSet::new();
    for base in ancestors {
        meter.visit()?;
        let Some(children) = nested.get(base.as_str()) else {
            continue;
        };
        for child in children {
            meter.visit()?;
            let leaf = child.rsplit('.').next().ok_or_else(|| meter.overflow())?;
            let alias = format!("{class_path}.{leaf}");
            if classes.contains_key(alias.as_str()) || !planned_aliases.insert(alias.clone()) {
                continue;
            }
            plans.push((*child, alias, class_path));
        }
    }
    Ok(())
}

impl Capture {
    fn attach_nested_owners<'a>(
        &mut self,
        nested_owners: &'a BTreeMap<String, String>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<BTreeMap<&'a str, Vec<&'a str>>, SelectionResourceError> {
        meter.charge(nested_owners.len())?;
        let mut nested = BTreeMap::<&str, Vec<&str>>::new();
        for (class_path, owner_path) in nested_owners {
            meter.visit()?;
            nested
                .entry(owner_path.as_str())
                .or_default()
                .push(class_path.as_str());
            let class_path = Path::from_py(class_path);
            let owner_path = Path::from_py(owner_path);
            if let Some(class) = self.declarations.get_mut(&class_path) {
                class.owner = Some(owner_path.clone());
                class.scope = owner_path.clone();
                class.remove_edges(EdgeKind::Owner);
                class.add_edge(EdgeKind::Owner, owner_path.clone());
                self.scope_member_metered(&owner_path, &class_path, meter)?;
            }
        }
        Ok(nested)
    }

    fn inherited_nested_aliases(
        &mut self,
        schema: &SchemaIr,
        nested: &BTreeMap<&str, Vec<&str>>,
        c3_linearizations: Option<&BTreeMap<String, Vec<String>>>,
        meter: &mut SelectionMeter<'_>,
    ) -> Result<(), SelectionResourceError> {
        let mut classes = BTreeMap::<&str, &ClassIr>::new();
        for module in &schema.modules {
            collect_classes(module, &mut classes);
        }
        let mut plans = Vec::new();
        for (class_path, class) in &classes {
            let ancestors = resolve_ancestors(class, &classes, c3_linearizations, meter)?;
            plan_nested_aliases(class_path, &ancestors, nested, &classes, &mut plans, meter)?;
        }
        meter.charge(plans.len())?;
        for (origin, target, owner) in plans {
            meter.visit()?;
            self.aliases.push(AliasSpec {
                origin: Path::from_py(origin),
                target: Path::from_py(&target),
                owner: Path::from_py(owner),
                canonical_origin: Some(Path::from_py(origin)),
            });
        }
        Ok(())
    }

    pub(super) fn finish_metered(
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
        let aliases = mem::take(&mut self.aliases);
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

    pub(super) fn insert(&mut self, declaration: Declaration) {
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

    pub(super) fn ensure_module_metered(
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
                    declaration.add_edge(EdgeKind::Owner, owner);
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

    pub(super) fn scope_member(&mut self, scope: &Path, member: &Path) {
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

pub(in crate::selection) fn function_kind(kind: &FunctionKindIr) -> CallableKind {
    match kind {
        FunctionKindIr::Function => CallableKind::Function,
        FunctionKindIr::Closure => CallableKind::Closure,
        FunctionKindIr::Method { method_type } => method_kind(*method_type),
    }
}

fn method_kind(kind: MethodKindIr) -> CallableKind {
    match kind {
        MethodKindIr::Instance => CallableKind::Instance,
        MethodKindIr::Class => CallableKind::Class,
        MethodKindIr::Static => CallableKind::Static,
        MethodKindIr::Constructor => CallableKind::Constructor,
        MethodKindIr::Callable => CallableKind::Callable,
        MethodKindIr::Unknown => CallableKind::Unknown,
    }
}
