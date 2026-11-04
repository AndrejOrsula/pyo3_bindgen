//! Static evaluation of `sys.platform`, `sys.version_info`, and `TYPE_CHECKING` guards.

use super::super::{StubTargetProfile, syntax};
use tree_sitter::Node;

pub(in crate::stub) fn selected_branch<'tree>(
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

pub(super) fn evaluate_guard(
    node: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<bool> {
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
