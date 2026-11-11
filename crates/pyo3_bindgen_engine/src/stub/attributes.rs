//! Static typing qualifier handling for annotated stub attributes.

use std::collections::BTreeMap;
use tree_sitter::Node;

/// The annotation node after removing imported `Final` and `ClassVar` wrappers.
pub(super) struct ClassifiedAnnotation<'tree> {
    pub(super) annotation: Node<'tree>,
    /// Present when a whole quoted forward annotation was decoded and unwrapped.
    pub(super) annotation_spelling: Option<String>,
    pub(super) readonly: bool,
}

/// Why a resolved attribute qualifier cannot be represented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InvalidQualifier {
    MissingTypeArgument,
    MalformedTypeArgument,
}

/// Remove resolved typing qualifiers while retaining ordinary names with similar spellings.
///
/// A qualifier is recognized only when its name resolves through the module's import table to
/// `typing` or `typing_extensions`. This keeps a local class named `Final` or `ClassVar`, and an
/// unimported name with either spelling, from changing attribute mutability.
pub(super) fn classify_annotation<'tree>(
    mut annotation: Node<'tree>,
    source: &str,
    imports: &BTreeMap<String, String>,
) -> Result<ClassifiedAnnotation<'tree>, InvalidQualifier> {
    let mut readonly = false;
    loop {
        annotation = transparent_type(annotation);
        if matches!(annotation.kind(), "string" | "concatenated_string") {
            let Some(decoded) = super::syntax::decode_annotation_checked(annotation, source) else {
                return Ok(ClassifiedAnnotation {
                    annotation,
                    annotation_spelling: None,
                    readonly,
                });
            };
            if let Some(unwrapped) = strip_quoted_qualifiers(&decoded, imports)? {
                return Ok(ClassifiedAnnotation {
                    annotation,
                    annotation_spelling: Some(unwrapped),
                    readonly: true,
                });
            }
            return Ok(ClassifiedAnnotation {
                annotation,
                annotation_spelling: None,
                readonly,
            });
        }
        let (spelling, argument, malformed_arguments) = qualifier_parts(annotation, source);
        if !resolved_qualifier(spelling, imports) {
            return Ok(ClassifiedAnnotation {
                annotation,
                annotation_spelling: None,
                readonly,
            });
        }
        let Some(argument) = argument else {
            return Err(InvalidQualifier::MissingTypeArgument);
        };
        if malformed_arguments
            || tuple_type_argument(argument)
            || source[argument.byte_range()].trim().is_empty()
        {
            return Err(InvalidQualifier::MalformedTypeArgument);
        }
        readonly = true;
        annotation = argument;
    }
}

fn tuple_type_argument(mut argument: Node<'_>) -> bool {
    loop {
        argument = transparent_type(argument);
        if argument.kind() == "tuple" {
            return true;
        }
        if !matches!(argument.kind(), "expression" | "parenthesized_expression") {
            return false;
        }
        let children = super::syntax::named_children(argument);
        if children.len() != 1 {
            return false;
        }
        argument = children[0];
    }
}

fn strip_quoted_qualifiers(
    mut spelling: &str,
    imports: &BTreeMap<String, String>,
) -> Result<Option<String>, InvalidQualifier> {
    let original = spelling.trim();
    spelling = original;
    let mut changed = false;
    loop {
        let (head, argument, malformed_arguments) = string_qualifier_parts(spelling);
        if !resolved_qualifier(head, imports) {
            return Ok(changed.then(|| spelling.to_owned()));
        }
        let Some(argument) = argument else {
            return Err(InvalidQualifier::MissingTypeArgument);
        };
        if malformed_arguments || argument.trim().is_empty() || argument.trim() == "()" {
            return Err(InvalidQualifier::MalformedTypeArgument);
        }
        spelling = argument.trim();
        changed = true;
    }
}

fn string_qualifier_parts(spelling: &str) -> (&str, Option<&str>, bool) {
    let spelling = spelling.trim();
    let Some(open) = spelling.find('[') else {
        return (spelling, None, false);
    };
    let Some((offset, comma)) = qualifier_end(&spelling[open..]) else {
        return (spelling[..open].trim(), None, true);
    };
    let close = open + offset;
    let argument = &spelling[open + 1..close];
    let malformed = comma || !spelling[close + 1..].trim().is_empty();
    (spelling[..open].trim(), Some(argument), malformed)
}

/// Quote and escape state shared by the two annotation scanners.
#[derive(Default)]
struct QuotedText {
    delimiter: Option<char>,
    escaped: bool,
}

impl QuotedText {
    /// Consume opening/closing quotes and everything inside them.
    fn consume(&mut self, character: char) -> bool {
        if let Some(delimiter) = self.delimiter {
            if self.escaped {
                self.escaped = false;
            } else if character == '\\' {
                self.escaped = true;
            } else if character == delimiter {
                self.delimiter = None;
            }
            return true;
        }
        if ['\'', '"'].contains(&character) {
            self.delimiter = Some(character);
            return true;
        }
        false
    }
}

const DELIMITER_PAIRS: &[(char, char)] = &[('[', ']'), ('(', ')'), ('{', '}')];

#[derive(Default)]
struct QualifierDelimiters {
    closing: Vec<char>,
    comma: bool,
}

impl QualifierDelimiters {
    /// Return whether the outer delimiter closed, or reject a mismatched closer.
    fn consume(&mut self, character: char) -> Result<bool, ()> {
        if let Some((_, close)) = DELIMITER_PAIRS.iter().find(|(open, _)| *open == character) {
            self.closing.push(*close);
            return Ok(false);
        }
        if [']', ')', '}'].contains(&character) {
            if self.closing.pop() != Some(character) {
                return Err(());
            }
            return Ok(self.closing.is_empty());
        }
        if character == ',' && self.closing.len() == 1 {
            self.comma = true;
        }
        Ok(false)
    }
}

fn qualifier_end(text: &str) -> Option<(usize, bool)> {
    let mut quotes = QuotedText::default();
    let mut delimiters = QualifierDelimiters::default();
    for (offset, character) in text.char_indices() {
        if quotes.consume(character) {
            continue;
        }
        if delimiters.consume(character).ok()? {
            return Some((offset, delimiters.comma));
        }
    }
    None
}

fn transparent_type(mut annotation: Node<'_>) -> Node<'_> {
    while annotation.kind() == "type" {
        let children = super::syntax::named_children(annotation);
        if children.len() != 1 {
            break;
        }
        annotation = children[0];
    }
    annotation
}

fn qualifier_parts<'tree, 'source>(
    annotation: Node<'tree>,
    source: &'source str,
) -> (&'source str, Option<Node<'tree>>, bool) {
    match annotation.kind() {
        "generic_type" => {
            let children = super::syntax::named_children(annotation);
            let parameter = children
                .iter()
                .find(|child| child.kind() == "type_parameter");
            let args = parameter
                .map(|parameter| super::syntax::named_children(*parameter))
                .unwrap_or_default();
            let head = source[annotation.byte_range()].split_once('[').map_or_else(
                || source[annotation.byte_range()].trim(),
                |(head, _)| head.trim(),
            );
            let argument = args.iter().copied().find(|child| child.kind() == "type");
            (head, argument, args.len() != 1)
        }
        "subscript" => {
            let head = annotation
                .child_by_field_name("value")
                .map_or("", |head| source[head.byte_range()].trim());
            let argument = annotation.child_by_field_name("subscript");
            let text = &source[annotation.byte_range()];
            (head, argument, top_level_comma_in_subscript(text))
        }
        _ => (source[annotation.byte_range()].trim(), None, false),
    }
}

fn top_level_comma_in_subscript(text: &str) -> bool {
    let body = text.split_once('[').map_or("", |(_, body)| body);
    let mut depth = 0usize;
    let mut quotes = QuotedText::default();
    for character in body.chars() {
        if quotes.consume(character) {
            continue;
        }
        match character {
            '[' | '(' | '{' => depth += 1,
            ']' if depth == 0 => return false,
            ']' | ')' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn resolved_qualifier(head: &str, imports: &BTreeMap<String, String>) -> bool {
    let longest_matching_import = imports
        .iter()
        .filter_map(|(alias, target)| {
            let suffix = head.strip_prefix(alias)?;
            (suffix.is_empty() || suffix.starts_with('.')).then_some((alias, target, suffix))
        })
        .max_by_key(|(alias, _, _)| alias.len());
    let Some((_, target, suffix)) = longest_matching_import else {
        return false;
    };
    matches!(
        (target.as_str(), suffix),
        (
            "Final"
                | "typing.Final"
                | "typing_extensions.Final"
                | "ClassVar"
                | "typing.ClassVar"
                | "typing_extensions.ClassVar",
            ""
        ) | ("typing" | "typing_extensions", ".Final" | ".ClassVar")
    )
}
