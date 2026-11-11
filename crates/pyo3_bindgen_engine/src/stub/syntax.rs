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

/// Whether `name` is one ASCII Python identifier: `_` or a letter, then `_`, letters or
/// digits. Non-ASCII (PEP 3131) identifiers are outside the supported subset.
pub(super) fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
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
    let (prefix, body) = split_string_literal(raw)?;
    match prefix {
        "" | "u" | "U" => decode_escapes(body),
        "r" | "R" => Some(body.to_owned()),
        _ => None,
    }
}

/// Split a literal into its prefix and the body between matching delimiters.
fn split_string_literal(raw: &str) -> Option<(&str, &str)> {
    let quote_start = raw.find(['\'', '"'])?;
    let (prefix, quoted) = raw.split_at(quote_start);
    let delimiter = ["'''", "\"\"\"", "'", "\""]
        .into_iter()
        .find(|delimiter| quoted.starts_with(delimiter))?;
    let body = quoted.strip_prefix(delimiter)?.strip_suffix(delimiter)?;
    Some((prefix, body))
}

/// Escapes whose decoded character is fixed.
const SIMPLE_ESCAPES: [(char, char); 10] = [
    ('\\', '\\'),
    ('\'', '\''),
    ('"', '"'),
    ('a', '\u{0007}'),
    ('b', '\u{0008}'),
    ('f', '\u{000c}'),
    ('n', '\n'),
    ('r', '\r'),
    ('t', '\t'),
    ('v', '\u{000b}'),
];

/// Escapes followed by a fixed number of hexadecimal digits.
const HEX_ESCAPES: [(char, usize); 3] = [('x', 2), ('u', 4), ('U', 8)];

fn decode_escapes(body: &str) -> Option<String> {
    let mut result = String::with_capacity(body.len());
    let chars = body.chars().collect::<Vec<_>>();
    let mut rest = chars.as_slice();
    while let Some((&character, tail)) = rest.split_first() {
        rest = if character == '\\' {
            decode_escape(tail, &mut result)?
        } else {
            result.push(character);
            tail
        };
    }
    Some(result)
}

/// Decode the escape after a backslash and return the characters that follow it.
fn decode_escape<'a>(after_backslash: &'a [char], result: &mut String) -> Option<&'a [char]> {
    let (&escaped, rest) = after_backslash.split_first()?;
    if let Some(&(_, character)) = SIMPLE_ESCAPES.iter().find(|(name, _)| *name == escaped) {
        result.push(character);
        return Some(rest);
    }
    if let Some(&(_, width)) = HEX_ESCAPES.iter().find(|(name, _)| *name == escaped) {
        return hex_escape(rest, width, result);
    }
    match escaped {
        '\n' => Some(rest),
        '\r' => Some(rest.strip_prefix(&['\n']).unwrap_or(rest)),
        'N' => named_escape(rest, result),
        '0'..='7' => octal_escape(escaped, rest, result),
        other => {
            result.push('\\');
            result.push(other);
            Some(rest)
        }
    }
}

fn hex_escape<'a>(rest: &'a [char], width: usize, result: &mut String) -> Option<&'a [char]> {
    let (digits, rest) = rest.split_at_checked(width)?;
    let number = digits.iter().try_fold(0u32, |value, digit| {
        value.checked_mul(16)?.checked_add(digit.to_digit(16)?)
    })?;
    result.push(char::from_u32(number)?);
    Some(rest)
}

fn named_escape<'a>(rest: &'a [char], result: &mut String) -> Option<&'a [char]> {
    let rest = rest.strip_prefix(&['{'])?;
    let (name, rest) = rest.split_at(rest.iter().position(|character| *character == '}')?);
    result.push(ascii_character_named(&name.iter().collect::<String>())?);
    Some(&rest[1..])
}

/// Decode up to three octal digits, the first already consumed.
fn octal_escape<'a>(first: char, mut rest: &'a [char], result: &mut String) -> Option<&'a [char]> {
    let mut value = first.to_digit(8)?;
    for _ in 0..2 {
        let Some((digit, tail)) = rest
            .split_first()
            .and_then(|(digit, tail)| Some((digit.to_digit(8)?, tail)))
        else {
            break;
        };
        value = value * 8 + digit;
        rest = tail;
    }
    result.push(char::from_u32(value)?);
    Some(rest)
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
            r"'\N{}'",
        ] {
            assert_eq!(decode_string_literal(literal), None, "{literal}");
        }
    }

    #[test]
    fn delimiters_and_prefixes_select_the_body() {
        for (literal, expected) in [
            ("'a'", Some("a")),
            ("\"a\"", Some("a")),
            ("''", Some("")),
            ("'''a'b'''", Some("a'b")),
            ("\"\"\"a\"\"\"", Some("a")),
            ("''''''", Some("")),
            ("u'''a'''", Some("a")),
            (r#"r"""\n""""#, Some(r"\n")),
            ("b'''a'''", None),
            ("u'a'", Some("a")),
            ("U'a'", Some("a")),
            (r"r'\n'", Some(r"\n")),
            (r"R'\n'", Some(r"\n")),
            ("b'a'", None),
            ("f'a'", None),
            ("rb'a'", None),
            ("'a\"", None),
            ("'''a'", None),
            ("'''a''", None),
            ("'''a'x'", None),
            ("plain", None),
            ("'", None),
        ] {
            assert_eq!(
                decode_string_literal(literal).as_deref(),
                expected,
                "{literal}"
            );
        }
    }

    #[test]
    fn truncated_triple_quotes_fail_without_panicking() {
        for literal in ["'''", "''''", "\"\"\"\"\""] {
            assert_eq!(decode_string_literal(literal), None, "{literal}");
        }
    }

    #[test]
    fn simple_escapes_decode_and_unknown_escapes_stay_verbatim() {
        assert_eq!(
            decode_string_literal(r#"'\\\'\"\a\b\f\n\r\t\v'"#).as_deref(),
            Some("\\'\"\u{7}\u{8}\u{c}\n\r\t\u{b}")
        );
        assert_eq!(decode_string_literal(r"'\q\z'").as_deref(), Some(r"\q\z"));
        assert_eq!(
            decode_string_literal("'a\\\nb\\\r\nc\\\rd'").as_deref(),
            Some("abcd")
        );
        assert_eq!(decode_string_literal(r"'a\'").as_deref(), None);
    }

    #[test]
    fn numeric_escapes_decode_exact_widths() {
        for (literal, expected) in [
            (r"'\x41\x4a'", Some("AJ")),
            (r"'\x4a1'", Some("J1")),
            (r"'\u0041'", Some("A")),
            (r"'\U0001F600'", Some("\u{1F600}")),
            (r"'\x4'", None),
            (r"'\xZZ'", None),
            (r"'\u004'", None),
            (r"'\UFFFFFFFF'", None),
            (r"'\ud800'", None),
            (r"'\101'", Some("A")),
            (r"'\0'", Some("\0")),
            (r"'\1018'", Some("A8")),
            (r"'\12x'", Some("\nx")),
            (r"'\7z'", Some("\u{7}z")),
            (r"'\777'", Some("\u{1ff}")),
            (r"'\8'", Some(r"\8")),
        ] {
            assert_eq!(
                decode_string_literal(literal).as_deref(),
                expected,
                "{literal}"
            );
        }
    }
}
