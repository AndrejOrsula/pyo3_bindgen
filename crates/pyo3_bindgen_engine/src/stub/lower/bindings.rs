//! Module-scope pre-pass: type aliases, imports, local bindings, and definition collisions.

use super::super::{StubDiagnostic, StubDiagnostics, StubTargetProfile, syntax};
use super::annotations::is_identifier;
use super::guards::selected_branch;
use std::collections::{BTreeMap, BTreeSet};
use std::{iter, mem};
use tree_sitter::Node;

pub(super) fn collect_module_aliases(
    root: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
    aliases: &mut BTreeMap<String, String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    // Keep the initial reverse visit order; selected suites use source order.
    let mut pending = syntax::named_children(root);
    while let Some(node) = pending.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.extend(syntax::named_children(body).into_iter().rev());
                }
            }
            "type_alias_statement" => {
                if let [name, .., value] = syntax::named_children(node)[..] {
                    insert_alias(
                        aliases,
                        syntax::text(name, source),
                        syntax::text(value, source),
                        diagnostics,
                        path,
                        node,
                        AliasKind::Type,
                    );
                }
            }
            "expression_statement" => {
                collect_annotated_alias(node, source, aliases, diagnostics, path);
            }
            _ => {}
        }
    }
    diagnose_alias_cycles(aliases, diagnostics, path);
}

fn collect_annotated_alias(
    node: Node<'_>,
    source: &str,
    aliases: &mut BTreeMap<String, String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let Some(assignment) = expression_assignment(node) else {
        return;
    };
    let left = assignment_name(assignment);
    if left.is_some() && is_type_alias(assignment, source) {
        if let (Some(left), Some(right)) = (left, syntax::field(assignment, "right")) {
            insert_alias(
                aliases,
                syntax::text(left, source),
                syntax::text(right, source),
                diagnostics,
                path,
                assignment,
                AliasKind::Type,
            );
        }
    }
}

fn diagnose_alias_cycles(
    aliases: &BTreeMap<String, String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let graph = aliases
        .iter()
        .map(|(name, value)| (name.clone(), referenced_aliases(value, aliases)))
        .collect();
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
    let characters_with_sentinel = value.chars().chain(iter::once(' '));
    for character in characters_with_sentinel {
        if character == '_' || character.is_alphanumeric() {
            token.push(character);
        } else if !token.is_empty() {
            if aliases.contains_key(&token) {
                references.insert(mem::take(&mut token));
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
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.push(body);
                }
            }
            "block" | "module" => {
                pending.extend(syntax::named_children(node).into_iter().rev());
            }
            _ => {
                if let Some(name) = module_binding_name(node, source) {
                    bindings.insert(syntax::text(name, source).to_owned(), node);
                }
            }
        }
    }
    bindings.into_iter().collect()
}

fn expression_assignment(node: Node<'_>) -> Option<Node<'_>> {
    syntax::named_children(node)
        .into_iter()
        .find(|child| child.kind() == "assignment")
}

fn assignment_name(assignment: Node<'_>) -> Option<Node<'_>> {
    syntax::field(assignment, "left").filter(|left| left.kind() == "identifier")
}

fn is_type_alias(assignment: Node<'_>, source: &str) -> bool {
    syntax::field(assignment, "type")
        .is_some_and(|annotation| syntax::text(annotation, source).contains("TypeAlias"))
}

fn module_binding_name<'tree>(node: Node<'tree>, source: &str) -> Option<Node<'tree>> {
    match node.kind() {
        "class_definition" | "function_definition" | "decorated_definition" => {
            syntax::declaration(node).and_then(|declaration| syntax::field(declaration, "name"))
        }
        "expression_statement" => {
            let assignment = expression_assignment(node)?;
            if is_type_alias(assignment, source) {
                return None;
            }
            assignment_name(assignment)
        }
        _ => None,
    }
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
            _ => {
                if let Some((name, kind)) = module_definition(node, source) {
                    definitions
                        .entry(name.to_owned())
                        .or_insert(ModuleDefinitionCounts {
                            function_count: 0,
                            other_definition_count: 0,
                            overloaded: false,
                            first_node: node,
                        })
                        .record(kind);
                }
            }
        }
    }
    definitions
        .into_iter()
        .filter_map(|(name, definition)| definition.collision().map(|collision| (name, collision)))
        .collect()
}

fn module_definition<'a>(node: Node<'_>, source: &'a str) -> Option<(&'a str, DefinitionKind)> {
    match node.kind() {
        "class_definition" | "function_definition" | "decorated_definition" => {
            let declaration = syntax::declaration(node)?;
            let name = syntax::field(declaration, "name")?;
            let kind = declaration_kind(node, declaration, source)?;
            Some((syntax::text(name, source), kind))
        }
        "expression_statement" => {
            let name = syntax::text(module_binding_name(node, source)?, source);
            (name != "__all__").then_some((name, DefinitionKind::Other))
        }
        _ => None,
    }
}

enum DefinitionKind {
    Overload,
    Function,
    Other,
}

fn declaration_kind(node: Node<'_>, declaration: Node<'_>, source: &str) -> Option<DefinitionKind> {
    if declaration.kind() != "function_definition" {
        return Some(DefinitionKind::Other);
    }
    if syntax::decorators(node)
        .iter()
        .any(|decorator| is_property_decorator(*decorator, source))
    {
        return None;
    }
    let overloaded = syntax::decorators(node).iter().any(|decorator| {
        ["overload", "typing.overload", "typing_extensions.overload"]
            .contains(&decorator_name(*decorator, source))
    });
    Some(if overloaded {
        DefinitionKind::Overload
    } else {
        DefinitionKind::Function
    })
}

fn decorator_name<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    syntax::text(node, source).trim().trim_start_matches('@')
}

fn is_property_decorator(node: Node<'_>, source: &str) -> bool {
    let name = decorator_name(node, source);
    ["property", "builtins.property"].contains(&name) || name.ends_with(".setter")
}

struct ModuleDefinitionCounts<'tree> {
    function_count: usize,
    other_definition_count: usize,
    overloaded: bool,
    first_node: Node<'tree>,
}

impl<'tree> ModuleDefinitionCounts<'tree> {
    fn record(&mut self, kind: DefinitionKind) {
        match kind {
            DefinitionKind::Overload => self.overloaded = true,
            DefinitionKind::Function => self.function_count += 1,
            DefinitionKind::Other => self.other_definition_count += 1,
        }
    }

    fn collision(self) -> Option<ModuleDefinitionCollision<'tree>> {
        let duplicate_functions = self.function_count > 1;
        let conflicting_non_function = self.other_definition_count > 0
            && (self.function_count > 0 || self.other_definition_count > 1);
        (duplicate_functions || conflicting_non_function).then_some(ModuleDefinitionCollision {
            node: self.first_node,
            overload_noncallable: self.overloaded && self.other_definition_count > 0,
        })
    }
}

pub(super) struct ModuleDefinitionCollision<'tree> {
    pub(super) node: Node<'tree>,
    pub(super) overload_noncallable: bool,
}

enum AliasKind {
    Type,
    Import,
}

impl AliasKind {
    fn unsupported_name(&self, name: &str) -> String {
        let label = match self {
            Self::Type => "type alias name",
            Self::Import => "import alias",
        };
        format!("{label} '{name}' is outside the supported identifier subset")
    }

    fn conflict(&self, name: &str, previous: &str, target: &str) -> String {
        match self {
            Self::Type => format!(
                "type alias '{name}' has conflicting definitions; the first binding was retained"
            ),
            Self::Import => format!(
                "alias '{name}' names both '{previous}' and '{target}'; the first binding was retained"
            ),
        }
    }
}

fn insert_alias(
    aliases: &mut BTreeMap<String, String>,
    name: &str,
    target: &str,
    diagnostics: &mut StubDiagnostics,
    path: &str,
    node: Node<'_>,
    kind: AliasKind,
) {
    if !is_identifier(name) {
        let (line, column) = syntax::location(node);
        diagnostics.push(StubDiagnostic::new(
            "unsupported_alias_name",
            kind.unsupported_name(name),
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
                kind.conflict(name, previous, target),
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
        if let Some(binding) = imported_child_binding(node, child, source) {
            bindings.insert(binding.to_owned());
        }
    }
    bindings
}

/// Returns the local name one imported item of `statement` binds, if any.
fn imported_child_binding<'a>(
    statement: Node<'_>,
    child: Node<'_>,
    source: &'a str,
) -> Option<&'a str> {
    let binding = match child.kind() {
        "wildcard_import" => "*",
        // The grammar requires a single identifier alias here.
        "aliased_import" => syntax::field(child, "alias")
            .or_else(|| syntax::field(child, "name"))
            .map_or("", |name| syntax::text(name, source)),
        "dotted_name" => {
            let name = syntax::text(child, source);
            if statement.kind() == "import_statement" {
                name.split('.').next().unwrap_or(name)
            } else {
                name.rsplit('.').next().unwrap_or(name)
            }
        }
        _ => "",
    };
    (!binding.is_empty()).then_some(binding)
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
    let mut collector = ImportCollector {
        source,
        context,
        imports,
        module_aliases,
        diagnostics,
        path,
    };
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "class_definition" | "decorated_definition" | "function_definition" => {}
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, collector.context.profile) {
                    pending.push(body);
                }
            }
            _ => {
                collector.collect_statement(node);
                pending.extend(syntax::named_children(node).into_iter().rev());
            }
        }
    }
}

struct ImportCollector<'a> {
    source: &'a str,
    context: ImportContext<'a>,
    imports: &'a mut BTreeMap<String, String>,
    module_aliases: &'a mut BTreeSet<String>,
    diagnostics: &'a mut StubDiagnostics,
    path: &'a str,
}

impl ImportCollector<'_> {
    fn collect_statement(&mut self, node: Node<'_>) {
        match node.kind() {
            "import_from_statement" => self.collect_from(node),
            "import_statement" => {
                for child in syntax::named_children(node) {
                    self.collect_plain_item(child);
                }
            }
            _ => {}
        }
    }

    fn collect_from(&mut self, node: Node<'_>) {
        let module_node = syntax::field(node, "module_name");
        let imported_names = import_items(node, module_node);
        self.diagnose_star_import(&imported_names);
        let from = module_node.map_or("", |node| syntax::text(node, self.source).trim());
        if [
            "typing",
            "typing_extensions",
            "collections.abc",
            "collections",
            "enum",
            "sys",
            "os",
        ]
        .contains(&from)
        {
            for child in imported_names {
                self.collect_builtin_item(child, from);
            }
            return;
        }
        let base = super::acquire::resolve_relative_import(
            self.context.module,
            self.context.package,
            from,
        );
        if let Some(base) = base {
            for child in imported_names {
                self.collect_qualified_item(child, &base);
            }
        } else {
            self.diagnostics.push(StubDiagnostic::new(
                "unresolved_import",
                format!(
                    "cannot resolve import {from:?} from module {}",
                    self.context.module
                ),
                Some(self.path.to_owned()),
                Some(syntax::location(node).0),
                Some(syntax::location(node).1),
            ));
        }
    }

    fn diagnose_star_import(&mut self, imported_names: &[Node<'_>]) {
        if let Some(wildcard) = imported_names
            .iter()
            .copied()
            .find(|child| child.kind() == "wildcard_import")
        {
            let (line, column) = syntax::location(wildcard);
            self.diagnostics.push(StubDiagnostic::new(
                "unsupported_star_import",
                "star imports are not represented by static stub acquisition",
                Some(self.path.to_owned()),
                Some(line),
                Some(column),
            ));
        }
    }

    fn collect_builtin_item(&mut self, child: Node<'_>, from: &str) {
        match child.kind() {
            "aliased_import" => {
                let (name, alias) = import_name_and_alias(child, self.source);
                if is_identifier(name) && is_identifier(alias) {
                    // Renamed typing imports retain their identity so a local class
                    // cannot capture the annotation when inherited methods are copied.
                    let origin = builtin_import_origin(from, name, alias);
                    self.insert(alias, &origin, child);
                }
            }
            "dotted_name" => {
                let name = syntax::text(child, self.source);
                self.insert(name, name, child);
            }
            _ => {}
        }
    }

    fn collect_qualified_item(&mut self, child: Node<'_>, base: &str) {
        let (name, alias) = match child.kind() {
            "aliased_import" => import_name_and_alias(child, self.source),
            "dotted_name" => {
                let name = syntax::text(child, self.source);
                (name, name)
            }
            _ => return,
        };
        self.insert(alias, &format!("{base}.{name}"), child);
    }

    fn collect_plain_item(&mut self, child: Node<'_>) {
        let (alias, origin) = match child.kind() {
            "aliased_import" => {
                let name =
                    syntax::field(child, "name").map_or("", |name| syntax::text(name, self.source));
                let alias = syntax::field(child, "alias").map_or_else(
                    || name.split('.').next().unwrap_or(name),
                    |alias| syntax::text(alias, self.source),
                );
                (alias, name)
            }
            "dotted_name" => {
                let name = syntax::text(child, self.source);
                let alias = name.split('.').next().unwrap_or(name);
                (alias, alias)
            }
            _ => return,
        };
        self.insert(alias, origin, child);
        self.module_aliases.insert(alias.to_owned());
    }

    fn insert(&mut self, alias: &str, origin: &str, node: Node<'_>) {
        insert_alias(
            self.imports,
            alias,
            origin,
            self.diagnostics,
            self.path,
            node,
            AliasKind::Import,
        );
    }
}

fn import_name_and_alias<'a>(child: Node<'_>, source: &'a str) -> (&'a str, &'a str) {
    let name = syntax::field(child, "name").map_or("", |name| syntax::text(name, source));
    let alias = syntax::field(child, "alias").map_or(name, |alias| syntax::text(alias, source));
    (name, alias)
}

fn builtin_import_origin(from: &str, name: &str, alias: &str) -> String {
    if ["typing", "typing_extensions"].contains(&from) && alias != name {
        format!("{from}.{name}")
    } else {
        name.to_owned()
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
