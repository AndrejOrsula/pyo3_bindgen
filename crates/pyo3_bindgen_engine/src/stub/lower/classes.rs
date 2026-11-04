//! Class declaration lowering.

use super::super::{StubDiagnostic, syntax};
use super::annotations::{canonical_name, is_identifier};
use super::bindings::imported_binding_names;
use super::{ClassFacts, ModuleContext, retain_later};
use crate::{ClassIr, FunctionIr, PropertyIr};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

impl ModuleContext<'_> {
    pub(super) fn lower_class(&mut self, wrapper: Node<'_>, declaration: Node<'_>) {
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
