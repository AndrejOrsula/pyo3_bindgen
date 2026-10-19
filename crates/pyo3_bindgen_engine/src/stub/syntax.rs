use super::StubFailure;
use tree_sitter::{Node, Parser, Tree};

pub(super) struct ParsedStub {
    pub(super) source: String,
    pub(super) tree: Tree,
}

impl ParsedStub {
    pub(super) fn parse(
        path: &str,
        source: String,
        max_nodes: usize,
        max_nesting: usize,
    ) -> Result<Self, StubFailure> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_python::LANGUAGE.into())
            .map_err(|error| {
                StubFailure::Serialization(format!("Python grammar unavailable: {error}"))
            })?;
        let tree = parser.parse(&source, None).ok_or_else(|| {
            StubFailure::Serialization("Tree-sitter cancelled parsing".to_owned())
        })?;
        let root = tree.root_node();
        validate_tree_limits(path, root, max_nodes, max_nesting)?;
        if root.has_error() {
            let error = first_error_node(root).unwrap_or(root);
            let start = error.start_position();
            return Err(StubFailure::MalformedSyntax {
                path: path.to_owned(),
                line: start.row + 1,
                column: start.column + 1,
            });
        }
        validate_nonempty_suites(path, root)?;
        Ok(Self { source, tree })
    }

    pub(super) fn root(&self) -> Node<'_> {
        self.tree.root_node()
    }
}

fn validate_nonempty_suites(path: &str, root: Node<'_>) -> Result<(), StubFailure> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let suite = match node.kind() {
            "class_definition" | "function_definition" | "else_clause" => field(node, "body"),
            "if_statement" | "elif_clause" => field(node, "consequence"),
            _ => None,
        };
        if matches!(
            node.kind(),
            "class_definition"
                | "function_definition"
                | "if_statement"
                | "elif_clause"
                | "else_clause"
        ) && !suite.is_some_and(has_suite_statement)
        {
            let start = node.start_position();
            return Err(StubFailure::MalformedSyntax {
                path: path.to_owned(),
                line: start.row + 1,
                column: start.column + 1,
            });
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = u32::try_from(index)
                .ok()
                .and_then(|index| node.child(index))
            {
                pending.push(child);
            }
        }
    }
    Ok(())
}

fn has_suite_statement(suite: Node<'_>) -> bool {
    (0..suite.named_child_count()).any(|index| {
        u32::try_from(index)
            .ok()
            .and_then(|index| suite.named_child(index))
            .is_some_and(|child| child.kind() != "comment" && !child.is_extra())
    })
}

fn first_error_node(root: Node<'_>) -> Option<Node<'_>> {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.is_error() || node.is_missing() {
            return Some(node);
        }
        for index in (0..node.child_count()).rev() {
            if let Some(child) = u32::try_from(index)
                .ok()
                .and_then(|index| node.child(index))
            {
                pending.push(child);
            }
        }
    }
    None
}

fn validate_tree_limits(
    path: &str,
    root: Node<'_>,
    max_nodes: usize,
    max_nesting: usize,
) -> Result<(), StubFailure> {
    let mut pending = vec![(root, 0usize)];
    let mut nodes = 0usize;
    while let Some((node, depth)) = pending.pop() {
        nodes = nodes
            .checked_add(1)
            .ok_or_else(|| StubFailure::Limit("syntax node count overflow".to_owned()))?;
        if nodes > max_nodes {
            return Err(StubFailure::Limit(format!(
                "'{path}' contains more than {max_nodes} syntax nodes"
            )));
        }
        if depth > max_nesting {
            return Err(StubFailure::Limit(format!(
                "'{path}' exceeds nesting depth {max_nesting}"
            )));
        }
        let next_depth = depth
            .checked_add(1)
            .ok_or_else(|| StubFailure::Limit("syntax nesting depth overflow".to_owned()))?;
        for index in (0..node.child_count()).rev() {
            if let Some(child) = u32::try_from(index)
                .ok()
                .and_then(|index| node.child(index))
            {
                pending.push((child, next_depth));
            }
        }
    }
    Ok(())
}

pub(super) fn named_children(node: Node<'_>) -> Vec<Node<'_>> {
    (0..node.named_child_count())
        .filter_map(|index| {
            u32::try_from(index)
                .ok()
                .and_then(|index| node.named_child(index))
        })
        .collect()
}

pub(super) fn field<'a>(node: Node<'a>, name: &str) -> Option<Node<'a>> {
    node.child_by_field_name(name)
}

pub(super) fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

pub(super) fn location(node: Node<'_>) -> (usize, usize) {
    let position = node.start_position();
    (position.row + 1, position.column + 1)
}

pub(super) fn declaration(node: Node<'_>) -> Option<Node<'_>> {
    if node.kind() == "decorated_definition" {
        field(node, "definition")
    } else {
        Some(node)
    }
}

pub(super) fn decorators(node: Node<'_>) -> Vec<Node<'_>> {
    if node.kind() != "decorated_definition" {
        return Vec::new();
    }
    named_children(node)
        .into_iter()
        .filter(|child| child.kind() == "decorator")
        .collect()
}

pub(super) fn decode_annotation_checked(node: Node<'_>, source: &str) -> Option<String> {
    let raw = text(node, source).trim();
    if node.kind() == "type" {
        let children = named_children(node);
        if children.len() == 1 && matches!(children[0].kind(), "string" | "concatenated_string") {
            return decode_annotation_checked(children[0], source);
        }
    }
    if node.kind() == "concatenated_string" {
        let strings = named_children(node);
        if !strings.is_empty() && strings.iter().all(|child| child.kind() == "string") {
            return strings
                .into_iter()
                .try_fold(String::new(), |mut result, child| {
                    result.push_str(&decode_string_literal(text(child, source).trim())?);
                    Some(result)
                });
        }
    }
    if node.kind() == "string" {
        decode_string_literal(raw)
    } else {
        Some(raw.to_owned())
    }
}

/// Resolve a `\N{...}` character name within printable ASCII, the only range a
/// typing qualifier or builtin type name can be spelled with.
///
/// Python matches names case-insensitively. Names outside this range, aliases, and
/// unknown names stay unresolved so the caller diagnoses the annotation instead of
/// embedding the full Unicode name table.
fn ascii_character_named(name: &str) -> Option<char> {
    const DIGITS: [&str; 10] = [
        "ZERO", "ONE", "TWO", "THREE", "FOUR", "FIVE", "SIX", "SEVEN", "EIGHT", "NINE",
    ];
    const SYMBOLS: [(&str, char); 33] = [
        ("SPACE", ' '),
        ("EXCLAMATION MARK", '!'),
        ("QUOTATION MARK", '"'),
        ("NUMBER SIGN", '#'),
        ("DOLLAR SIGN", '$'),
        ("PERCENT SIGN", '%'),
        ("AMPERSAND", '&'),
        ("APOSTROPHE", '\''),
        ("LEFT PARENTHESIS", '('),
        ("RIGHT PARENTHESIS", ')'),
        ("ASTERISK", '*'),
        ("PLUS SIGN", '+'),
        ("COMMA", ','),
        ("HYPHEN-MINUS", '-'),
        ("FULL STOP", '.'),
        ("SOLIDUS", '/'),
        ("COLON", ':'),
        ("SEMICOLON", ';'),
        ("LESS-THAN SIGN", '<'),
        ("EQUALS SIGN", '='),
        ("GREATER-THAN SIGN", '>'),
        ("QUESTION MARK", '?'),
        ("COMMERCIAL AT", '@'),
        ("LEFT SQUARE BRACKET", '['),
        ("REVERSE SOLIDUS", '\\'),
        ("RIGHT SQUARE BRACKET", ']'),
        ("CIRCUMFLEX ACCENT", '^'),
        ("LOW LINE", '_'),
        ("GRAVE ACCENT", '`'),
        ("LEFT CURLY BRACKET", '{'),
        ("VERTICAL LINE", '|'),
        ("RIGHT CURLY BRACKET", '}'),
        ("TILDE", '~'),
    ];
    let name = name.to_ascii_uppercase();
    for (prefix, lowercase) in [
        ("LATIN CAPITAL LETTER ", false),
        ("LATIN SMALL LETTER ", true),
    ] {
        if let Some(letter) = name.strip_prefix(prefix) {
            let mut letters = letter.chars();
            let (Some(letter @ 'A'..='Z'), None) = (letters.next(), letters.next()) else {
                return None;
            };
            return Some(if lowercase {
                letter.to_ascii_lowercase()
            } else {
                letter
            });
        }
    }
    if let Some(digit) = name.strip_prefix("DIGIT ") {
        let value = DIGITS.iter().position(|candidate| *candidate == digit)?;
        return char::from_digit(u32::try_from(value).ok()?, 10);
    }
    SYMBOLS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, character)| *character)
}

fn decode_string_literal(raw: &str) -> Option<String> {
    let quote_start = raw.find(['\'', '"'])?;
    let quote = raw.as_bytes()[quote_start];
    let triple = raw.as_bytes().get(quote_start + 1).copied() == Some(quote)
        && raw.as_bytes().get(quote_start + 2).copied() == Some(quote);
    let delimiter = if triple { 3 } else { 1 };
    let end = raw.len().checked_sub(delimiter)?;
    if raw.as_bytes().get(end) != Some(&quote) {
        return None;
    }
    if triple
        && (raw.as_bytes().get(end + 1) != Some(&quote)
            || raw.as_bytes().get(end + 2) != Some(&quote))
    {
        return None;
    }
    let body = &raw[quote_start + delimiter..end];
    let prefix = &raw[..quote_start];
    match prefix {
        "" | "u" | "U" => {}
        "r" | "R" => return Some(body.to_owned()),
        _ => return None,
    }
    let mut result = String::with_capacity(body.len());
    let chars = body.chars().collect::<Vec<_>>();
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        index += 1;
        if character != '\\' {
            result.push(character);
            continue;
        }
        let escaped = *chars.get(index)?;
        index += 1;
        match escaped {
            '\\' => result.push('\\'),
            '\'' => result.push('\''),
            '"' => result.push('"'),
            'a' => result.push('\u{0007}'),
            'b' => result.push('\u{0008}'),
            'f' => result.push('\u{000c}'),
            'n' => result.push('\n'),
            'r' => result.push('\r'),
            't' => result.push('\t'),
            'v' => result.push('\u{000b}'),
            '\n' => {}
            '\r' => {
                if chars.get(index) == Some(&'\n') {
                    index += 1;
                }
            }
            'x' | 'u' | 'U' => {
                let digits = match escaped {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let end = index.checked_add(digits)?;
                let number = chars
                    .get(index..end)?
                    .iter()
                    .try_fold(0u32, |value, digit| {
                        value.checked_mul(16)?.checked_add(digit.to_digit(16)?)
                    })?;
                result.push(char::from_u32(number)?);
                index = end;
            }
            'N' => {
                if chars.get(index) != Some(&'{') {
                    return None;
                }
                let name_start = index + 1;
                let name_end = name_start
                    + chars
                        .get(name_start..)?
                        .iter()
                        .position(|character| *character == '}')?;
                let name = chars.get(name_start..name_end)?.iter().collect::<String>();
                result.push(ascii_character_named(&name)?);
                index = name_end + 1;
            }
            '0'..='7' => {
                let mut value = escaped.to_digit(8)?;
                for _ in 0..2 {
                    let Some(digit) = chars.get(index).and_then(|digit| digit.to_digit(8)) else {
                        break;
                    };
                    value = value * 8 + digit;
                    index += 1;
                }
                result.push(char::from_u32(value)?);
            }
            other => {
                result.push('\\');
                result.push(other);
            }
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::decode_string_literal;

    #[test]
    fn named_escapes_decode_printable_ascii_case_insensitively() {
        assert_eq!(
            decode_string_literal(r"'\N{LATIN CAPITAL LETTER F}inal[\N{latin small letter i}nt]'")
                .as_deref(),
            Some("Final[int]")
        );
        assert_eq!(
            decode_string_literal(r"'t\N{FULL STOP}List\N{LEFT SQUARE BRACKET}\N{DIGIT SEVEN}]'")
                .as_deref(),
            Some("t.List[7]")
        );
        assert_eq!(
            decode_string_literal(r"'\N{REVERSE SOLIDUS}\N{APOSTROPHE}\N{tilde}'").as_deref(),
            Some("\\'~")
        );
        assert_eq!(
            decode_string_literal(r"r'\N{SPACE}'").as_deref(),
            Some(r"\N{SPACE}")
        );
    }

    #[test]
    fn unresolved_named_escapes_fail_decoding() {
        for literal in [
            r"'\N{NO SUCH UNICODE CHARACTER}'",
            r"'\N{GREEK SMALL LETTER ALPHA}'",
            r"'\N{LATIN CAPITAL LETTER AE}'",
            r"'\N{SP}'",
            r"'\N{ SPACE}'",
            r"'\N{SPACE'",
            r"'\NSPACE'",
            r"'\N'",
        ] {
            assert_eq!(decode_string_literal(literal), None, "{literal}");
        }
    }
}
