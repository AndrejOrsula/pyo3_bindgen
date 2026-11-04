//! Module-scope pre-pass: type aliases, imports, local bindings, and definition collisions.

use super::super::{StubDiagnostic, StubDiagnostics, StubTargetProfile, syntax};
use super::annotations::is_identifier;
use super::guards::selected_branch;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

pub(super) fn collect_module_aliases(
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

pub(super) fn collect_module_bindings<'tree>(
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

pub(super) fn collect_module_definition_collisions<'tree>(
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

pub(super) struct ModuleDefinitionCollision<'tree> {
    pub(super) node: Node<'tree>,
    pub(super) overload_noncallable: bool,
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

pub(super) struct ImportContext<'a> {
    pub(super) module: &'a str,
    pub(super) package: bool,
    pub(super) profile: &'a StubTargetProfile,
}

pub(super) fn collect_module_import_bindings(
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

pub(super) fn imported_binding_names(node: Node<'_>, source: &str) -> BTreeSet<String> {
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

pub(super) fn collect_imports(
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
