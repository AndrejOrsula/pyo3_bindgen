//! Statement-level lowering: suites, guards, declarations, assignments, and docstrings.

use super::super::{StubDiagnostic, StubFailure, attributes, syntax};
use super::ModuleContext;
use super::guards::{evaluate_guard, selected_branch};
use crate::PropertyIr;
use std::collections::BTreeSet;
use tree_sitter::Node;

impl ModuleContext<'_> {
    pub(super) fn lower_suite(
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

    pub(super) fn property_from_assignment(&mut self, statement: Node<'_>) -> Option<PropertyIr> {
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

    pub(super) fn unsupported(&mut self, node: Node<'_>, code: &str, message: &str) {
        let (line, column) = syntax::location(node);
        self.diagnostics.push(StubDiagnostic::new(
            code,
            message,
            Some(self.path.to_owned()),
            Some(line),
            Some(column),
        ));
    }

    pub(super) fn docstring(&mut self, node: Node<'_>) -> Option<String> {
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
