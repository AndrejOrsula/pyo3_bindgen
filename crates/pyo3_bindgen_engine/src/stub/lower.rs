use super::acquire::{self, AcquiredFile};
use super::{
    StubDiagnostic, StubDiagnostics, StubFailure, StubOverload, StubTargetProfile, syntax, types,
};
use crate::{FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, SchemaIr};
use std::collections::{BTreeMap, BTreeSet};

mod annotations;
mod bindings;
mod classes;
mod functions;
mod guards;
mod inheritance;
mod statements;
#[cfg(test)]
mod tests;

use bindings::{
    ImportContext, collect_imports, collect_module_aliases, collect_module_bindings,
    collect_module_definition_collisions, collect_module_import_bindings,
};
pub(super) use guards::selected_branch;
use inheritance::materialize_inherited_special_methods;
use std::mem;

pub(super) fn lower_all(
    files: &BTreeMap<String, AcquiredFile>,
    profile: &StubTargetProfile,
    max_alias_expansion_bytes: usize,
    diagnostics: &mut StubDiagnostics,
    overloads: &mut Vec<StubOverload>,
) -> Result<SchemaIr, StubFailure> {
    let mut modules = Vec::with_capacity(files.len());
    let mut alias_expansion = AliasExpansionBudget {
        remaining: max_alias_expansion_bytes,
        work_remaining: max_alias_expansion_bytes,
        exceeded: false,
    };
    let mut class_facts = BTreeMap::<String, ClassFacts>::new();
    for file in files.values() {
        modules.push(lower_file(
            file,
            profile,
            &mut alias_expansion,
            &mut class_facts,
            diagnostics,
            overloads,
        )?);
    }
    if alias_expansion.exceeded {
        return Err(StubFailure::Limit(
            "cumulative annotation alias expansion exceeded the combined source byte budget"
                .to_owned(),
        ));
    }
    modules.sort_by(|left, right| left.name.cmp(&right.name));
    let mut schema = SchemaIr { modules };
    materialize_inherited_special_methods(
        &mut schema,
        overloads,
        &class_facts,
        profile,
        max_alias_expansion_bytes,
        diagnostics,
    )?;
    retain_schema_valid_overloads(&schema, overloads, diagnostics);
    Ok(schema)
}

fn lower_file(
    file: &AcquiredFile,
    profile: &StubTargetProfile,
    alias_expansion: &mut AliasExpansionBudget,
    class_facts: &mut BTreeMap<String, ClassFacts>,
    diagnostics: &mut StubDiagnostics,
    overloads: &mut Vec<StubOverload>,
) -> Result<ModuleIr, StubFailure> {
    let mut module = types::empty_module(
        file.module.clone(),
        file.relative_path.ends_with("/__init__.pyi"),
    );
    let root = file.parsed.root();
    let mut context = ModuleContext {
        module: &mut module,
        module_name: &file.module,
        source: &file.parsed.source,
        path: &file.relative_path,
        profile,
        aliases: BTreeMap::new(),
        imports: BTreeMap::new(),
        module_aliases: BTreeSet::new(),
        shadowed_bindings: BTreeSet::new(),
        diagnostics,
        overloads,
        alias_expansion,
        top_overloads: BTreeMap::new(),
        class_facts,
        class_slots: BTreeMap::new(),
        function_slots: BTreeMap::new(),
    };
    let module_collisions = context.collect_bindings(root);
    context.module.docstring = context.docstring(root);
    let mut exported = None;
    context.lower_suite(root, &mut exported)?;
    context.finish_module_overloads(&module_collisions);
    context.finish_module_imports();
    if let Some(exports) = exported {
        context.module.prelude = exports;
    }
    Ok(module)
}

impl ModuleContext<'_> {
    fn collect_bindings<'tree>(
        &mut self,
        root: tree_sitter::Node<'tree>,
    ) -> BTreeMap<String, bindings::ModuleDefinitionCollision<'tree>> {
        collect_module_aliases(
            root,
            self.source,
            self.profile,
            &mut self.aliases,
            self.diagnostics,
            self.path,
        );
        collect_imports(
            root,
            self.source,
            ImportContext {
                module: self.module_name,
                package: self.path.ends_with("/__init__.pyi"),
                profile: self.profile,
            },
            &mut self.imports,
            &mut self.module_aliases,
            self.diagnostics,
            self.path,
        );
        let module_collisions =
            collect_module_definition_collisions(root, self.source, self.profile);
        self.diagnose_module_collisions(&module_collisions);
        self.shadowed_bindings
            .extend(collect_module_import_bindings(
                root,
                self.source,
                self.profile,
            ));
        self.remove_shadowed_bindings(root);
        self.remove_ambiguous_aliases();
        module_collisions
    }

    fn diagnose_module_collisions(
        &mut self,
        module_collisions: &BTreeMap<String, bindings::ModuleDefinitionCollision<'_>>,
    ) {
        for (name, collision) in module_collisions {
            let (line, column) = syntax::location(collision.node);
            self.diagnostics.push(StubDiagnostic::new(
                "ambiguous_definition",
                format!("module name '{name}' has multiple canonical definitions; all competing definitions were omitted"),
                Some(self.path.to_owned()),
                Some(line),
                Some(column),
            ));
            if collision.overload_noncallable {
                self.diagnostics.push(StubDiagnostic::new(
                    "overload_noncallable_collision",
                    format!("overload group '{}.{}' conflicts with a non-callable declaration or has no compatible callable owner; the group was omitted", self.module_name, name),
                    Some(self.path.to_owned()),
                    Some(line),
                    Some(column),
                ));
            }
        }
    }

    fn remove_shadowed_bindings(&mut self, root: tree_sitter::Node<'_>) {
        for (name, node) in collect_module_bindings(root, self.source, self.profile) {
            let removed_alias = self.aliases.remove(&name).is_some();
            let removed_import = self.imports.remove(&name).is_some();
            if removed_alias || removed_import {
                self.shadowed_bindings.insert(name.clone());
                let (line, column) = syntax::location(node);
                self.diagnostics.push(StubDiagnostic::new(
                    "ambiguous_alias",
                    format!("local declaration '{name}' shadows an imported or aliased type binding; the competing binding was omitted"),
                    Some(self.path.to_owned()),
                    Some(line),
                    Some(column),
                ));
                self.module_aliases.remove(&name);
            }
        }
    }

    fn remove_ambiguous_aliases(&mut self) {
        let shadowed = self
            .aliases
            .keys()
            .filter(|name| self.imports.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>();
        for name in shadowed {
            self.shadowed_bindings.insert(name.clone());
            self.diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("name '{name}' is bound as both a type alias and an import; neither binding was applied"),
                Some(self.path.to_owned()),
                None,
                None,
            ));
            self.aliases.remove(&name);
            self.imports.remove(&name);
            self.module_aliases.remove(&name);
        }
    }

    fn finish_module_overloads(
        &mut self,
        module_collisions: &BTreeMap<String, bindings::ModuleDefinitionCollision<'_>>,
    ) {
        let top_overloads = mem::take(&mut self.top_overloads);
        let overloaded_paths = top_overloads.keys().cloned().collect::<BTreeSet<_>>();
        self.finish_overloads(top_overloads);
        self.module
            .functions
            .retain(|function| !overloaded_paths.contains(&function.name));
        if !module_collisions.is_empty() {
            let collision_paths = module_collisions
                .keys()
                .map(|name| format!("{}.{}", self.module_name, name))
                .collect::<BTreeSet<_>>();
            self.module
                .functions
                .retain(|item| !collision_paths.contains(&item.name));
            self.module
                .classes
                .retain(|item| !collision_paths.contains(&item.name));
            self.module
                .properties
                .retain(|item| !collision_paths.contains(&item.name));
            self.overloads
                .retain(|item| !collision_paths.contains(item.path()));
        }
    }

    fn finish_module_imports(&mut self) {
        self.module.imports = self
            .imports
            .iter()
            .filter(|(alias, origin)| {
                origin.contains('.')
                    && !origin.starts_with("typing")
                    && !self.module_aliases.contains(*alias)
                    && *origin != &format!("{}.{}", self.module_name, alias)
            })
            .map(|(alias, origin)| ImportIr {
                origin: origin.clone(),
                target: format!("{}.{}", self.module_name, alias),
            })
            .collect();
    }
}

fn retain_schema_valid_overloads(
    schema: &SchemaIr,
    overloads: &mut Vec<StubOverload>,
    diagnostics: &mut StubDiagnostics,
) {
    let index = OverloadSchemaIndex::collect(schema);
    let rejected = overloads
        .iter()
        .filter(|group| index.rejects(group))
        .map(|group| group.path().to_owned())
        .collect::<BTreeSet<_>>();
    if rejected.is_empty() {
        return;
    }
    overloads.retain(|group| !rejected.contains(group.path()));
    for path in rejected {
        diagnostics.push(StubDiagnostic::new(
            "overload_noncallable_collision",
            format!("overload group '{path}' conflicts with a non-callable declaration or has no compatible callable owner; the group was omitted"),
            None,
            None,
            None,
        ));
    }
}

/// Schema identities used to validate overload ownership without changing traversal order.
#[derive(Default)]
struct OverloadSchemaIndex<'a> {
    modules: BTreeSet<&'a str>,
    classes: BTreeSet<&'a str>,
    noncallables: BTreeSet<String>,
}

impl<'a> OverloadSchemaIndex<'a> {
    fn collect(schema: &'a SchemaIr) -> Self {
        let mut index = Self::default();
        let mut pending = schema.modules.iter().collect::<Vec<_>>();
        while let Some(module) = pending.pop() {
            index.collect_module(module);
            pending.extend(module.submodules.iter());
        }
        index
    }

    fn collect_module(&mut self, module: &'a ModuleIr) {
        self.modules.insert(module.name.as_str());
        self.noncallables.insert(module.name.clone());
        for class in &module.classes {
            self.collect_class(class);
        }
        for property in &module.properties {
            self.noncallables.insert(property.name.clone());
        }
        self.noncallables
            .extend(module.enums.iter().map(|item| item.name.clone()));
        self.noncallables
            .extend(module.imports.iter().map(|item| item.target.clone()));
    }

    fn collect_class(&mut self, class: &'a crate::ClassIr) {
        self.classes.insert(class.name.as_str());
        self.noncallables.insert(class.name.clone());
        for property in &class.properties {
            self.noncallables
                .insert(format!("{}.{}", class.name, property.name));
        }
    }

    fn owner_kind_matches(&self, group: &StubOverload) -> bool {
        let owner = group.path().rsplit_once('.').map(|(owner, _)| owner);
        let is_module_owner = owner.is_some_and(|owner| self.modules.contains(owner));
        let is_class_owner = owner.is_some_and(|owner| self.classes.contains(owner));
        match (is_module_owner, is_class_owner, group.kind()) {
            (true, false, FunctionKindIr::Function | FunctionKindIr::Closure) => true,
            (false, true, FunctionKindIr::Method { method_type }) => {
                *method_type != MethodKindIr::Unknown
            }
            _ => false,
        }
    }

    fn rejects(&self, group: &StubOverload) -> bool {
        self.noncallables.contains(group.path()) || !self.owner_kind_matches(group)
    }
}

/// Places a declaration, keeping the first slot of a repeated name and replacing its value
/// with the later declaration. Returns whether an earlier declaration was replaced.
fn retain_later<T>(
    items: &mut Vec<T>,
    slots: &mut BTreeMap<String, usize>,
    name: String,
    item: T,
) -> bool {
    #[cfg(test)]
    tests::NAME_PROBES.with(|probes| probes.set(probes.get() + 1));
    if let Some(&index) = slots.get(&name) {
        items[index] = item;
        true
    } else {
        slots.insert(name, items.len());
        items.push(item);
        false
    }
}

struct ModuleContext<'a> {
    module: &'a mut ModuleIr,
    module_name: &'a str,
    source: &'a str,
    path: &'a str,
    profile: &'a StubTargetProfile,
    aliases: BTreeMap<String, String>,
    imports: BTreeMap<String, String>,
    module_aliases: BTreeSet<String>,
    shadowed_bindings: BTreeSet<String>,
    diagnostics: &'a mut StubDiagnostics,
    overloads: &'a mut Vec<StubOverload>,
    alias_expansion: &'a mut AliasExpansionBudget,
    top_overloads: BTreeMap<String, Vec<FunctionIr>>,
    class_facts: &'a mut BTreeMap<String, ClassFacts>,
    /// Slot of each name in `module.classes`, for [`retain_later`].
    class_slots: BTreeMap<String, usize>,
    /// Slot of each name in `module.functions`, for [`retain_later`].
    function_slots: BTreeMap<String, usize>,
}

#[derive(Default, Clone)]
struct ClassFacts {
    declared: BTreeSet<String>,
    opaque: bool,
    canonical_roots: BTreeSet<String>,
    canonical_imports: BTreeSet<String>,
}

struct PropertySetter {
    value_type: String,
    docstring: Option<String>,
}

struct AliasExpansionBudget {
    remaining: usize,
    work_remaining: usize,
    exceeded: bool,
}
