//! Class declaration lowering.

use super::super::{StubDiagnostic, syntax};
use super::annotations::{canonical_name, is_identifier};
use super::bindings::imported_binding_names;
use super::functions::DecoratorSet;
use super::{ClassFacts, ModuleContext, retain_later};
use crate::{ClassIr, FunctionIr, PropertyIr};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

#[cfg(test)]
mod tests;

#[derive(Default)]
struct ClassMembers {
    properties: BTreeMap<String, PropertyIr>,
    methods: Vec<FunctionIr>,
    method_slots: BTreeMap<String, usize>,
    overload_groups: BTreeMap<String, Vec<FunctionIr>>,
    noncallable_members: BTreeSet<String>,
    declared_members: BTreeSet<String>,
    opaque_members: bool,
    scoped_aliases: BTreeMap<String, Option<String>>,
}

impl ModuleContext<'_> {
    pub(super) fn lower_class(&mut self, wrapper: Node<'_>, declaration: Node<'_>) {
        let Some(class_ir) = self.class_header(declaration) else {
            return;
        };
        let mut members = ClassMembers::default();
        if let Some(body) = syntax::field(declaration, "body") {
            for item in syntax::named_children(body) {
                self.lower_class_member(item, &class_ir.name, &mut members);
            }
        }
        self.finish_class(wrapper, class_ir, members);
    }

    fn class_header(&mut self, declaration: Node<'_>) -> Option<ClassIr> {
        let Some(name_node) = syntax::field(declaration, "name") else {
            self.unsupported(declaration, "invalid_class", "class name is missing");
            return None;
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
        let bases = self.class_bases(declaration);
        let docstring = syntax::field(declaration, "body").and_then(|body| self.docstring(body));
        Some(ClassIr {
            name: path,
            base_classes: bases,
            docstring,
            methods: Vec::new(),
            properties: Vec::new(),
        })
    }

    fn class_bases(&mut self, declaration: Node<'_>) -> Vec<String> {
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
        bases
    }

    fn lower_class_member(&mut self, item: Node<'_>, path: &str, members: &mut ClassMembers) {
        match item.kind() {
            "decorated_definition" | "function_definition" => {
                self.lower_class_callable(item, path, members);
            }
            "expression_statement" => self.lower_class_expression(item, members),
            "pass_statement" => {}
            "import_from_statement" | "import_statement" => self.lower_class_import(item, members),
            "type_alias_statement" => self.lower_class_type_alias(item, members),
            "if_statement" => {
                members.opaque_members = true;
                self.unsupported(
                    item,
                    "conditional_class_member",
                    "conditional class members are not represented",
                );
            }
            "class_definition" => self.lower_nested_class(item, members),
            _ => {
                members.opaque_members = true;
                self.unsupported(
                    item,
                    "unsupported_class_member",
                    "unsupported class member is omitted",
                );
            }
        }
    }

    fn lower_class_callable(&mut self, item: Node<'_>, path: &str, members: &mut ClassMembers) {
        let function = syntax::declaration(item).unwrap_or(item);
        if let Some(member_name) = syntax::field(function, "name") {
            members
                .declared_members
                .insert(syntax::text(member_name, self.source).to_owned());
        }
        let (decorators, unsupported) = self.parse_decorators(item);
        if unsupported {
            self.unsupported(
                item,
                "unsupported_decorator",
                "unsupported decorator semantics are omitted",
            );
            return;
        }
        if function.kind() != "function_definition" {
            self.unsupported(
                item,
                "unsupported_declaration",
                "class member declaration is unsupported",
            );
            return;
        }
        self.lower_class_function(item, function, path, &decorators, members);
    }

    fn lower_class_function(
        &mut self,
        item: Node<'_>,
        function: Node<'_>,
        path: &str,
        decorators: &DecoratorSet,
        members: &mut ClassMembers,
    ) {
        if decorators.overload {
            if let Some(ir) = self.parse_function(
                function,
                Some(path),
                decorators.method_kind(function, self.source),
            ) {
                members
                    .overload_groups
                    .entry(ir.name.clone())
                    .or_default()
                    .push(ir);
            }
            return;
        }
        if decorators.property {
            if let Some(property) = self.property_from_function(function, path, true) {
                members.properties.insert(property.name.clone(), property);
            }
            return;
        }
        if let Some(property_name) = decorators.setter.as_deref() {
            members.declared_members.insert(property_name.to_owned());
            self.lower_class_setter(item, function, path, property_name, members);
            return;
        }
        self.lower_class_method(item, function, path, decorators, members);
    }

    fn lower_class_setter(
        &mut self,
        item: Node<'_>,
        function: Node<'_>,
        path: &str,
        property_name: &str,
        members: &mut ClassMembers,
    ) {
        if let Some(setter) = self.setter_from_function(function, path) {
            if let Some(property) = members.properties.get_mut(property_name) {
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
    }

    fn lower_class_method(
        &mut self,
        item: Node<'_>,
        function: Node<'_>,
        path: &str,
        decorators: &DecoratorSet,
        members: &mut ClassMembers,
    ) {
        if let Some(method) = self.parse_function(
            function,
            Some(path),
            decorators.method_kind(function, self.source),
        ) {
            if retain_later(
                &mut members.methods,
                &mut members.method_slots,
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

    fn lower_class_expression(&mut self, item: Node<'_>, members: &mut ClassMembers) {
        if syntax::text(item, self.source).trim() == "..." {
            return;
        }
        let assignment = syntax::named_children(item)
            .into_iter()
            .find(|node| node.kind() == "assignment");
        if let Some(name) = assignment
            .and_then(|assignment| syntax::field(assignment, "left"))
            .filter(|name| name.kind() == "identifier")
        {
            let name = syntax::text(name, self.source).to_owned();
            members.noncallable_members.insert(name.clone());
            members.declared_members.insert(name);
        }
        let is_type_alias = syntax::named_children(item)
            .into_iter()
            .find(|node| node.kind() == "assignment")
            .and_then(|assignment| syntax::field(assignment, "type"))
            .is_some_and(|annotation| syntax::text(annotation, self.source).contains("TypeAlias"));
        if is_type_alias {
            self.mask_class_type_alias(item, members);
            self.unsupported(
                item,
                "unsupported_type_alias_scope",
                "class-scoped TypeAlias declarations are not represented",
            );
        } else if let Some(property) = self.property_from_assignment(item) {
            members.properties.insert(property.name.clone(), property);
        } else {
            let annotated = syntax::named_children(item)
                .into_iter()
                .find(|node| node.kind() == "assignment")
                .is_some_and(|assignment| syntax::field(assignment, "type").is_some());
            if !annotated {
                self.unsupported(
                    item,
                    "unsupported_class_member",
                    "class-level assignment without an annotation is omitted",
                );
            }
        }
    }

    fn mask_class_type_alias(&mut self, item: Node<'_>, members: &mut ClassMembers) {
        if let Some(assignment) = syntax::named_children(item)
            .into_iter()
            .find(|node| node.kind() == "assignment")
        {
            if let Some(name) =
                syntax::field(assignment, "left").filter(|name| name.kind() == "identifier")
            {
                let name = syntax::text(name, self.source).to_owned();
                members.noncallable_members.insert(name.clone());
                members.declared_members.insert(name.clone());
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    members.scoped_aliases.entry(name.clone())
                {
                    let previous = self.aliases.insert(name, "Any".to_owned());
                    entry.insert(previous);
                }
            }
        }
    }

    fn lower_class_import(&mut self, item: Node<'_>, members: &mut ClassMembers) {
        let names = imported_binding_names(item, self.source);
        members.declared_members.extend(names.iter().cloned());
        members.noncallable_members.extend(names);
        self.unsupported(
            item,
            "unsupported_class_member",
            "class-scoped imports are not represented",
        );
    }

    fn lower_class_type_alias(&mut self, item: Node<'_>, members: &mut ClassMembers) {
        if let Some(name) = syntax::named_children(item).first() {
            let name = syntax::text(*name, self.source).to_owned();
            members.declared_members.insert(name.clone());
            members.noncallable_members.insert(name);
        }
        self.unsupported(
            item,
            "unsupported_type_alias_scope",
            "class-scoped type alias declarations are not represented",
        );
    }

    fn lower_nested_class(&mut self, item: Node<'_>, members: &mut ClassMembers) {
        if let Some(name) = syntax::field(item, "name") {
            let name = syntax::text(name, self.source).to_owned();
            members.declared_members.insert(name.clone());
            members.noncallable_members.insert(name);
        }
        self.unsupported(item, "nested_class", "nested classes are not represented");
    }

    fn remove_class_overload_collisions(&mut self, path: &str, members: &mut ClassMembers) {
        let class_prefix = format!("{path}.");
        let colliding_groups = members
            .overload_groups
            .keys()
            .filter_map(|group_path| {
                let member = group_path.strip_prefix(&class_prefix)?;
                (members.noncallable_members.contains(member)
                    || members.properties.contains_key(member))
                .then(|| group_path.clone())
            })
            .collect::<Vec<_>>();
        for group_path in colliding_groups {
            members.overload_groups.remove(&group_path);
            self.diagnostics.push(StubDiagnostic::new(
                "overload_noncallable_collision",
                "class overload group conflicts with a property, attribute, import, or type alias; the group was omitted",
                Some(self.path.to_owned()),
                None,
                None,
            ));
        }
    }

    fn remove_class_member_collisions(
        &mut self,
        wrapper: Node<'_>,
        path: &str,
        members: &mut ClassMembers,
    ) {
        let method_names = members
            .methods
            .iter()
            .map(|method| method.name.as_str())
            .collect::<BTreeSet<_>>();
        let colliding_members = members
            .properties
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
        members
            .methods
            .retain(|method| !colliding_paths.contains(&method.name));
        for member in colliding_members {
            members.properties.remove(&member);
            self.unsupported(
                wrapper,
                "class_member_collision",
                "method and property declarations share a name; the ambiguous member was omitted",
            );
        }
    }

    fn finish_class(
        &mut self,
        wrapper: Node<'_>,
        mut class_ir: ClassIr,
        mut members: ClassMembers,
    ) {
        let path = class_ir.name.clone();
        self.remove_class_overload_collisions(&path, &mut members);
        self.remove_class_member_collisions(wrapper, &path, &mut members);
        let overloaded_paths = members
            .overload_groups
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        self.finish_overloads(members.overload_groups);
        members
            .methods
            .retain(|method| !overloaded_paths.contains(&method.name));
        class_ir.methods = members.methods;
        class_ir.properties = members.properties.into_values().collect();
        self.record_class_facts(path, members.declared_members, members.opaque_members);
        self.restore_class_aliases(members.scoped_aliases);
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

    fn record_class_facts(
        &mut self,
        path: String,
        declared_members: BTreeSet<String>,
        opaque_members: bool,
    ) {
        self.class_facts.insert(
            path,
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
    }

    fn restore_class_aliases(&mut self, scoped_aliases: BTreeMap<String, Option<String>>) {
        for (name, previous) in scoped_aliases {
            if let Some(previous) = previous {
                self.aliases.insert(name, previous);
            } else {
                self.aliases.remove(&name);
            }
        }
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
