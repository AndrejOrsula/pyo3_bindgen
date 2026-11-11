//! Static evaluation of `sys.platform`, `sys.version_info`, and `TYPE_CHECKING` guards.

use super::super::{StubTargetProfile, syntax};
use std::cmp::Ordering;
use tree_sitter::Node;

#[cfg(test)]
mod tests;

pub(in crate::stub) fn selected_branch<'tree>(
    statement: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<Node<'tree>> {
    if evaluate_guard(syntax::field(statement, "condition")?, source, profile)? {
        return syntax::field(statement, "consequence");
    }
    for alternative in syntax::named_children(statement) {
        if let AlternativeSelection::Selected(body) =
            select_alternative(alternative, source, profile)?
        {
            return Some(body);
        }
    }
    None
}

enum AlternativeSelection<'tree> {
    Continue,
    Selected(Node<'tree>),
}

/// `None` stops selection for an unknown guard or missing selected body.
fn select_alternative<'tree>(
    alternative: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<AlternativeSelection<'tree>> {
    match alternative.kind() {
        "elif_clause" => {
            let condition = syntax::field(alternative, "condition")?;
            if evaluate_guard(condition, source, profile)? {
                return syntax::field(alternative, "consequence")
                    .map(AlternativeSelection::Selected);
            }
            Some(AlternativeSelection::Continue)
        }
        "else_clause" => syntax::field(alternative, "body").map(AlternativeSelection::Selected),
        _ => Some(AlternativeSelection::Continue),
    }
}

pub(super) fn evaluate_guard(
    node: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<bool> {
    let spelling = syntax::text(node, source).trim();
    match node.kind() {
        "true" | "false" => Some(node.kind() == "true"),
        "identifier" => (spelling == "TYPE_CHECKING").then_some(true),
        "attribute" => (spelling == "typing.TYPE_CHECKING").then_some(true),
        "not_operator" => {
            evaluate_guard_field(node, "argument", source, profile).map(|value| !value)
        }
        "boolean_operator" => evaluate_boolean(node, source, profile),
        "comparison_operator" => compare_guard(node, source, profile),
        "parenthesized_expression" => syntax::named_children(node)
            .first()
            .copied()
            .and_then(|inner| evaluate_guard(inner, source, profile)),
        _ => None,
    }
}

fn evaluate_guard_field(
    node: Node<'_>,
    field: &str,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<bool> {
    evaluate_guard(syntax::field(node, field)?, source, profile)
}

fn evaluate_boolean(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let left = evaluate_guard_field(node, "left", source, profile)?;
    let right = evaluate_guard_field(node, "right", source, profile)?;
    let operator = syntax::field(node, "operator").map_or("", |node| syntax::text(node, source));
    match operator {
        "and" => Some(left && right),
        "or" => Some(left || right),
        _ => None,
    }
}

fn compare_guard(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let children = syntax::named_children(node);
    if children.len() != 2 {
        return None;
    }
    let left = syntax::text(children[0], source).trim();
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
        return compare_order(operator, &profile.platform, &expected);
    }
    if left == "sys.version_info" {
        let ordering = order_version_info(children[1], source, profile)?;
        return compare_order(operator, &ordering, &Ordering::Equal);
    }
    None
}

fn compare_order<T: Ord>(operator: &str, left: &T, right: &T) -> Option<bool> {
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

/// Orders the five-component `sys.version_info` against a tuple literal as Python does.
///
/// The target profile knows only major and minor, so a tuple that reaches a third component
/// without a difference has no answer. A tuple that ends sooner is a proper prefix of the
/// runtime value, which therefore orders after it.
fn order_version_info(
    tuple: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<Ordering> {
    if tuple.kind() != "tuple" {
        return None;
    }
    let target = [profile.python_major, profile.python_minor].map(u64::from);
    let components = syntax::named_children(tuple);
    let components = components.iter().filter(|component| !component.is_extra());
    for (index, component) in components.enumerate() {
        let known = target.get(index)?;
        let ordering = known.cmp(&parse_integer(*component, source)?);
        if ordering.is_ne() {
            return Some(ordering);
        }
    }
    Some(Ordering::Greater)
}

fn parse_integer(node: Node<'_>, source: &str) -> Option<u64> {
    (node.kind() == "integer")
        .then(|| syntax::text(node, source).parse().ok())
        .flatten()
}

fn parse_string_value(node: Node<'_>, source: &str) -> Option<String> {
    matches!(node.kind(), "string" | "concatenated_string")
        .then(|| syntax::decode_annotation_checked(node, source))
        .flatten()
}
