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
        let mut module = types::empty_module(
            file.module.clone(),
            file.relative_path.ends_with("/__init__.pyi"),
        );
        let root = file.parsed.root();
        let mut aliases = BTreeMap::<String, String>::new();
        let mut imports = BTreeMap::<String, String>::new();
        let mut module_aliases = BTreeSet::<String>::new();
        let mut shadowed_bindings = BTreeSet::<String>::new();
        let mut exported = None;
        collect_module_aliases(
            root,
            &file.parsed.source,
            profile,
            &mut aliases,
            diagnostics,
            &file.relative_path,
        );
        collect_imports(
            root,
            &file.parsed.source,
            ImportContext {
                module: &file.module,
                package: file.relative_path.ends_with("/__init__.pyi"),
                profile,
            },
            &mut imports,
            &mut module_aliases,
            diagnostics,
            &file.relative_path,
        );
        let module_collisions =
            collect_module_definition_collisions(root, &file.parsed.source, profile);
        for (name, collision) in &module_collisions {
            let (line, column) = syntax::location(collision.node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_definition",
                format!("module name '{name}' has multiple canonical definitions; all competing definitions were omitted"),
                Some(file.relative_path.clone()),
                Some(line),
                Some(column),
            ));
            if collision.overload_noncallable {
                diagnostics.push(StubDiagnostic::new(
                    "overload_noncallable_collision",
                    format!("overload group '{}.{}' conflicts with a non-callable declaration or has no compatible callable owner; the group was omitted", file.module, name),
                    Some(file.relative_path.clone()),
                    Some(line),
                    Some(column),
                ));
            }
        }
        shadowed_bindings.extend(collect_module_import_bindings(
            root,
            &file.parsed.source,
            profile,
        ));
        for (name, node) in collect_module_bindings(root, &file.parsed.source, profile) {
            let removed_alias = aliases.remove(&name).is_some();
            let removed_import = imports.remove(&name).is_some();
            if removed_alias || removed_import {
                shadowed_bindings.insert(name.clone());
                let (line, column) = syntax::location(node);
                diagnostics.push(StubDiagnostic::new(
                    "ambiguous_alias",
                    format!("local declaration '{name}' shadows an imported or aliased type binding; the competing binding was omitted"),
                    Some(file.relative_path.clone()),
                    Some(line),
                    Some(column),
                ));
                module_aliases.remove(&name);
            }
        }
        let shadowed = aliases
            .keys()
            .filter(|name| imports.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>();
        for name in shadowed {
            shadowed_bindings.insert(name.clone());
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("name '{name}' is bound as both a type alias and an import; neither binding was applied"),
                Some(file.relative_path.clone()),
                None,
                None,
            ));
            aliases.remove(&name);
            imports.remove(&name);
            module_aliases.remove(&name);
        }
        let mut context = ModuleContext {
            module: &mut module,
            module_name: &file.module,
            source: &file.parsed.source,
            path: &file.relative_path,
            profile,
            aliases,
            imports,
            module_aliases,
            shadowed_bindings,
            diagnostics,
            overloads,
            alias_expansion: &mut alias_expansion,
            top_overloads: BTreeMap::new(),
            class_facts: &mut class_facts,
            class_slots: BTreeMap::new(),
            function_slots: BTreeMap::new(),
        };
        context.module.docstring = context.docstring(root);
        context.lower_suite(root, None, &mut exported)?;
        let top_overloads = std::mem::take(&mut context.top_overloads);
        let overloaded_paths = top_overloads.keys().cloned().collect::<BTreeSet<_>>();
        context.finish_overloads(top_overloads);
        context
            .module
            .functions
            .retain(|function| !overloaded_paths.contains(&function.name));
        if !module_collisions.is_empty() {
            let collision_paths = module_collisions
                .keys()
                .map(|name| format!("{}.{}", file.module, name))
                .collect::<BTreeSet<_>>();
            context
                .module
                .functions
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .module
                .classes
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .module
                .properties
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .overloads
                .retain(|item| !collision_paths.contains(item.path()));
        }
        context.module.imports = context
            .imports
            .iter()
            .filter(|(alias, origin)| {
                origin.contains('.')
                    && !origin.starts_with("typing")
                    && !context.module_aliases.contains(*alias)
                    && *origin != &format!("{}.{}", file.module, alias)
            })
            .map(|(alias, origin)| ImportIr {
                origin: origin.clone(),
                target: format!("{}.{}", file.module, alias),
            })
            .collect();
        if let Some(exports) = exported {
            context.module.prelude = exports;
        }
        modules.push(module);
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

fn retain_schema_valid_overloads(
    schema: &SchemaIr,
    overloads: &mut Vec<StubOverload>,
    diagnostics: &mut StubDiagnostics,
) {
    let mut modules = BTreeSet::new();
    let mut classes = BTreeSet::new();
    let mut noncallables = BTreeSet::new();
    let mut callables = BTreeMap::new();
    let mut pending = schema.modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        modules.insert(module.name.as_str());
        noncallables.insert(module.name.clone());
        for class in &module.classes {
            classes.insert(class.name.as_str());
            noncallables.insert(class.name.clone());
            for property in &class.properties {
                noncallables.insert(format!("{}.{}", class.name, property.name));
            }
            for method in &class.methods {
                callables.insert(
                    format!("{}.{}", class.name, method.name),
                    method.kind.clone(),
                );
            }
        }
        for function in &module.functions {
            callables.insert(
                format!("{}.{}", module.name, function.name),
                function.kind.clone(),
            );
        }
        for property in &module.properties {
            noncallables.insert(property.name.clone());
        }
        noncallables.extend(module.enums.iter().map(|item| item.name.clone()));
        noncallables.extend(module.imports.iter().map(|item| item.target.clone()));
        pending.extend(module.submodules.iter());
    }
    let rejected = overloads
        .iter()
        .filter(|group| {
            let owner = group.path().rsplit_once('.').map(|(owner, _)| owner);
            let is_module_owner = owner.is_some_and(|owner| modules.contains(owner));
            let is_class_owner = owner.is_some_and(|owner| classes.contains(owner));
            let owner_kind_matches = match (is_module_owner, is_class_owner, group.kind()) {
                (true, false, FunctionKindIr::Function | FunctionKindIr::Closure) => true,
                (false, true, FunctionKindIr::Method { method_type }) => {
                    *method_type != MethodKindIr::Unknown
                }
                _ => false,
            };
            noncallables.contains(group.path())
                || !owner_kind_matches
                || callables
                    .get(group.path())
                    .is_some_and(|kind| kind != group.kind())
        })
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
