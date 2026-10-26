use super::acquire::AcquiredFile;
use super::{
    StubDiagnostic, StubDiagnostics, StubFailure, StubOverload, StubOverloadParameter,
    StubOverloadSignature, StubTargetProfile, attributes, syntax, types,
};
use crate::{
    ClassIr, FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, ParameterIr,
    ParameterKindIr, PropertyIr, SchemaIr,
};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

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

fn materialize_inherited_special_methods(
    schema: &mut SchemaIr,
    overloads: &mut Vec<StubOverload>,
    facts: &BTreeMap<String, ClassFacts>,
    profile: &StubTargetProfile,
    max_bytes: usize,
    diagnostics: &mut StubDiagnostics,
) -> Result<(), StubFailure> {
    let mut direct_bases = BTreeMap::new();
    let mut own_methods = BTreeMap::<String, BTreeMap<String, &FunctionIr>>::new();
    let mut class_modules = BTreeMap::<String, BTreeSet<String>>::new();
    let mut expansion = ExpansionBudget {
        remaining: max_bytes,
        work_remaining: max_bytes,
    };
    let mut graph_copy_bytes = 0usize;
    for module in &schema.modules {
        expansion.charge_work(1)?;
        expansion.charge_bytes(module.name.len().saturating_add(24))?;
        let local_type_names = class_modules.entry(module.name.clone()).or_default();
        for item in &module.enums {
            let name = item.name.rsplit('.').next().unwrap_or(&item.name);
            expansion.charge_work(1)?;
            expansion.charge_bytes(name.len().saturating_add(24))?;
            local_type_names.insert(name.to_owned());
        }
        for name in &module.type_vars {
            expansion.charge_work(1)?;
            expansion.charge_bytes(name.len().saturating_add(24))?;
            local_type_names.insert(name.clone());
        }
        for class in &module.classes {
            graph_copy_bytes = class
                .base_classes
                .iter()
                .try_fold(graph_copy_bytes, |total, base| {
                    total.checked_add(base.len().saturating_add(24))
                })
                .ok_or_else(|| {
                    StubFailure::Limit(
                        "inherited class hierarchy exceeded its configured bound".to_owned(),
                    )
                })?;
            if graph_copy_bytes > max_bytes {
                return Err(StubFailure::Limit(
                    "inherited class hierarchy exceeded its configured bound".to_owned(),
                ));
            }
            expansion.charge_work(1)?;
            expansion.charge_bytes(class.name.len().saturating_add(24))?;
            for base in &class.base_classes {
                expansion.charge_work(1)?;
                expansion.charge_bytes(base.len().saturating_add(24))?;
            }
            direct_bases.insert(class.name.clone(), class.base_classes.clone());
            let short_name = class.name.rsplit('.').next().unwrap_or(&class.name);
            expansion.charge_bytes(short_name.len().saturating_add(24))?;
            local_type_names.insert(short_name.to_owned());
            let mut members = BTreeMap::new();
            for method in &class.methods {
                expansion.charge_work(1)?;
                let Some(name) = method
                    .name
                    .strip_prefix(&class.name)
                    .and_then(|name| name.strip_prefix('.'))
                    .filter(|name| !name.contains('.'))
                else {
                    continue;
                };
                expansion.charge_bytes(name.len().saturating_add(24))?;
                members.insert(name.to_owned(), method);
            }
            expansion.charge_bytes(class.name.len().saturating_add(24))?;
            own_methods.insert(class.name.clone(), members);
        }
    }
    let mros = match crate::hierarchy::c3_linearizations(
        &direct_bases,
        Some(crate::hierarchy::C3Limits {
            max_work: max_bytes,
            max_retained_bytes: max_bytes,
        }),
    ) {
        Ok(mros) => mros,
        Err(
            error @ (crate::hierarchy::C3Error::WorkLimitExceeded { .. }
            | crate::hierarchy::C3Error::RetainedBytesLimitExceeded { .. }),
        ) => {
            return Err(StubFailure::Limit(format!(
                "inherited class hierarchy exceeded its configured bound: {error:?}"
            )));
        }
        Err(error) => {
            diagnostics.push(StubDiagnostic::new(
                "inheritance_resolution",
                format!("inherited callable expansion was omitted because the class graph is not resolvable: {error:?}"),
                None,
                None,
                None,
            ));
            drop(own_methods);
            for module in &mut schema.modules {
                for class in &mut module.classes {
                    class.base_classes.clear();
                }
            }
            return Ok(());
        }
    };
    for _ in overloads.iter() {
        expansion.charge_work(1)?;
        expansion.charge_bytes(24)?;
    }
    let own_overloads = overloads
        .iter()
        .map(|group| (group.path.as_str(), group))
        .collect::<BTreeMap<_, _>>();
    let mut additions = BTreeMap::<String, Vec<FunctionIr>>::new();
    let mut overload_additions = Vec::new();
    for (child, mro) in &mros {
        expansion.charge_work(1)?;
        let child_facts = facts.get(child);
        if child_facts.is_some_and(|facts| facts.opaque) {
            continue;
        }
        let mut decided = BTreeSet::new();
        if let Some(child_facts) = child_facts {
            for member in &child_facts.declared {
                expansion.charge_work(1)?;
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.clone());
            }
        }
        let inherited_ancestors = mro.iter().skip(1);
        for ancestor in inherited_ancestors {
            expansion.charge_work(1)?;
            let ancestor_facts = facts.get(ancestor);
            if ancestor_facts.is_some_and(|facts| facts.opaque) {
                break;
            }
            let ancestor_module = ancestor.rsplit_once('.').map_or("", |(module, _)| module);
            let empty_types = BTreeSet::new();
            let local_types = class_modules.get(ancestor_module).unwrap_or(&empty_types);
            let empty_roots = BTreeSet::new();
            let canonical_roots =
                ancestor_facts.map_or(&empty_roots, |facts| &facts.canonical_roots);
            let empty_imports = BTreeSet::new();
            let canonical_imports =
                ancestor_facts.map_or(&empty_imports, |facts| &facts.canonical_imports);
            let annotation_scope = InheritedAnnotationScope {
                declaring_module: ancestor_module,
                local_types,
                canonical_roots,
                canonical_imports,
                profile,
            };
            let ancestor_methods = own_methods.get(ancestor).into_iter().flatten();
            for (member, function) in ancestor_methods {
                expansion.charge_work(1)?;
                if decided.contains(member) {
                    continue;
                }
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.clone());
                if !is_inheritable_method(&function.kind) {
                    continue;
                }
                expansion
                    .charge_bytes(child.len().saturating_add(member.len()).saturating_add(1))?;
                let child_path = format!("{child}.{member}");
                match qualify_inherited_function(
                    function,
                    &child_path,
                    &annotation_scope,
                    &mut expansion,
                )? {
                    Some(copied) => {
                        expansion.charge_bytes(24)?;
                        if let Some(existing) = additions.get_mut(child) {
                            existing.push(copied);
                        } else {
                            expansion.charge_bytes(child.len().saturating_add(24))?;
                            additions.insert(child.clone(), vec![copied]);
                        }
                    }
                    None => diagnostics.push(StubDiagnostic::new(
                        "inherited_annotation_unsupported",
                        format!("inherited callable '{child_path}' has annotation metadata whose scope cannot be preserved"),
                        None,
                        None,
                        None,
                    )),
                }
            }
            for (path, group) in &own_overloads {
                expansion.charge_work(1)?;
                let Some(member) = path
                    .strip_prefix(ancestor)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                else {
                    continue;
                };
                if member.contains('.')
                    || decided.contains(member)
                    || !is_inheritable_method(&group.kind)
                {
                    continue;
                }
                expansion.charge_bytes(member.len().saturating_add(24))?;
                decided.insert(member.to_owned());
                expansion
                    .charge_bytes(child.len().saturating_add(member.len()).saturating_add(1))?;
                let child_path = format!("{child}.{member}");
                if let Some(copied) = qualify_inherited_overload(
                    group,
                    &child_path,
                    &annotation_scope,
                    &mut expansion,
                )? {
                    expansion.charge_bytes(24)?;
                    overload_additions.push(copied);
                } else {
                    diagnostics.push(StubDiagnostic::new(
                        "inherited_annotation_unsupported",
                        format!("inherited callable '{child_path}' has annotation metadata whose scope cannot be preserved"),
                        None,
                        None,
                        None,
                    ));
                }
            }
            if let Some(ancestor_facts) = ancestor_facts {
                for member in &ancestor_facts.declared {
                    expansion.charge_work(1)?;
                    if !decided.contains(member) {
                        expansion.charge_bytes(member.len().saturating_add(24))?;
                        decided.insert(member.clone());
                    }
                }
            }
        }
    }
    for module in &mut schema.modules {
        for class in &mut module.classes {
            if let Some(mut copied) = additions.remove(&class.name) {
                class.methods.append(&mut copied);
                class
                    .methods
                    .sort_by(|left, right| left.name.cmp(&right.name));
            }
        }
    }
    overloads.extend(overload_additions);
    Ok(())
}

fn is_inheritable_method(kind: &FunctionKindIr) -> bool {
    matches!(
        kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor | MethodKindIr::Static | MethodKindIr::Class
        }
    )
}

struct ExpansionBudget {
    remaining: usize,
    work_remaining: usize,
}

struct InheritedAnnotationScope<'a> {
    declaring_module: &'a str,
    local_types: &'a BTreeSet<String>,
    canonical_roots: &'a BTreeSet<String>,
    canonical_imports: &'a BTreeSet<String>,
    profile: &'a StubTargetProfile,
}

impl ExpansionBudget {
    fn charge_work(&mut self, amount: usize) -> Result<(), StubFailure> {
        self.work_remaining = self.work_remaining.checked_sub(amount).ok_or_else(|| {
            StubFailure::Limit(
                "inherited callable expansion work exceeded its configured byte budget".to_owned(),
            )
        })?;
        Ok(())
    }

    fn charge_bytes(&mut self, amount: usize) -> Result<(), StubFailure> {
        self.remaining = self.remaining.checked_sub(amount).ok_or_else(|| {
            StubFailure::Limit(
                "inherited callable expansion exceeded its configured byte budget".to_owned(),
            )
        })?;
        Ok(())
    }
}

fn qualify_inherited_function(
    function: &FunctionIr,
    path: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<Option<FunctionIr>, StubFailure> {
    if !function.return_type.is_ascii()
        || has_unsupported_annotation_metadata(&function.return_type)
    {
        return Ok(None);
    }
    budget.charge_bytes(
        function
            .name
            .len()
            .saturating_add(24)
            .saturating_add(path.len())
            .saturating_add(function.return_type.len())
            .saturating_add(function.docstring.as_ref().map_or(0, String::len))
            .saturating_add(function.params.len().saturating_mul(24))
            .saturating_add(function.params.iter().fold(0usize, |total, parameter| {
                total
                    .saturating_add(parameter.name.len())
                    .saturating_add(parameter.annotation.len())
            })),
    )?;
    let mut copied = function.clone();
    path.clone_into(&mut copied.name);
    for parameter in &mut copied.params {
        if !parameter.annotation.is_ascii()
            || has_unsupported_annotation_metadata(&parameter.annotation)
        {
            return Ok(None);
        }
        parameter.annotation = qualify_inherited_annotation(&parameter.annotation, scope, budget)?;
    }
    copied.return_type = qualify_inherited_annotation(&copied.return_type, scope, budget)?;
    Ok(Some(copied))
}

fn qualify_inherited_overload(
    group: &StubOverload,
    path: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<Option<StubOverload>, StubFailure> {
    let copied_bytes = group
        .path
        .len()
        .saturating_add(24)
        .saturating_add(path.len())
        .saturating_add(group.signatures.len().saturating_mul(24))
        .saturating_add(group.signatures.iter().fold(0usize, |total, signature| {
            total
                .saturating_add(signature.return_type.len())
                .saturating_add(signature.parameters.len().saturating_mul(24))
                .saturating_add(signature.parameters.iter().fold(
                    0usize,
                    |parameter_total, parameter| {
                        parameter_total
                            .saturating_add(parameter.name.len())
                            .saturating_add(parameter.annotation.len())
                    },
                ))
        }));
    budget.charge_bytes(copied_bytes)?;
    let mut copied = group.clone();
    path.clone_into(&mut copied.path);
    for signature in &mut copied.signatures {
        if !signature.return_type.is_ascii()
            || has_unsupported_annotation_metadata(&signature.return_type)
        {
            return Ok(None);
        }
        signature.return_type =
            qualify_inherited_annotation(&signature.return_type, scope, budget)?;
        for parameter in &mut signature.parameters {
            if !parameter.annotation.is_ascii()
                || has_unsupported_annotation_metadata(&parameter.annotation)
            {
                return Ok(None);
            }
            parameter.annotation =
                qualify_inherited_annotation(&parameter.annotation, scope, budget)?;
        }
    }
    Ok(Some(copied))
}

fn has_unsupported_annotation_metadata(annotation: &str) -> bool {
    ["Literal", "Annotated"].iter().any(|name| {
        annotation.match_indices(name).any(|(start, _)| {
            let before = annotation[..start].chars().next_back();
            let end = start + name.len();
            let after = annotation[end..].chars().next();
            !before.is_some_and(is_identifier_continue)
                && !after.is_some_and(is_identifier_continue)
                && annotation[end..].trim_start().starts_with('[')
        })
    })
}

fn qualify_inherited_annotation(
    annotation: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
) -> Result<String, StubFailure> {
    qualify_inherited_annotation_depth(annotation, scope, budget, 0)
}

fn qualify_inherited_annotation_depth(
    annotation: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &mut ExpansionBudget,
    depth: usize,
) -> Result<String, StubFailure> {
    if depth > 64 {
        return Err(StubFailure::Limit(
            "inherited annotation qualification exceeded its nesting bound".to_owned(),
        ));
    }
    let mut output = String::new();
    let mut previous_non_whitespace = None;
    let mut index = 0;
    while index < annotation.len() {
        budget.charge_work(1)?;
        let character = annotation[index..]
            .chars()
            .next()
            .expect("index stays on a character boundary");
        if character == '\'' || character == '"' {
            let mut cursor = index + character.len_utf8();
            let mut escaped = false;
            let mut close = None;
            while cursor < annotation.len() {
                budget.charge_work(1)?;
                let inner = annotation[cursor..]
                    .chars()
                    .next()
                    .expect("cursor stays on a character boundary");
                if inner == character && !escaped {
                    close = Some(cursor);
                    break;
                }
                escaped = inner == '\\' && !escaped;
                if inner != '\\' {
                    escaped = false;
                }
                cursor += inner.len_utf8();
            }
            let quote_end = close.unwrap_or(annotation.len());
            let interior = &annotation[index + character.len_utf8()..quote_end];
            append_annotation_char(&mut output, character, budget)?;
            previous_non_whitespace = Some(character);
            if interior.contains('\\') {
                append_annotation_text(&mut output, interior, budget)?;
                previous_non_whitespace = interior
                    .chars()
                    .rev()
                    .find(|character| !character.is_whitespace())
                    .or(previous_non_whitespace);
            } else {
                let qualified =
                    qualify_inherited_annotation_depth(interior, scope, budget, depth + 1)?;
                previous_non_whitespace = qualified
                    .chars()
                    .rev()
                    .find(|character| !character.is_whitespace())
                    .or(previous_non_whitespace);
                append_annotation_text(&mut output, &qualified, budget)?;
            }
            if let Some(close) = close {
                append_annotation_char(&mut output, character, budget)?;
                previous_non_whitespace = Some(character);
                index = close + character.len_utf8();
            } else {
                index = annotation.len();
            }
            continue;
        }
        if character == '_' || character.is_ascii_alphabetic() {
            let mut imported_match = None;
            for imported in scope.canonical_imports {
                budget.charge_work(imported.len().saturating_add(1))?;
                if imported.len() <= imported_match.map_or(0, |current: &String| current.len())
                    || !annotation[index..].starts_with(imported)
                {
                    continue;
                }
                let next = annotation[index + imported.len()..].chars().next();
                if next.is_none_or(|next| !is_identifier_continue(next)) {
                    imported_match = Some(imported);
                }
            }
            if let Some(imported) = imported_match {
                append_annotation_text(&mut output, imported, budget)?;
                previous_non_whitespace = imported.chars().next_back().or(previous_non_whitespace);
                index += imported.len();
                continue;
            }
            let mut end = index + character.len_utf8();
            while end < annotation.len() {
                let next = annotation[end..]
                    .chars()
                    .next()
                    .expect("end stays on a character boundary");
                if next != '_' && !next.is_ascii_alphanumeric() {
                    break;
                }
                budget.charge_work(1)?;
                end += next.len_utf8();
            }
            let token = &annotation[index..end];
            let mut after_token = end;
            while after_token < annotation.len() {
                let next = annotation[after_token..]
                    .chars()
                    .next()
                    .expect("after-token index stays on a character boundary");
                if !next.is_whitespace() {
                    break;
                }
                budget.charge_work(1)?;
                after_token += next.len_utf8();
            }
            let next_non_whitespace = annotation[after_token..].chars().next();
            if previous_non_whitespace == Some('.') {
                append_annotation_text(&mut output, token, budget)?;
            } else if next_non_whitespace == Some('.') {
                if scope.local_types.contains(token) {
                    append_qualified_name(&mut output, scope.declaring_module, token, budget)?;
                } else if scope.canonical_roots.contains(token)
                    || matches!(token, "builtins" | "typing" | "typing_extensions")
                {
                    append_annotation_text(&mut output, token, budget)?;
                } else {
                    append_qualified_name(&mut output, scope.declaring_module, token, budget)?;
                }
            } else {
                append_inherited_type_name(&mut output, token, scope, budget)?;
            }
            previous_non_whitespace = token.chars().next_back().or(previous_non_whitespace);
            index = end;
            continue;
        }
        append_annotation_char(&mut output, character, budget)?;
        if !character.is_whitespace() {
            previous_non_whitespace = Some(character);
        }
        index += character.len_utf8();
    }
    budget.charge_bytes(output.len())?;
    Ok(output)
}

fn append_annotation_text(
    output: &mut String,
    text: &str,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    let new_len = output.len().checked_add(text.len()).ok_or_else(|| {
        StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        )
    })?;
    if new_len > budget.remaining {
        return Err(StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        ));
    }
    output.try_reserve_exact(text.len()).map_err(|_| {
        StubFailure::Limit(
            "inherited annotation qualification exceeded its configured byte budget".to_owned(),
        )
    })?;
    output.push_str(text);
    Ok(())
}

fn append_annotation_char(
    output: &mut String,
    character: char,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    let mut encoded = [0u8; 4];
    append_annotation_text(output, character.encode_utf8(&mut encoded), budget)
}

fn append_qualified_name(
    output: &mut String,
    declaring_module: &str,
    name: &str,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    append_annotation_text(output, declaring_module, budget)?;
    append_annotation_text(output, ".", budget)?;
    append_annotation_text(output, name, budget)
}

fn append_inherited_type_name(
    output: &mut String,
    name: &str,
    scope: &InheritedAnnotationScope<'_>,
    budget: &ExpansionBudget,
) -> Result<(), StubFailure> {
    if matches!(name, "None" | "True" | "False" | "self" | "cls" | "...") {
        return append_annotation_text(output, name, budget);
    }
    if scope.local_types.contains(name) {
        return append_qualified_name(output, scope.declaring_module, name, budget);
    }
    if is_builtin_annotation_type(name, scope.profile) {
        append_qualified_name(output, "builtins", name, budget)
    } else if matches!(
        name,
        "AbstractSet"
            | "Any"
            | "AsyncIterable"
            | "AsyncIterator"
            | "Awaitable"
            | "Callable"
            | "ClassVar"
            | "Collection"
            | "Concatenate"
            | "Dict"
            | "FrozenSet"
            | "Final"
            | "Generator"
            | "Generic"
            | "Iterable"
            | "Iterator"
            | "Literal"
            | "List"
            | "Mapping"
            | "Never"
            | "NoReturn"
            | "NotRequired"
            | "Optional"
            | "Protocol"
            | "Required"
            | "Sequence"
            | "Self"
            | "Set"
            | "Type"
            | "Tuple"
            | "TypeGuard"
            | "TypeIs"
            | "TypedDict"
            | "TypeVar"
            | "Union"
    ) {
        append_qualified_name(output, "typing", name, budget)
    } else {
        append_qualified_name(output, scope.declaring_module, name, budget)
    }
}

fn is_builtin_annotation_type(name: &str, profile: &StubTargetProfile) -> bool {
    if matches!(
        name,
        "ArithmeticError"
            | "AssertionError"
            | "AttributeError"
            | "BaseException"
            | "BufferError"
            | "BytesWarning"
            | "DeprecationWarning"
            | "EnvironmentError"
            | "EOFError"
            | "Exception"
            | "FloatingPointError"
            | "FutureWarning"
            | "GeneratorExit"
            | "ImportError"
            | "ImportWarning"
            | "IOError"
            | "IndentationError"
            | "IndexError"
            | "KeyError"
            | "KeyboardInterrupt"
            | "LookupError"
            | "MemoryError"
            | "NameError"
            | "NotImplementedError"
            | "OSError"
            | "OverflowError"
            | "PendingDeprecationWarning"
            | "ReferenceError"
            | "RuntimeError"
            | "RuntimeWarning"
            | "StopIteration"
            | "SyntaxError"
            | "SyntaxWarning"
            | "SystemError"
            | "SystemExit"
            | "TabError"
            | "TypeError"
            | "UnboundLocalError"
            | "UnicodeDecodeError"
            | "UnicodeEncodeError"
            | "UnicodeError"
            | "UnicodeTranslateError"
            | "UnicodeWarning"
            | "UserWarning"
            | "ValueError"
            | "Warning"
            | "ZeroDivisionError"
            | "bool"
            | "bytearray"
            | "bytes"
            | "classmethod"
            | "complex"
            | "dict"
            | "enumerate"
            | "filter"
            | "float"
            | "frozenset"
            | "int"
            | "list"
            | "map"
            | "memoryview"
            | "object"
            | "property"
            | "range"
            | "reversed"
            | "set"
            | "slice"
            | "staticmethod"
            | "str"
            | "super"
            | "tuple"
            | "type"
            | "zip"
    ) {
        return true;
    }
    (python_profile_at_least(profile, 3, 3)
        && matches!(
            name,
            "BlockingIOError"
                | "BrokenPipeError"
                | "ChildProcessError"
                | "ConnectionAbortedError"
                | "ConnectionError"
                | "ConnectionRefusedError"
                | "ConnectionResetError"
                | "FileExistsError"
                | "FileNotFoundError"
                | "InterruptedError"
                | "IsADirectoryError"
                | "NotADirectoryError"
                | "PermissionError"
                | "ProcessLookupError"
                | "TimeoutError"
        ))
        || (python_profile_at_least(profile, 3, 2) && name == "ResourceWarning")
        || (python_profile_at_least(profile, 3, 5)
            && matches!(name, "RecursionError" | "StopAsyncIteration"))
        || (python_profile_at_least(profile, 3, 6) && name == "ModuleNotFoundError")
        || (python_profile_at_least(profile, 3, 10) && name == "EncodingWarning")
        || (python_profile_at_least(profile, 3, 11)
            && matches!(name, "BaseExceptionGroup" | "ExceptionGroup"))
        || (python_profile_at_least(profile, 3, 13) && name == "PythonFinalizationError")
        || (profile.platform() == "win32" && name == "WindowsError")
}

fn python_profile_at_least(profile: &StubTargetProfile, major: u8, minor: u8) -> bool {
    (profile.python_major(), profile.python_minor()) >= (major, minor)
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

impl ModuleContext<'_> {
    fn lower_suite(
        &mut self,
        suite: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) -> Result<(), StubFailure> {
        for statement in syntax::named_children(suite) {
            match statement.kind() {
                "block" | "module" => self.lower_suite(statement, owner, exports)?,
                "if_statement" => self.lower_if(statement, owner, exports)?,
                "decorated_definition" | "class_definition" | "function_definition" => {
                    let (_, unsupported) = self.parse_decorators(statement);
                    if unsupported {
                        self.unsupported(
                            statement,
                            "unsupported_decorator",
                            "unsupported decorator semantics are omitted",
                        );
                        continue;
                    }
                    self.lower_declaration(statement, owner);
                }
                "import_from_statement"
                | "import_statement"
                | "future_import_statement"
                | "pass_statement"
                | "comment" => {}
                "expression_statement" => {
                    if syntax::text(statement, self.source).trim() != "..." {
                        self.lower_assignment(statement, owner, exports);
                    }
                }
                "type_alias_statement" => self.lower_type_alias(statement),
                _ => self.unsupported(
                    statement,
                    "unsupported_statement",
                    "unsupported statement is omitted",
                ),
            }
        }
        Ok(())
    }

    fn lower_if(
        &mut self,
        statement: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) -> Result<(), StubFailure> {
        let Some(condition) = syntax::field(statement, "condition") else {
            self.unsupported(
                statement,
                "unknown_condition",
                "conditional guard is not understood",
            );
            return Ok(());
        };
        match evaluate_guard(condition, self.source, self.profile) {
            Some(_) => {
                if let Some(body) = selected_branch(statement, self.source, self.profile) {
                    self.lower_suite(body, owner, exports)?;
                } else if let Some(condition) = syntax::named_children(statement)
                    .iter()
                    .filter(|node| node.kind() == "elif_clause")
                    .filter_map(|node| syntax::field(*node, "condition"))
                    .find(|condition| evaluate_guard(*condition, self.source, self.profile).is_none())
                {
                    self.unsupported(
                        condition,
                        "unknown_condition",
                        "elif guard is outside the supported static target expressions; no branch was selected",
                    );
                }
            }
            None => self.unsupported(
                condition,
                "unknown_condition",
                "conditional guard is outside the supported static target expressions; no branch was selected",
            ),
        }
        Ok(())
    }

    fn lower_declaration(&mut self, wrapper: Node<'_>, owner: Option<&str>) {
        let Some(declaration) = syntax::declaration(wrapper) else {
            self.unsupported(
                wrapper,
                "unsupported_declaration",
                "declaration node is missing",
            );
            return;
        };
        match declaration.kind() {
            "class_definition" if owner.is_none() => {
                self.lower_class(wrapper, declaration);
            }
            "class_definition" => {
                self.unsupported(
                    wrapper,
                    "nested_class",
                    "nested classes are not represented",
                );
            }
            "function_definition" => {
                self.lower_function(wrapper, declaration, owner);
            }
            _ => {
                self.unsupported(
                    wrapper,
                    "unsupported_declaration",
                    "unsupported declaration is omitted",
                );
            }
        }
    }

    fn lower_class(&mut self, wrapper: Node<'_>, declaration: Node<'_>) {
        let Some(name_node) = syntax::field(declaration, "name") else {
            self.unsupported(declaration, "invalid_class", "class name is missing");
            return;
        };
        let name = syntax::text(name_node, self.source).to_owned();
        if syntax::field(declaration, "type_parameters").is_some() {
            self.unsupported(
                declaration,
                "unsupported_type_parameters",
                "generic class type parameters are not represented",
            );
        }
        let path = format!("{}.{}", self.module_name, name);
        let mut bases = Vec::new();
        let mut unsupported_header = false;
        if let Some(superclasses) = syntax::field(declaration, "superclasses") {
            for base in syntax::named_children(superclasses) {
                if base.kind() == "keyword_argument" {
                    self.unsupported(
                        base,
                        "unsupported_class_header",
                        "class header arguments are not represented",
                    );
                    unsupported_header = true;
                    continue;
                }
                if !is_nominal_base(base) {
                    self.unsupported(
                        base,
                        "unsupported_class_base",
                        "class bases must be nominal names or dotted nominal paths",
                    );
                    unsupported_header = true;
                    continue;
                }
                let spelling = canonical_name(syntax::text(base, self.source), &self.imports);
                if is_supported_base(&spelling) {
                    continue;
                }
                bases.push(self.resolve_local_name(&spelling, None));
            }
        }
        if unsupported_header {
            bases.clear();
        }
        let docstring = syntax::field(declaration, "body").and_then(|body| self.docstring(body));
        let mut class_ir = ClassIr {
            name: path.clone(),
            base_classes: bases,
            docstring,
            methods: Vec::new(),
            properties: Vec::new(),
        };
        let body = syntax::field(declaration, "body");
        let mut properties = BTreeMap::<String, PropertyIr>::new();
        let mut methods = Vec::<FunctionIr>::new();
        let mut method_slots = BTreeMap::<String, usize>::new();
        let mut overload_groups = BTreeMap::<String, Vec<FunctionIr>>::new();
        let mut noncallable_members = BTreeSet::<String>::new();
        let mut declared_members = BTreeSet::<String>::new();
        let mut opaque_members = false;
        let mut scoped_aliases = BTreeMap::<String, Option<String>>::new();
        if let Some(body) = body {
            for item in syntax::named_children(body) {
                match item.kind() {
                    "decorated_definition" | "function_definition" => {
                        let function = syntax::declaration(item).unwrap_or(item);
                        if let Some(member_name) = syntax::field(function, "name") {
                            declared_members
                                .insert(syntax::text(member_name, self.source).to_owned());
                        }
                        let (decorators, unsupported) = self.parse_decorators(item);
                        if unsupported {
                            self.unsupported(
                                item,
                                "unsupported_decorator",
                                "unsupported decorator semantics are omitted",
                            );
                            continue;
                        }
                        if function.kind() != "function_definition" {
                            self.unsupported(
                                item,
                                "unsupported_declaration",
                                "class member declaration is unsupported",
                            );
                            continue;
                        }
                        if decorators.overload {
                            if let Some(ir) = self.parse_function(
                                function,
                                Some(&path),
                                decorators.method_kind(function, self.source),
                            ) {
                                overload_groups.entry(ir.name.clone()).or_default().push(ir);
                            }
                            continue;
                        }
                        if decorators.property {
                            if let Some(property) =
                                self.property_from_function(function, &path, true)
                            {
                                properties.insert(property.name.clone(), property);
                            }
                            continue;
                        }
                        if let Some(property_name) = decorators.setter.as_deref() {
                            declared_members.insert(property_name.to_owned());
                            if let Some(setter) = self.setter_from_function(function, &path) {
                                if let Some(property) = properties.get_mut(property_name) {
                                    property.readonly = false;
                                    property.setter_type = Some(setter.value_type);
                                    property.setter_docstring = setter.docstring;
                                } else {
                                    self.unsupported(
                                        item,
                                        "orphan_property_setter",
                                        "property setter has no supported getter",
                                    );
                                }
                            }
                            continue;
                        }
                        if let Some(method) = self.parse_function(
                            function,
                            Some(&path),
                            decorators.method_kind(function, self.source),
                        ) {
                            if retain_later(
                                &mut methods,
                                &mut method_slots,
                                method.name.clone(),
                                method,
                            ) {
                                self.unsupported(
                                    item,
                                    "duplicate_declaration",
                                    "duplicate method declaration is not marked as an overload; the later declaration was retained",
                                );
                            }
                        }
                    }
                    "expression_statement" => {
                        if syntax::text(item, self.source).trim() == "..." {
                            continue;
                        }
                        let assignment = syntax::named_children(item)
                            .into_iter()
                            .find(|node| node.kind() == "assignment");
                        if let Some(name) = assignment
                            .and_then(|assignment| syntax::field(assignment, "left"))
                            .filter(|name| name.kind() == "identifier")
                        {
                            let name = syntax::text(name, self.source).to_owned();
                            noncallable_members.insert(name.clone());
                            declared_members.insert(name);
                        }
                        let is_type_alias = syntax::named_children(item)
                            .into_iter()
                            .find(|node| node.kind() == "assignment")
                            .and_then(|assignment| syntax::field(assignment, "type"))
                            .is_some_and(|annotation| {
                                syntax::text(annotation, self.source).contains("TypeAlias")
                            });
                        if is_type_alias {
                            if let Some(assignment) = syntax::named_children(item)
                                .into_iter()
                                .find(|node| node.kind() == "assignment")
                            {
                                if let Some(name) = syntax::field(assignment, "left")
                                    .filter(|name| name.kind() == "identifier")
                                {
                                    let name = syntax::text(name, self.source).to_owned();
                                    noncallable_members.insert(name.clone());
                                    declared_members.insert(name.clone());
                                    if let std::collections::btree_map::Entry::Vacant(entry) =
                                        scoped_aliases.entry(name.clone())
                                    {
                                        let previous =
                                            self.aliases.insert(name.clone(), "Any".to_owned());
                                        entry.insert(previous);
                                    }
                                }
                            }
                            self.unsupported(
                                item,
                                "unsupported_type_alias_scope",
                                "class-scoped TypeAlias declarations are not represented",
                            );
                        } else if let Some(property) = self.property_from_assignment(item) {
                            properties.insert(property.name.clone(), property);
                        } else {
                            let annotated = syntax::named_children(item)
                                .into_iter()
                                .find(|node| node.kind() == "assignment")
                                .is_some_and(|assignment| {
                                    syntax::field(assignment, "type").is_some()
                                });
                            if !annotated {
                                self.unsupported(
                                    item,
                                    "unsupported_class_member",
                                    "class-level assignment without an annotation is omitted",
                                );
                            }
                        }
                    }
                    "pass_statement" => {}
                    "import_from_statement" | "import_statement" => {
                        let names = imported_binding_names(item, self.source);
                        declared_members.extend(names.iter().cloned());
                        noncallable_members.extend(names);
                        self.unsupported(
                            item,
                            "unsupported_class_member",
                            "class-scoped imports are not represented",
                        );
                    }
                    "type_alias_statement" => {
                        if let Some(name) = syntax::named_children(item).first() {
                            let name = syntax::text(*name, self.source).to_owned();
                            declared_members.insert(name.clone());
                            noncallable_members.insert(name);
                        }
                        self.unsupported(
                            item,
                            "unsupported_type_alias_scope",
                            "class-scoped type alias declarations are not represented",
                        );
                    }
                    "if_statement" => {
                        opaque_members = true;
                        self.unsupported(
                            item,
                            "conditional_class_member",
                            "conditional class members are not represented",
                        );
                    }
                    "class_definition" => {
                        if let Some(name) = syntax::field(item, "name") {
                            let name = syntax::text(name, self.source).to_owned();
                            declared_members.insert(name.clone());
                            noncallable_members.insert(name);
                        }
                        self.unsupported(
                            item,
                            "nested_class",
                            "nested classes are not represented",
                        );
                    }
                    _ => {
                        opaque_members = true;
                        self.unsupported(
                            item,
                            "unsupported_class_member",
                            "unsupported class member is omitted",
                        );
                    }
                }
            }
        }
        let class_prefix = format!("{path}.");
        let colliding_groups = overload_groups
            .keys()
            .filter_map(|group_path| {
                let member = group_path.strip_prefix(&class_prefix)?;
                (noncallable_members.contains(member) || properties.contains_key(member))
                    .then(|| group_path.clone())
            })
            .collect::<Vec<_>>();
        for group_path in colliding_groups {
            overload_groups.remove(&group_path);
            self.diagnostics.push(StubDiagnostic::new(
                "overload_noncallable_collision",
                "class overload group conflicts with a property, attribute, import, or type alias; the group was omitted",
                Some(self.path.to_owned()),
                None,
                None,
            ));
        }
        let method_names = methods
            .iter()
            .map(|method| method.name.as_str())
            .collect::<BTreeSet<_>>();
        let colliding_members = properties
            .keys()
            .filter(|member| {
                let member_path = format!("{path}.{member}");
                method_names.contains(member_path.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        let colliding_paths = colliding_members
            .iter()
            .map(|member| format!("{path}.{member}"))
            .collect::<BTreeSet<_>>();
        methods.retain(|method| !colliding_paths.contains(&method.name));
        for member in colliding_members {
            properties.remove(&member);
            self.unsupported(
                wrapper,
                "class_member_collision",
                "method and property declarations share a name; the ambiguous member was omitted",
            );
        }
        let overloaded_paths = overload_groups.keys().cloned().collect::<BTreeSet<_>>();
        self.finish_overloads(overload_groups);
        methods.retain(|method| !overloaded_paths.contains(&method.name));
        class_ir.methods = methods;
        class_ir.properties = properties.into_values().collect();
        self.class_facts.insert(
            path.clone(),
            ClassFacts {
                declared: declared_members,
                opaque: opaque_members,
                canonical_roots: self
                    .imports
                    .values()
                    .filter_map(|origin| origin.split('.').next())
                    .filter(|root| is_identifier(root))
                    .map(str::to_owned)
                    .collect(),
                canonical_imports: self
                    .imports
                    .values()
                    .filter(|origin| origin.contains('.'))
                    .cloned()
                    .collect(),
            },
        );
        for (name, previous) in scoped_aliases {
            if let Some(previous) = previous {
                self.aliases.insert(name, previous);
            } else {
                self.aliases.remove(&name);
            }
        }
        if retain_later(
            &mut self.module.classes,
            &mut self.class_slots,
            class_ir.name.clone(),
            class_ir,
        ) {
            self.unsupported(
                wrapper,
                "duplicate_declaration",
                "duplicate class declaration; the later declaration was retained",
            );
        }
    }

    fn lower_function(&mut self, wrapper: Node<'_>, function: Node<'_>, owner: Option<&str>) {
        let (decorators, unsupported) = self.parse_decorators(wrapper);
        if unsupported {
            self.unsupported(
                wrapper,
                "unsupported_decorator",
                "unsupported decorator semantics are omitted",
            );
            return;
        }
        if decorators.overload {
            if let Some(ir) = self.parse_function(function, owner, None) {
                self.top_overloads
                    .entry(ir.name.clone())
                    .or_default()
                    .push(ir);
            }
            return;
        }
        if decorators.property || decorators.setter.is_some() {
            self.unsupported(
                wrapper,
                "orphan_property",
                "property methods require a class owner",
            );
            return;
        }
        if let Some(ir) = self.parse_function(
            function,
            owner,
            decorators.method_kind(function, self.source),
        ) {
            if owner.is_some() {
                self.unsupported(
                    wrapper,
                    "orphan_method",
                    "method declaration has no class owner",
                );
            } else if retain_later(
                &mut self.module.functions,
                &mut self.function_slots,
                ir.name.clone(),
                ir,
            ) {
                self.unsupported(
                    wrapper,
                    "duplicate_declaration",
                    "duplicate function declaration is not marked as an overload; the later declaration was retained",
                );
            }
        }
    }

    fn parse_function(
        &mut self,
        function: Node<'_>,
        owner: Option<&str>,
        explicit_kind: Option<MethodKindIr>,
    ) -> Option<FunctionIr> {
        if syntax::text(function, self.source)
            .trim_start()
            .starts_with("async def")
        {
            self.unsupported(
                function,
                "async_semantics",
                "async function semantics are not represented",
            );
            return None;
        }
        if syntax::field(function, "type_parameters").is_some() {
            self.unsupported(
                function,
                "unsupported_type_parameters",
                "generic function type parameters are not represented",
            );
            return None;
        }
        let name = syntax::field(function, "name")?;
        let short_name = syntax::text(name, self.source);
        let full_name = owner.map_or_else(
            || format!("{}.{}", self.module_name, short_name),
            |owner| format!("{owner}.{short_name}"),
        );
        let kind = match owner {
            None => FunctionKindIr::Function,
            Some(_) => FunctionKindIr::Method {
                method_type: explicit_kind.unwrap_or(match short_name {
                    "__init__" => MethodKindIr::Constructor,
                    "__call__" => MethodKindIr::Callable,
                    "__new__" => MethodKindIr::Static,
                    "__init_subclass__" | "__class_getitem__" => MethodKindIr::Class,
                    _ => MethodKindIr::Instance,
                }),
            },
        };
        let mut parameters = syntax::field(function, "parameters")
            .map(|parameters| self.parameters(parameters))
            .unwrap_or_default();
        if let FunctionKindIr::Method { method_type } = &kind {
            match *method_type {
                MethodKindIr::Class => {
                    let has_positional_receiver = parameters.first().is_some_and(|parameter| {
                        matches!(
                            parameter.kind,
                            ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword
                        )
                    });
                    if !has_positional_receiver {
                        self.unsupported(
                            function,
                            "invalid_method_receiver",
                            "class method must declare a leading positional receiver",
                        );
                        return None;
                    }
                    parameters.remove(0);
                }
                MethodKindIr::Instance | MethodKindIr::Constructor | MethodKindIr::Callable => {
                    let Some(receiver) = parameters.first_mut() else {
                        self.unsupported(
                            function,
                            "invalid_method_receiver",
                            "bound method must declare a leading positional receiver",
                        );
                        return None;
                    };
                    if !matches!(
                        receiver.kind,
                        ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword
                    ) {
                        self.unsupported(
                            function,
                            "invalid_method_receiver",
                            "bound method receiver must be positional-only or positional-or-keyword",
                        );
                        return None;
                    }
                    if !matches!(receiver.name.as_str(), "self" | "cls") {
                        "self".clone_into(&mut receiver.name);
                    }
                }
                MethodKindIr::Static | MethodKindIr::Unknown => {}
            }
        }
        let return_type = syntax::field(function, "return_type")
            .map(|ty| {
                let annotation = self.resolve_typed_annotation(ty, owner);
                self.note_typing_loss(ty, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(FunctionIr {
            name: full_name,
            kind,
            params: parameters,
            return_type,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
        })
    }

    fn parameters(&mut self, node: Node<'_>) -> Vec<ParameterIr> {
        let mut parameters = Vec::new();
        let children = syntax::named_children(node);
        let slash = children
            .iter()
            .position(|child| child.kind() == "positional_separator");
        let star = children
            .iter()
            .position(|child| child.kind() == "keyword_separator");
        let mut after_var_positional = false;
        let indexed_children = children.into_iter().enumerate();
        for (index, child) in indexed_children {
            let keyword_only = after_var_positional || star.is_some_and(|star| index > star);
            let positional_only = slash.is_some_and(|slash| index < slash);
            let (name, annotation, has_default, kind) = match child.kind() {
                "typed_default_parameter" => {
                    let Some(name) = syntax::field(child, "name") else {
                        continue;
                    };
                    let Some(ty) = syntax::field(child, "type") else {
                        continue;
                    };
                    let kind = if positional_only {
                        ParameterKindIr::PositionalOnly
                    } else if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    (
                        syntax::text(name, self.source).to_owned(),
                        {
                            let annotation = self.resolve_typed_annotation(ty, None);
                            self.note_typing_loss(ty, &annotation);
                            annotation
                        },
                        true,
                        kind,
                    )
                }
                "typed_parameter" => {
                    let Some(ty) = syntax::field(child, "type") else {
                        continue;
                    };
                    let pattern = syntax::named_children(child)
                        .into_iter()
                        .find(|item| item.kind() != "type");
                    let Some(pattern) = pattern else { continue };
                    let raw = syntax::text(pattern, self.source);
                    let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
                    (
                        name,
                        {
                            let annotation = self.resolve_typed_annotation(ty, None);
                            self.note_typing_loss(ty, &annotation);
                            annotation
                        },
                        false,
                        kind,
                    )
                }
                "default_parameter" => {
                    let Some(name) = syntax::field(child, "name") else {
                        continue;
                    };
                    let raw_name = syntax::text(name, self.source).to_owned();
                    let kind = if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else if positional_only {
                        ParameterKindIr::PositionalOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    (raw_name, String::new(), true, kind)
                }
                "identifier" => {
                    let name = syntax::text(child, self.source).to_owned();
                    let kind = if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else if positional_only {
                        ParameterKindIr::PositionalOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    (name, String::new(), false, kind)
                }
                "list_splat_pattern" | "dictionary_splat_pattern" => {
                    let raw = syntax::text(child, self.source);
                    let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
                    (name, String::new(), false, kind)
                }
                _ => continue,
            };
            parameters.push(ParameterIr {
                name,
                kind,
                annotation,
                has_default,
            });
            if kind == ParameterKindIr::VarPositional {
                after_var_positional = true;
            }
        }
        parameters
    }

    fn parse_decorators(&mut self, wrapper: Node<'_>) -> (DecoratorSet, bool) {
        let mut result = DecoratorSet::default();
        let mut unsupported = false;
        for decorator in syntax::decorators(wrapper) {
            let raw = syntax::text(decorator, self.source)
                .trim()
                .trim_start_matches('@');
            match raw {
                "overload" | "typing.overload" | "typing_extensions.overload" => {
                    result.overload = true;
                }
                "classmethod" | "builtins.classmethod" => result.class_method = true,
                "staticmethod" | "builtins.staticmethod" => result.static_method = true,
                "property" | "builtins.property" => result.property = true,
                value if value.ends_with(".setter") => {
                    result.setter = value.strip_suffix(".setter").map(str::to_owned);
                }
                "abstractmethod" | "typing.final" | "final" => {}
                _ => unsupported = true,
            }
        }
        if result.class_method && result.static_method {
            unsupported = true;
        }
        (result, unsupported)
    }

    fn property_from_function(
        &mut self,
        function: Node<'_>,
        owner: &str,
        readonly: bool,
    ) -> Option<PropertyIr> {
        if !accessor_parameter_kinds(function, self.source).is_some_and(|parameters| {
            parameters.len() == 1 && accepts_positional_argument(parameters[0])
        }) {
            self.unsupported(
                function,
                "invalid_property_getter",
                "property getter must accept exactly one positional instance parameter",
            );
            return None;
        }
        let name = syntax::field(function, "name")?;
        let name = syntax::text(name, self.source).to_owned();
        let ty = syntax::field(function, "return_type")
            .map(|node| {
                let annotation = self.resolve_typed_annotation(node, Some(owner));
                self.note_typing_loss(node, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(PropertyIr {
            name,
            py_type: ty,
            setter_type: None,
            readonly,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
            setter_docstring: None,
        })
    }

    fn setter_from_function(&mut self, function: Node<'_>, owner: &str) -> Option<PropertySetter> {
        if !accessor_parameter_kinds(function, self.source).is_some_and(|parameters| {
            parameters.len() == 2 && parameters.iter().copied().all(accepts_positional_argument)
        }) {
            self.unsupported(
                function,
                "invalid_property_setter",
                "property setter must accept positional instance and value parameters",
            );
            return None;
        }
        let parameters = syntax::field(function, "parameters")?;
        let value = syntax::named_children(parameters)
            .into_iter()
            .filter(|node| {
                matches!(
                    node.kind(),
                    "typed_parameter"
                        | "typed_default_parameter"
                        | "identifier"
                        | "default_parameter"
                )
            })
            .nth(1)?;
        let ty = syntax::field(value, "type")
            .map(|node| {
                let annotation = self.resolve_typed_annotation(node, Some(owner));
                self.note_typing_loss(node, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(PropertySetter {
            value_type: ty,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
        })
    }

    fn property_from_assignment(&mut self, statement: Node<'_>) -> Option<PropertyIr> {
        let assignment = syntax::named_children(statement)
            .into_iter()
            .find(|node| node.kind() == "assignment");
        let assignment = assignment?;
        let left = syntax::field(assignment, "left")?;
        let name = syntax::text(left, self.source).to_owned();
        let annotation = syntax::field(assignment, "type")?;
        let classified =
            match attributes::classify_annotation(annotation, self.source, &self.imports) {
                Ok(classified) => classified,
                Err(attributes::InvalidQualifier::MissingTypeArgument) => {
                    self.unsupported(
                        annotation,
                        "unsupported_typing",
                        "Final and ClassVar qualifiers require a supported type argument",
                    );
                    return None;
                }
                Err(attributes::InvalidQualifier::MalformedTypeArgument) => {
                    self.unsupported(
                        annotation,
                        "unsupported_typing",
                        "Final and ClassVar qualifiers require exactly one supported type argument",
                    );
                    return None;
                }
            };
        let py_type = if let Some(spelling) = classified.annotation_spelling.as_deref() {
            self.resolve_annotation(spelling.to_owned(), None)
        } else {
            self.resolve_typed_annotation(classified.annotation, None)
        };
        self.note_typing_loss(classified.annotation, &py_type);
        Some(PropertyIr {
            name,
            py_type,
            setter_type: None,
            readonly: classified.readonly,
            docstring: None,
            setter_docstring: None,
        })
    }

    fn lower_assignment(
        &mut self,
        statement: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) {
        let assignment = syntax::named_children(statement)
            .into_iter()
            .find(|node| node.kind() == "assignment");
        let Some(assignment) = assignment else {
            return;
        };
        if owner.is_none()
            && syntax::field(assignment, "type").is_some_and(|annotation| {
                syntax::text(annotation, self.source).contains("TypeAlias")
            })
        {
            return;
        }
        let Some(left) = syntax::field(assignment, "left") else {
            self.unsupported(
                statement,
                "unsupported_assignment",
                "assignment target is unsupported",
            );
            return;
        };
        let name = syntax::text(left, self.source).trim();
        if name == "__all__" && owner.is_none() {
            match literal_string_sequence(syntax::field(assignment, "right"), self.source) {
                Some(values) => *exports = Some(values),
                None => self.unsupported(
                    assignment,
                    "dynamic_exports",
                    "__all__ is not a literal string sequence",
                ),
            }
            return;
        }
        if owner.is_none() {
            if let Some(ty) = syntax::field(assignment, "type") {
                let py_type = self.resolve_typed_annotation(ty, None);
                self.note_typing_loss(ty, &py_type);
                self.module.properties.push(PropertyIr {
                    name: format!("{}.{}", self.module_name, name),
                    py_type,
                    setter_type: None,
                    readonly: true,
                    docstring: None,
                    setter_docstring: None,
                });
            } else {
                self.unsupported(
                    assignment,
                    "unsupported_assignment",
                    "unannotated module assignment is omitted",
                );
            }
        } else {
            self.unsupported(
                assignment,
                "class_constant_unsupported",
                "class assignment is omitted",
            );
        }
    }

    fn lower_type_alias(&mut self, statement: Node<'_>) {
        let lhs = syntax::named_children(statement).into_iter().next();
        let rhs = syntax::named_children(statement).into_iter().last();
        match (lhs, rhs) {
            (Some(lhs), Some(rhs)) => {
                let name = syntax::text(lhs, self.source).to_owned();
                let target = syntax::text(rhs, self.source).to_owned();
                self.aliases.insert(name, target);
            }
            _ => self.unsupported(
                statement,
                "invalid_type_alias",
                "type alias declaration is incomplete",
            ),
        }
    }

    fn finish_overloads(&mut self, groups: BTreeMap<String, Vec<FunctionIr>>) {
        for (path, functions) in groups {
            if let Some(name) = path.strip_prefix(&format!("{}.", self.module_name)) {
                if !name.contains('.')
                    && (self.shadowed_bindings.contains(name)
                        || self.shadowed_bindings.contains("*"))
                {
                    self.diagnostics.push(StubDiagnostic::new(
                        "overload_noncallable_collision",
                        "overload group conflicts with a shadowed import or type alias; the group was omitted",
                        Some(self.path.to_owned()),
                        None,
                        None,
                    ));
                    continue;
                }
            }
            if functions.len() < 2 {
                self.diagnostics.push(StubDiagnostic::new(
                    "incomplete_overload_group",
                    "a single @overload declaration does not form an overload set",
                    Some(self.path.to_owned()),
                    None,
                    None,
                ));
                continue;
            }
            let kind = functions[0].kind.clone();
            if functions.iter().any(|function| function.kind != kind) {
                self.diagnostics.push(StubDiagnostic::new(
                    "contradictory_overload_kind",
                    "overload signatures disagree on callable kind; the group was omitted",
                    Some(self.path.to_owned()),
                    None,
                    None,
                ));
                continue;
            }
            self.overloads.push(StubOverload {
                path,
                kind,
                signatures: functions.iter().map(overload_signature).collect(),
            });
        }
    }

    fn resolve_annotation(&mut self, spelling: String, owner: Option<&str>) -> String {
        let mut resolved = spelling;
        let substitutions = self.aliases.len();
        let mut seen = BTreeSet::new();
        seen.insert(resolved.clone());
        let mut remaining = self.alias_expansion.remaining;
        let mut work_remaining = self.alias_expansion.work_remaining;
        let mut exceeded = false;
        for _ in 0..=substitutions {
            let before = resolved.clone();
            if let Some(next) = replace_annotation_tokens(
                &resolved,
                &self.aliases,
                resolved.len().checked_add(remaining),
                &mut work_remaining,
            ) {
                remaining = remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                resolved = next;
            } else {
                exceeded = true;
                break;
            }
            if resolved == before || !seen.insert(resolved.clone()) {
                break;
            }
        }
        if !exceeded {
            // Imports bind local names to absolute origins, so one simultaneous pass is
            // final: an origin such as `a.b` must not be re-read through a local `a`.
            if let Some(next) = replace_annotation_tokens(
                &resolved,
                &self.imports,
                resolved.len().checked_add(remaining),
                &mut work_remaining,
            ) {
                remaining = remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                resolved = next;
            } else {
                exceeded = true;
            }
        }
        self.alias_expansion.remaining = remaining;
        self.alias_expansion.work_remaining = work_remaining;
        if exceeded {
            self.alias_expansion.exceeded = true;
            return "Any".to_owned();
        }
        let _ = owner;
        resolved
    }

    fn resolve_typed_annotation(&mut self, node: Node<'_>, owner: Option<&str>) -> String {
        let spelling = if let Some(spelling) = syntax::decode_annotation_checked(node, self.source)
        {
            spelling
        } else {
            self.unsupported(
                node,
                "unsupported_annotation_string",
                "quoted annotation uses an unsupported string prefix or escape",
            );
            syntax::text(node, self.source).trim().to_owned()
        };
        self.resolve_annotation(spelling, owner)
    }

    fn note_typing_loss(&mut self, node: Node<'_>, annotation: &str) {
        let head = annotation
            .split_once('[')
            .map_or_else(|| annotation.trim(), |(head, _)| head.trim());
        if matches!(head.rsplit('.').next(), Some("Literal" | "Annotated")) {
            self.unsupported(
                node,
                "unsupported_typing",
                "typing metadata is not represented by the schema IR",
            );
        }
    }

    fn resolve_local_name(&mut self, name: &str, owner: Option<&str>) -> String {
        // Imported paths are canonicalized before this call. Re-resolving their leaf name
        // through the local import map duplicates the module prefix (e.g. `pkg.Base` to
        // `pkg.pkg.Base`). Only short names need local alias expansion.
        let canonical = if name.contains('.') {
            name.to_owned()
        } else {
            self.resolve_annotation(name.to_owned(), owner)
        };
        if canonical.contains('.') || canonical == "object" {
            canonical
        } else {
            format!("{}.{}", self.module_name, canonical)
        }
    }

    fn unsupported(&mut self, node: Node<'_>, code: &str, message: &str) {
        let (line, column) = syntax::location(node);
        self.diagnostics.push(StubDiagnostic::new(
            code,
            message,
            Some(self.path.to_owned()),
            Some(line),
            Some(column),
        ));
    }

    fn docstring(&mut self, node: Node<'_>) -> Option<String> {
        match module_docstring(node, self.source) {
            Ok(docstring) => docstring,
            Err(node) => {
                self.unsupported(
                    node,
                    "unsupported_string_literal",
                    "docstring uses an unsupported string form or escape",
                );
                None
            }
        }
    }
}

fn accessor_parameter_kinds(function: Node<'_>, source: &str) -> Option<Vec<ParameterKindIr>> {
    let parameters = syntax::field(function, "parameters")?;
    let children = syntax::named_children(parameters);
    let slash = children
        .iter()
        .position(|child| child.kind() == "positional_separator");
    let star = children
        .iter()
        .position(|child| child.kind() == "keyword_separator");
    let mut kinds = Vec::new();
    let mut after_var_positional = false;
    let indexed_children = children.into_iter().enumerate();
    for (index, child) in indexed_children {
        let keyword_only = after_var_positional || star.is_some_and(|star| index > star);
        let positional_only = slash.is_some_and(|slash| index < slash);
        let kind = match child.kind() {
            "typed_default_parameter" | "default_parameter" | "identifier" => {
                if keyword_only {
                    ParameterKindIr::KeywordOnly
                } else if positional_only {
                    ParameterKindIr::PositionalOnly
                } else {
                    ParameterKindIr::PositionalOrKeyword
                }
            }
            "typed_parameter" => {
                let pattern = syntax::named_children(child)
                    .into_iter()
                    .find(|item| item.kind() != "type")?;
                parameter_pattern(syntax::text(pattern, source), keyword_only, positional_only).1
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                parameter_pattern(syntax::text(child, source), keyword_only, positional_only).1
            }
            _ => continue,
        };
        kinds.push(kind);
        if kind == ParameterKindIr::VarPositional {
            after_var_positional = true;
        }
    }
    Some(kinds)
}

fn accepts_positional_argument(kind: ParameterKindIr) -> bool {
    matches!(
        kind,
        ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword
    )
}

#[derive(Default)]
struct DecoratorSet {
    overload: bool,
    class_method: bool,
    static_method: bool,
    property: bool,
    setter: Option<String>,
}

impl DecoratorSet {
    fn method_kind(&self, function: Node<'_>, source: &str) -> Option<MethodKindIr> {
        if self.class_method {
            Some(MethodKindIr::Class)
        } else if self.static_method {
            Some(MethodKindIr::Static)
        } else {
            let name = syntax::field(function, "name").map(|node| syntax::text(node, source));
            match name {
                Some("__init__") => Some(MethodKindIr::Constructor),
                Some("__call__") => Some(MethodKindIr::Callable),
                _ => None,
            }
        }
    }
}

fn module_docstring<'tree>(node: Node<'tree>, source: &str) -> Result<Option<String>, Node<'tree>> {
    let body = if node.kind() == "module" || node.kind() == "block" {
        node
    } else {
        let Some(body) = syntax::field(node, "body") else {
            return Ok(None);
        };
        body
    };
    let Some(first) = syntax::named_children(body).into_iter().next() else {
        return Ok(None);
    };
    if first.kind() != "expression_statement" {
        return Ok(None);
    }
    let Some(expression) = syntax::named_children(first).into_iter().next() else {
        return Ok(None);
    };
    if !matches!(expression.kind(), "string" | "concatenated_string") {
        return Ok(None);
    }
    syntax::decode_annotation_checked(expression, source)
        .map(Some)
        .ok_or(expression)
}

fn literal_string_sequence(node: Option<Node<'_>>, source: &str) -> Option<Vec<String>> {
    let node = node?;
    if !matches!(node.kind(), "list" | "tuple") {
        return None;
    }
    let mut result = Vec::new();
    let mut distinct = BTreeSet::new();
    for child in syntax::named_children(node) {
        if child.kind() != "string" {
            return None;
        }
        let name = syntax::decode_annotation_checked(child, source)?;
        if distinct.insert(name.clone()) {
            result.push(name);
        }
    }
    Some(result)
}

fn collect_module_aliases(
    root: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
    aliases: &mut BTreeMap<String, String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let mut pending = syntax::named_children(root);
    while let Some(node) = pending.pop() {
        if matches!(
            node.kind(),
            "class_definition" | "function_definition" | "decorated_definition"
        ) {
            continue;
        }
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, profile) {
                pending.extend(syntax::named_children(body).into_iter().rev());
            }
            continue;
        }
        if node.kind() == "block" {
            pending.extend(syntax::named_children(node).into_iter().rev());
            continue;
        }
        if node.kind() == "type_alias_statement" {
            if let [name, .., value] = syntax::named_children(node)[..] {
                insert_type_alias(
                    aliases,
                    syntax::text(name, source),
                    syntax::text(value, source),
                    diagnostics,
                    path,
                    node,
                );
            }
        } else if node.kind() == "expression_statement" {
            let assignment = syntax::named_children(node)
                .into_iter()
                .find(|child| child.kind() == "assignment");
            if let Some(assignment) = assignment {
                let left = syntax::field(assignment, "left");
                let right = syntax::field(assignment, "right");
                let annotation = syntax::field(assignment, "type");
                if left.is_some_and(|left| left.kind() == "identifier")
                    && annotation.is_some_and(|annotation| {
                        syntax::text(annotation, source).contains("TypeAlias")
                    })
                {
                    if let (Some(left), Some(right)) = (left, right) {
                        insert_type_alias(
                            aliases,
                            syntax::text(left, source),
                            syntax::text(right, source),
                            diagnostics,
                            path,
                            assignment,
                        );
                    }
                }
            }
        }
    }
    let mut graph = BTreeMap::new();
    for (name, value) in aliases.iter() {
        graph.insert(name.clone(), referenced_aliases(value, aliases));
    }
    for cycle in alias_cycles(&graph) {
        diagnostics.push(StubDiagnostic::new(
            "alias_cycle",
            format!("type alias cycle includes {}", cycle.join(" -> ")),
            Some(path.to_owned()),
            None,
            None,
        ));
    }
}

fn referenced_aliases(value: &str, aliases: &BTreeMap<String, String>) -> Vec<String> {
    let mut references = BTreeSet::new();
    let mut token = String::new();
    let characters_with_sentinel = value.chars().chain(std::iter::once(' '));
    for character in characters_with_sentinel {
        if character == '_' || character.is_alphanumeric() {
            token.push(character);
        } else if !token.is_empty() {
            if aliases.contains_key(&token) {
                references.insert(std::mem::take(&mut token));
            } else {
                token.clear();
            }
        }
    }
    references.into_iter().collect()
}

fn collect_module_bindings<'tree>(
    root: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Vec<(String, Node<'tree>)> {
    let mut bindings = BTreeMap::<String, Node<'tree>>::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, profile) {
                pending.push(body);
            }
            continue;
        }
        if node.kind() == "block" || node.kind() == "module" {
            pending.extend(syntax::named_children(node).into_iter().rev());
            continue;
        }
        if matches!(
            node.kind(),
            "class_definition" | "function_definition" | "decorated_definition"
        ) {
            if let Some(name) =
                syntax::declaration(node).and_then(|declaration| syntax::field(declaration, "name"))
            {
                bindings.insert(syntax::text(name, source).to_owned(), node);
            }
            continue;
        }
        if node.kind() == "expression_statement" {
            let assignment = syntax::named_children(node)
                .into_iter()
                .find(|child| child.kind() == "assignment");
            if let Some(assignment) = assignment {
                let type_alias = syntax::field(assignment, "type").is_some_and(|annotation| {
                    syntax::text(annotation, source).contains("TypeAlias")
                });
                if !type_alias {
                    if let Some(name) =
                        syntax::field(assignment, "left").filter(|left| left.kind() == "identifier")
                    {
                        bindings.insert(syntax::text(name, source).to_owned(), node);
                    }
                }
            }
        }
    }
    bindings.into_iter().collect()
}

fn collect_module_definition_collisions<'tree>(
    root: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> BTreeMap<String, ModuleDefinitionCollision<'tree>> {
    let mut definitions = BTreeMap::<String, ModuleDefinitionCounts<'tree>>::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.push(body);
                }
            }
            "module" | "block" => {
                pending.extend(syntax::named_children(node).into_iter().rev());
            }
            "class_definition" | "function_definition" | "decorated_definition" => {
                let Some(declaration) = syntax::declaration(node) else {
                    continue;
                };
                let Some(name) = syntax::field(declaration, "name") else {
                    continue;
                };
                let name = syntax::text(name, source).to_owned();
                let is_overload = declaration.kind() == "function_definition"
                    && syntax::decorators(node).iter().any(|decorator| {
                        matches!(
                            syntax::text(*decorator, source)
                                .trim()
                                .trim_start_matches('@'),
                            "overload" | "typing.overload" | "typing_extensions.overload"
                        )
                    });
                let is_property = declaration.kind() == "function_definition"
                    && syntax::decorators(node).iter().any(|decorator| {
                        matches!(
                            syntax::text(*decorator, source)
                                .trim()
                                .trim_start_matches('@'),
                            "property" | "builtins.property"
                        ) || syntax::text(*decorator, source)
                            .trim()
                            .trim_start_matches('@')
                            .ends_with(".setter")
                    });
                if is_property {
                    continue;
                }
                let entry = definitions.entry(name).or_insert(ModuleDefinitionCounts {
                    function_count: 0,
                    other_definition_count: 0,
                    overloaded: false,
                    first_node: node,
                });
                if is_overload {
                    entry.overloaded = true;
                } else if declaration.kind() == "function_definition" {
                    entry.function_count += 1;
                } else {
                    entry.other_definition_count += 1;
                }
            }
            "expression_statement" => {
                let Some(assignment) = syntax::named_children(node)
                    .into_iter()
                    .find(|child| child.kind() == "assignment")
                else {
                    continue;
                };
                if syntax::field(assignment, "type").is_some_and(|annotation| {
                    syntax::text(annotation, source).contains("TypeAlias")
                }) {
                    continue;
                }
                let Some(name) =
                    syntax::field(assignment, "left").filter(|left| left.kind() == "identifier")
                else {
                    continue;
                };
                let name = syntax::text(name, source);
                if name == "__all__" {
                    continue;
                }
                let entry = definitions
                    .entry(name.to_owned())
                    .or_insert(ModuleDefinitionCounts {
                        function_count: 0,
                        other_definition_count: 0,
                        overloaded: false,
                        first_node: node,
                    });
                entry.other_definition_count += 1;
            }
            _ => {}
        }
    }
    definitions
        .into_iter()
        .filter_map(|(name, definition)| {
            let duplicate_functions = definition.function_count > 1;
            let conflicting_non_function = definition.other_definition_count > 0
                && (definition.function_count > 0 || definition.other_definition_count > 1);
            (duplicate_functions || conflicting_non_function).then_some((
                name,
                ModuleDefinitionCollision {
                    node: definition.first_node,
                    overload_noncallable: definition.overloaded
                        && definition.other_definition_count > 0,
                },
            ))
        })
        .collect()
}

struct ModuleDefinitionCounts<'tree> {
    function_count: usize,
    other_definition_count: usize,
    overloaded: bool,
    first_node: Node<'tree>,
}

struct ModuleDefinitionCollision<'tree> {
    node: Node<'tree>,
    overload_noncallable: bool,
}

fn insert_type_alias(
    aliases: &mut BTreeMap<String, String>,
    name: &str,
    target: &str,
    diagnostics: &mut StubDiagnostics,
    path: &str,
    node: Node<'_>,
) {
    if !is_identifier(name) {
        let (line, column) = syntax::location(node);
        diagnostics.push(StubDiagnostic::new(
            "unsupported_alias_name",
            format!("type alias name '{name}' is outside the supported identifier subset"),
            Some(path.to_owned()),
            Some(line),
            Some(column),
        ));
        return;
    }
    if let Some(previous) = aliases.get(name) {
        if previous != target {
            let (line, column) = syntax::location(node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("type alias '{name}' has conflicting definitions; the first binding was retained"),
                Some(path.to_owned()),
                Some(line),
                Some(column),
            ));
        }
    } else {
        aliases.insert(name.to_owned(), target.to_owned());
    }
}

struct ImportContext<'a> {
    module: &'a str,
    package: bool,
    profile: &'a StubTargetProfile,
}

fn collect_module_import_bindings(
    root: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
) -> BTreeSet<String> {
    let mut bindings = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.push(body);
                }
            }
            "module" | "block" => {
                pending.extend(syntax::named_children(node));
            }
            "import_from_statement" | "import_statement" => {
                bindings.extend(imported_binding_names(node, source));
            }
            _ => {}
        }
    }
    bindings
}

fn imported_binding_names(node: Node<'_>, source: &str) -> BTreeSet<String> {
    let module_name = syntax::field(node, "module_name");
    let module_range = module_name.map(|module| module.byte_range());
    let mut bindings = BTreeSet::new();
    for child in syntax::named_children(node) {
        if module_range == Some(child.byte_range()) || child.kind() == "relative_import" {
            continue;
        }
        match child.kind() {
            "wildcard_import" => {
                bindings.insert("*".to_owned());
            }
            "aliased_import" => {
                let name = syntax::field(child, "alias")
                    .or_else(|| syntax::field(child, "name"))
                    .map_or("", |name| syntax::text(name, source));
                if !name.is_empty() {
                    let binding = if node.kind() == "import_statement"
                        && syntax::field(child, "alias").is_none()
                    {
                        name.split('.').next().unwrap_or(name)
                    } else {
                        name
                    };
                    bindings.insert(binding.to_owned());
                }
            }
            "dotted_name" => {
                let name = syntax::text(child, source);
                let binding = if node.kind() == "import_statement" {
                    name.split('.').next().unwrap_or(name)
                } else {
                    name.rsplit('.').next().unwrap_or(name)
                };
                if !binding.is_empty() {
                    bindings.insert(binding.to_owned());
                }
            }
            "identifier" if node.kind() == "import_from_statement" => {
                bindings.insert(syntax::text(child, source).to_owned());
            }
            _ => {}
        }
    }
    bindings
}

fn collect_imports(
    root: Node<'_>,
    source: &str,
    context: ImportContext<'_>,
    imports: &mut BTreeMap<String, String>,
    module_aliases: &mut BTreeSet<String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "class_definition" | "decorated_definition") {
            continue;
        }
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, context.profile) {
                pending.push(body);
            }
            continue;
        }
        if node.kind() == "import_from_statement" {
            let module_node = syntax::field(node, "module_name");
            let imported_names = import_items(node, module_node);
            if let Some(wildcard) = imported_names
                .iter()
                .copied()
                .find(|child| child.kind() == "wildcard_import")
            {
                let (line, column) = syntax::location(wildcard);
                diagnostics.push(StubDiagnostic::new(
                    "unsupported_star_import",
                    "star imports are not represented by static stub acquisition",
                    Some(path.to_owned()),
                    Some(line),
                    Some(column),
                ));
            }
            let from = module_node.map_or("", |node| syntax::text(node, source).trim());
            if matches!(
                from,
                "typing"
                    | "typing_extensions"
                    | "collections.abc"
                    | "collections"
                    | "enum"
                    | "sys"
                    | "os"
            ) {
                let imported_children = imported_names.iter().copied();
                for child in imported_children {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map_or("", |name| syntax::text(name, source));
                        let alias = syntax::field(child, "alias")
                            .map_or(name, |alias| syntax::text(alias, source));
                        if is_identifier(name) && is_identifier(alias) {
                            // Preserve the identity of renamed typing imports. Expanding
                            // `DynamicAny` to bare `Any` would let a same-module class named
                            // `Any` capture that imported annotation when methods are copied.
                            let origin = if matches!(from, "typing" | "typing_extensions")
                                && alias != name
                            {
                                format!("{from}.{name}")
                            } else {
                                name.to_owned()
                            };
                            insert_import_alias(imports, alias, &origin, diagnostics, path, child);
                        }
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(imports, name, name, diagnostics, path, child);
                    }
                }
            } else if !from.is_empty() && !from.starts_with('.') {
                let imported_children = imported_names.iter().copied();
                for child in imported_children {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map_or("", |name| syntax::text(name, source));
                        let alias = syntax::field(child, "alias")
                            .map_or(name, |alias| syntax::text(alias, source));
                        insert_import_alias(
                            imports,
                            alias,
                            &format!("{from}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(
                            imports,
                            name,
                            &format!("{from}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    }
                }
            } else if let Some(base) =
                super::acquire::resolve_relative_import(context.module, context.package, from)
            {
                let imported_children = imported_names.iter().copied();
                for child in imported_children {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map_or("", |name| syntax::text(name, source));
                        let alias = syntax::field(child, "alias")
                            .map_or(name, |alias| syntax::text(alias, source));
                        insert_import_alias(
                            imports,
                            alias,
                            &format!("{base}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(
                            imports,
                            name,
                            &format!("{base}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    }
                }
            } else {
                diagnostics.push(StubDiagnostic::new(
                    "unresolved_import",
                    format!(
                        "cannot resolve import {from:?} from module {}",
                        context.module
                    ),
                    Some(path.to_owned()),
                    Some(syntax::location(node).0),
                    Some(syntax::location(node).1),
                ));
            }
        } else if node.kind() == "import_statement" {
            for child in syntax::named_children(node) {
                if child.kind() == "aliased_import" {
                    let name =
                        syntax::field(child, "name").map_or("", |name| syntax::text(name, source));
                    let alias = syntax::field(child, "alias").map_or_else(
                        || name.split('.').next().unwrap_or(name),
                        |alias| syntax::text(alias, source),
                    );
                    insert_import_alias(imports, alias, name, diagnostics, path, child);
                    module_aliases.insert(alias.to_owned());
                } else if child.kind() == "dotted_name" {
                    let name = syntax::text(child, source);
                    let alias = name.split('.').next().unwrap_or(name);
                    insert_import_alias(imports, alias, alias, diagnostics, path, child);
                    module_aliases.insert(alias.to_owned());
                }
            }
        }
        if node.kind() == "function_definition" {
            continue;
        }
        let children_in_reverse = syntax::named_children(node).into_iter().rev();
        for child in children_in_reverse {
            pending.push(child);
        }
    }
}

fn import_items<'tree>(node: Node<'tree>, module_name: Option<Node<'tree>>) -> Vec<Node<'tree>> {
    let module_range = module_name.map(|node| node.byte_range());
    syntax::named_children(node)
        .into_iter()
        .filter(|child| {
            module_range != Some(child.byte_range()) && child.kind() != "relative_import"
        })
        .collect()
}

fn insert_import_alias(
    imports: &mut BTreeMap<String, String>,
    alias: &str,
    origin: &str,
    diagnostics: &mut StubDiagnostics,
    path: &str,
    node: Node<'_>,
) {
    if !is_identifier(alias) {
        let (line, column) = syntax::location(node);
        diagnostics.push(StubDiagnostic::new(
            "unsupported_alias_name",
            format!("import alias '{alias}' is outside the supported identifier subset"),
            Some(path.to_owned()),
            Some(line),
            Some(column),
        ));
        return;
    }
    if let Some(previous) = imports.get(alias) {
        if previous != origin {
            let (line, column) = syntax::location(node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("alias '{alias}' names both '{previous}' and '{origin}'; the first binding was retained"),
                Some(path.to_owned()),
                Some(line),
                Some(column),
            ));
        }
    } else {
        imports.insert(alias.to_owned(), origin.to_owned());
    }
}

fn alias_cycles(graph: &BTreeMap<String, Vec<String>>) -> Vec<Vec<String>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum NodeColor {
        Visiting,
        Visited,
    }

    let mut cycles = Vec::new();
    let mut colors = BTreeMap::<&str, NodeColor>::new();
    for start in graph.keys() {
        if colors.contains_key(start.as_str()) {
            continue;
        }
        colors.insert(start.as_str(), NodeColor::Visiting);
        let mut stack = vec![(start.as_str(), 0usize)];
        while let Some(&(current, edge_index)) = stack.last() {
            let edges = graph.get(current).map_or(&[][..], Vec::as_slice);
            if edge_index >= edges.len() {
                colors.insert(current, NodeColor::Visited);
                stack.pop();
                continue;
            }
            let next = edges[edge_index].as_str();
            if let Some((_, next_edge_index)) = stack.last_mut() {
                *next_edge_index += 1;
            }
            match colors.get(next).copied() {
                None if graph.contains_key(next) => {
                    colors.insert(next, NodeColor::Visiting);
                    stack.push((next, 0));
                }
                Some(NodeColor::Visiting) => {
                    let cycle_start = stack
                        .iter()
                        .position(|(name, _)| *name == next)
                        .unwrap_or(0);
                    let mut cycle = stack[cycle_start..]
                        .iter()
                        .map(|(name, _)| (*name).to_owned())
                        .collect::<Vec<_>>();
                    cycle.push(next.to_owned());
                    cycles.push(cycle);
                }
                Some(NodeColor::Visited) | None => {}
            }
        }
    }
    cycles.sort();
    cycles.dedup();
    cycles
}

fn parameter_pattern(
    raw: &str,
    keyword_only: bool,
    positional_only: bool,
) -> (String, ParameterKindIr) {
    if let Some(name) = raw.strip_prefix("**") {
        (name.to_owned(), ParameterKindIr::VarKeyword)
    } else if let Some(name) = raw.strip_prefix('*') {
        (name.to_owned(), ParameterKindIr::VarPositional)
    } else {
        (
            raw.to_owned(),
            if keyword_only {
                ParameterKindIr::KeywordOnly
            } else if positional_only {
                ParameterKindIr::PositionalOnly
            } else {
                ParameterKindIr::PositionalOrKeyword
            },
        )
    }
}

fn overload_signature(function: &FunctionIr) -> StubOverloadSignature {
    StubOverloadSignature {
        parameters: function
            .params
            .iter()
            .map(|parameter| StubOverloadParameter {
                name: parameter.name.clone(),
                kind: match parameter.kind {
                    ParameterKindIr::PositionalOnly => "positional_only",
                    ParameterKindIr::PositionalOrKeyword => "positional_or_keyword",
                    ParameterKindIr::VarPositional => "var_positional",
                    ParameterKindIr::KeywordOnly => "keyword_only",
                    ParameterKindIr::VarKeyword => "var_keyword",
                },
                annotation: parameter.annotation.clone(),
                has_default: parameter.has_default,
            })
            .collect(),
        return_type: function.return_type.clone(),
    }
}

fn is_supported_base(name: &str) -> bool {
    matches!(
        name,
        "object" | "typing.Generic" | "Generic" | "enum.Enum" | "Enum"
    )
}

fn is_nominal_base(node: Node<'_>) -> bool {
    match node.kind() {
        "identifier" => true,
        "attribute" => {
            let children = syntax::named_children(node);
            children.len() == 2
                && is_nominal_base(children[0])
                && children[1].kind() == "identifier"
        }
        _ => false,
    }
}

fn canonical_name(name: &str, imports: &BTreeMap<String, String>) -> String {
    imports
        .iter()
        .find_map(|(alias, target)| {
            name.strip_prefix(alias)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with('.'))
                .map(|suffix| format!("{target}{suffix}"))
        })
        .unwrap_or_else(|| name.to_owned())
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

#[cfg(test)]
fn replace_identifier_bounded(
    source: &str,
    identifier: &str,
    replacement: &str,
    max_output_bytes: usize,
) -> Option<String> {
    let replacements = BTreeMap::from([(identifier.to_owned(), replacement.to_owned())]);
    let mut work_remaining = usize::MAX;
    replace_annotation_tokens(
        source,
        &replacements,
        Some(max_output_bytes),
        &mut work_remaining,
    )
}

fn replace_annotation_tokens(
    source: &str,
    replacements: &BTreeMap<String, String>,
    max_output_bytes: Option<usize>,
    work_remaining: &mut usize,
) -> Option<String> {
    let mut output_len = 0usize;
    let mut previous_end = 0usize;
    for_each_annotation_identifier(source, |_, start, end| {
        *work_remaining = work_remaining.checked_sub(1)?;
        output_len = output_len.checked_add(start.checked_sub(previous_end)?)?;
        if let Some(replacement) = replacements.get(&source[start..end]) {
            output_len = output_len.checked_add(replacement.len())?;
        } else {
            output_len = output_len.checked_add(end.checked_sub(start)?)?;
        }
        previous_end = end;
        max_output_bytes
            .is_some_and(|limit| output_len <= limit)
            .then_some(())
    })?;
    output_len = output_len.checked_add(source.len().checked_sub(previous_end)?)?;
    if max_output_bytes.is_none_or(|limit| output_len > limit) {
        return None;
    }
    let mut result = String::with_capacity(output_len);
    let mut cursor = 0;
    for_each_annotation_identifier(source, |token, start, end| {
        let Some(replacement) = replacements.get(token) else {
            return Some(());
        };
        result.push_str(&source[cursor..start]);
        result.push_str(replacement);
        cursor = end;
        Some(())
    })?;
    result.push_str(&source[cursor..]);
    debug_assert_eq!(result.len(), output_len);
    Some(result)
}

fn for_each_annotation_identifier(
    source: &str,
    mut visit: impl FnMut(&str, usize, usize) -> Option<()>,
) -> Option<()> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut previous_significant = None;
    while index < bytes.len() {
        if matches!(bytes[index], b'\'' | b'"') {
            let quote = bytes[index];
            let triple = bytes.get(index..index + 3) == Some(&[quote, quote, quote]);
            index += if triple { 3 } else { 1 };
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index += 1;
                    if index < bytes.len() {
                        index += source[index..].chars().next()?.len_utf8();
                    }
                } else if triple && bytes.get(index..index + 3) == Some(&[quote, quote, quote]) {
                    index += 3;
                    break;
                } else if !triple && bytes[index] == quote {
                    index += 1;
                    break;
                } else {
                    let character = source[index..].chars().next()?;
                    index += character.len_utf8();
                }
            }
            // A string is an opaque annotation atom. Its contents cannot be alias names.
            previous_significant = Some(' ');
            continue;
        }

        if bytes[index] == b'#' {
            // A comment inside a parenthesized annotation is not significant text.
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }

        let character = source[index..].chars().next()?;
        // Numeric literals are consumed whole too, so `1e5` cannot expose `e5`.
        if is_identifier_continue(character) {
            let start = index;
            index += character.len_utf8();
            while index < bytes.len() {
                let next = source[index..].chars().next()?;
                if !is_identifier_continue(next) {
                    break;
                }
                index += next.len_utf8();
            }
            let token = &source[start..index];
            let string_prefix = matches!(
                token.to_ascii_lowercase().as_str(),
                "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf"
            ) && bytes
                .get(index)
                .is_some_and(|byte| matches!(byte, b'\'' | b'"'));
            if previous_significant != Some('.') && !string_prefix {
                visit(token, start, index)?;
            }
            previous_significant = Some(if string_prefix { ' ' } else { '_' });
        } else {
            index += character.len_utf8();
            if !character.is_whitespace() {
                previous_significant = Some(character);
            }
        }
    }
    Some(())
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character.is_alphanumeric() || !character.is_ascii()
}

pub(super) fn selected_branch<'tree>(
    statement: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<Node<'tree>> {
    if evaluate_guard(syntax::field(statement, "condition")?, source, profile)? {
        syntax::field(statement, "consequence")
    } else {
        for alternative in syntax::named_children(statement) {
            match alternative.kind() {
                "elif_clause" => {
                    let condition = syntax::field(alternative, "condition")?;
                    if evaluate_guard(condition, source, profile)? {
                        return syntax::field(alternative, "consequence");
                    }
                }
                "else_clause" => return syntax::field(alternative, "body"),
                _ => {}
            }
        }
        None
    }
}

fn evaluate_guard(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let spelling = syntax::text(node, source).trim();
    match node.kind() {
        "true" => Some(true),
        "false" => Some(false),
        "identifier" => match spelling {
            "TYPE_CHECKING" | "typing.TYPE_CHECKING" => Some(true),
            _ => None,
        },
        "attribute" | "primary_expression" => match spelling {
            "TYPE_CHECKING" | "typing.TYPE_CHECKING" => Some(true),
            _ => None,
        },
        "not_operator" => {
            evaluate_guard(syntax::field(node, "argument")?, source, profile).map(|value| !value)
        }
        "boolean_operator" => {
            let left = evaluate_guard(syntax::field(node, "left")?, source, profile)?;
            let right = evaluate_guard(syntax::field(node, "right")?, source, profile)?;
            let operator =
                syntax::field(node, "operator").map_or("", |node| syntax::text(node, source));
            match operator {
                "and" => Some(left && right),
                "or" => Some(left || right),
                _ => None,
            }
        }
        "comparison_operator" => compare_guard(node, source, profile),
        "parenthesized_expression" => syntax::named_children(node)
            .first()
            .copied()
            .and_then(|inner| evaluate_guard(inner, source, profile)),
        _ => match spelling {
            "True" => Some(true),
            "False" => Some(false),
            _ => None,
        },
    }
}

fn compare_guard(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let children = syntax::named_children(node);
    if children.len() != 2 {
        return None;
    }
    let left = syntax::text(children[0], source).trim();
    let right = syntax::text(children[1], source).trim();
    let operator = (0..node.child_count())
        .filter_map(|index| {
            u32::try_from(index)
                .ok()
                .and_then(|index| node.child(index))
        })
        .find(|child| !child.is_named())
        .map(|child| syntax::text(child, source).trim())?;
    if left == "sys.platform" {
        let expected = parse_string_value(children[1], source)?;
        return compare_order(left, operator, &profile.platform, &expected);
    }
    if left == "sys.version_info" {
        let expected = parse_version(right)?;
        let actual = (profile.python_major, profile.python_minor);
        return compare_order(left, operator, &actual, &expected);
    }
    None
}

fn compare_order<T: Ord>(_: &str, operator: &str, left: &T, right: &T) -> Option<bool> {
    match operator {
        "==" => Some(left == right),
        "!=" | "<>" => Some(left != right),
        "<" => Some(left < right),
        "<=" => Some(left <= right),
        ">" => Some(left > right),
        ">=" => Some(left >= right),
        _ => None,
    }
}

fn parse_version(raw: &str) -> Option<(u8, u8)> {
    let inner = raw.strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = inner
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor))
}

fn parse_string_value(node: Node<'_>, source: &str) -> Option<String> {
    matches!(node.kind(), "string" | "concatenated_string")
        .then(|| syntax::decode_annotation_checked(node, source))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::{replace_identifier_bounded, retain_later};
    use std::cell::Cell;
    use std::collections::BTreeMap;

    thread_local! {
        pub(super) static NAME_PROBES: Cell<u64> = const { Cell::new(0) };
    }

    /// The former placement: each declaration scanned every earlier retained name.
    fn scanned(names: &[String]) -> (Vec<(String, usize)>, u64) {
        let mut items = Vec::<(String, usize)>::new();
        let mut comparisons = 0;
        let ordered_names = names.iter().enumerate();
        for (order, name) in ordered_names {
            let position = items.iter().position(|(previous, _)| {
                comparisons += 1;
                previous == name
            });
            match position {
                Some(index) => items[index] = (name.clone(), order),
                None => items.push((name.clone(), order)),
            }
        }
        (items, comparisons)
    }

    fn indexed(names: &[String]) -> (Vec<(String, usize)>, Vec<bool>, u64) {
        let mut items = Vec::new();
        let mut slots = BTreeMap::new();
        NAME_PROBES.with(|probes| probes.set(0));
        let replaced = names
            .iter()
            .enumerate()
            .map(|(order, name)| {
                retain_later(&mut items, &mut slots, name.clone(), (name.clone(), order))
            })
            .collect();
        (items, replaced, NAME_PROBES.with(Cell::get))
    }

    #[test]
    fn declarations_are_placed_by_one_name_probe_with_first_slot_last_value() {
        let counts = [2_048, 4_096].map(|count| {
            let names: Vec<String> = (0..count).map(|index| format!("name{index}")).collect();
            let (items, comparisons) = scanned(&names);
            let (indexed_items, replaced, probes) = indexed(&names);
            assert_eq!(indexed_items, items);
            assert!(replaced.iter().all(|replaced| !replaced));
            (comparisons, probes)
        });
        // Distinct names cost the scan `n * (n - 1) / 2` comparisons and the index `n` probes.
        assert_eq!(counts, [(2_096_128, 2_048), (8_386_560, 4_096)]);

        let names = ["b", "a", "b", "c", "a", "b"].map(String::from);
        let (items, replaced, probes) = indexed(&names);
        assert_eq!(items, scanned(&names).0);
        assert_eq!(
            items,
            [
                ("b".to_owned(), 5),
                ("a".to_owned(), 4),
                ("c".to_owned(), 3)
            ]
        );
        assert_eq!(replaced, [false, false, true, false, true, true]);
        assert_eq!(probes, 6);
    }

    #[test]
    fn annotation_alias_replacement_skips_dotted_segments_and_string_literals() {
        assert_eq!(
            replace_identifier_bounded(
                "torch.Tensor | Tensor | Literal['Tensor'] | r\"Tensor\"",
                "Tensor",
                "torch.Tensor",
                128,
            ),
            Some("torch.Tensor | torch.Tensor | Literal['Tensor'] | r\"Tensor\"".to_owned())
        );
        assert_eq!(
            replace_identifier_bounded("ÑTensor | Tensoré | Tensor", "Tensor", "torch.Tensor", 128),
            Some("ÑTensor | Tensoré | torch.Tensor".to_owned())
        );
        assert_eq!(
            replace_identifier_bounded("(pkg. # Tensor\n Tensor)", "Tensor", "other.Type", 128),
            Some("(pkg. # Tensor\n Tensor)".to_owned())
        );
    }
}
