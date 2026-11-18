//! Annotation spelling resolution: alias, import, and local-name qualification.

use super::super::syntax;
use super::ModuleContext;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

#[cfg(test)]
mod tests;

impl ModuleContext<'_> {
    pub(super) fn resolve_annotation(&mut self, spelling: String, owner: Option<&str>) -> String {
        let mut resolved = spelling;
        let substitutions = self.aliases.len();
        let mut seen = BTreeSet::new();
        seen.insert(resolved.clone());
        let mut remaining = self.alias_expansion.remaining;
        let mut work_remaining = self.alias_expansion.work_remaining;
        let mut exceeded = false;
        for _ in 0..=substitutions {
            let before = resolved.clone();
            if let Some(next) = replace_annotation_tokens(
                &resolved,
                &self.aliases,
                resolved.len().checked_add(remaining),
                &mut work_remaining,
            ) {
                remaining = remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                resolved = next;
            } else {
                exceeded = true;
                break;
            }
            if resolved == before || !seen.insert(resolved.clone()) {
                break;
            }
        }
        if !exceeded {
            // Imports bind local names to absolute origins, so one simultaneous pass is
            // final: an origin such as `a.b` must not be re-read through a local `a`.
            if let Some(next) = replace_annotation_tokens(
                &resolved,
                &self.imports,
                resolved.len().checked_add(remaining),
                &mut work_remaining,
            ) {
                remaining = remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                resolved = next;
            } else {
                exceeded = true;
            }
        }
        self.alias_expansion.remaining = remaining;
        self.alias_expansion.work_remaining = work_remaining;
        if exceeded {
            self.alias_expansion.exceeded = true;
            return "Any".to_owned();
        }
        let _ = owner;
        resolved
    }

    pub(super) fn resolve_typed_annotation(
        &mut self,
        node: Node<'_>,
        owner: Option<&str>,
    ) -> String {
        let spelling = if let Some(spelling) = syntax::decode_annotation_checked(node, self.source)
        {
            spelling
        } else {
            self.unsupported(
                node,
                "unsupported_annotation_string",
                "quoted annotation uses an unsupported string prefix or escape",
            );
            syntax::text(node, self.source).trim().to_owned()
        };
        self.resolve_annotation(spelling, owner)
    }

    pub(super) fn note_typing_loss(&mut self, node: Node<'_>, annotation: &str) {
        let head = annotation
            .split_once('[')
            .map_or_else(|| annotation.trim(), |(head, _)| head.trim());
        if matches!(head.rsplit('.').next(), Some("Literal" | "Annotated")) {
            self.unsupported(
                node,
                "unsupported_typing",
                "typing metadata is not represented by the schema IR",
            );
        }
    }

    pub(super) fn resolve_local_name(&mut self, name: &str, owner: Option<&str>) -> String {
        // Imported paths are canonicalized before this call. Re-resolving their leaf name
        // through the local import map duplicates the module prefix (e.g. `pkg.Base` to
        // `pkg.pkg.Base`). Only short names need local alias expansion.
        let canonical = if name.contains('.') {
            name.to_owned()
        } else {
            self.resolve_annotation(name.to_owned(), owner)
        };
        if canonical.contains('.') || canonical == "object" {
            canonical
        } else {
            format!("{}.{}", self.module_name, canonical)
        }
    }
}

pub(super) fn canonical_name(name: &str, imports: &BTreeMap<String, String>) -> String {
    imports
        .iter()
        .find_map(|(alias, target)| {
            name.strip_prefix(alias)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with('.'))
                .map(|suffix| format!("{target}{suffix}"))
        })
        .unwrap_or_else(|| name.to_owned())
}

pub(super) use super::super::syntax::is_identifier;

#[cfg(test)]
pub(super) fn replace_identifier_bounded(
    source: &str,
    identifier: &str,
    replacement: &str,
    max_output_bytes: usize,
) -> Option<String> {
    let replacements = BTreeMap::from([(identifier.to_owned(), replacement.to_owned())]);
    let mut work_remaining = usize::MAX;
    replace_annotation_tokens(
        source,
        &replacements,
        Some(max_output_bytes),
        &mut work_remaining,
    )
}

fn replace_annotation_tokens(
    source: &str,
    replacements: &BTreeMap<String, String>,
    max_output_bytes: Option<usize>,
    work_remaining: &mut usize,
) -> Option<String> {
    let output_len =
        annotation_replacement_len(source, replacements, max_output_bytes, work_remaining)?;
    let mut result = String::with_capacity(output_len);
    let mut cursor = 0;
    for_each_annotation_identifier(source, |token, start, end| {
        let Some(replacement) = replacements.get(token) else {
            return Some(());
        };
        result.push_str(&source[cursor..start]);
        result.push_str(replacement);
        cursor = end;
        Some(())
    })?;
    result.push_str(&source[cursor..]);
    debug_assert_eq!(
        result.len(),
        output_len,
        "replaced annotation byte length must match precomputed length"
    );
    Some(result)
}

fn annotation_replacement_len(
    source: &str,
    replacements: &BTreeMap<String, String>,
    max_output_bytes: Option<usize>,
    work_remaining: &mut usize,
) -> Option<usize> {
    let mut output_len = 0usize;
    let mut previous_end = 0usize;
    for_each_annotation_identifier(source, |token, start, end| {
        *work_remaining = work_remaining.checked_sub(1)?;
        // Visits are disjoint, increasing source slices, so these differences cannot
        // underflow. Only additions of replacement bytes can overflow.
        output_len = output_len.checked_add(start - previous_end)?;
        let token_len = replacements.get(token).map_or(token.len(), String::len);
        output_len = output_len.checked_add(token_len)?;
        previous_end = end;
        max_output_bytes
            .is_some_and(|limit| output_len <= limit)
            .then_some(())
    })?;
    output_len = output_len.checked_add(source.len() - previous_end)?;
    max_output_bytes
        .is_some_and(|limit| output_len <= limit)
        .then_some(output_len)
}

fn for_each_annotation_identifier(
    source: &str,
    mut visit: impl FnMut(&str, usize, usize) -> Option<()>,
) -> Option<()> {
    let mut scanner = AnnotationScanner {
        source,
        index: 0,
        previous_significant: None,
    };
    while scanner.index < source.len() {
        if scanner.skip_string()? || scanner.skip_comment() {
            continue;
        }
        scanner.visit_character(&mut visit)?;
    }
    Some(())
}

struct AnnotationScanner<'a> {
    source: &'a str,
    index: usize,
    previous_significant: Option<char>,
}

impl AnnotationScanner<'_> {
    fn skip_string(&mut self) -> Option<bool> {
        let bytes = self.source.as_bytes();
        let quote = bytes[self.index];
        if !matches!(quote, b'\'' | b'"') {
            return Some(false);
        }
        let width = if bytes.get(self.index..self.index + 3) == Some(&[quote, quote, quote]) {
            3
        } else {
            1
        };
        let delimiter = &bytes[self.index..self.index + width];
        self.index += width;
        while self.index < bytes.len() {
            if bytes[self.index] == b'\\' {
                self.skip_escape()?;
            } else if bytes.get(self.index..self.index + width) == Some(delimiter) {
                self.index += width;
                break;
            } else {
                self.advance_character()?;
            }
        }
        // A string is an opaque annotation atom. Its contents cannot be alias names.
        self.previous_significant = Some(' ');
        Some(true)
    }

    fn skip_escape(&mut self) -> Option<()> {
        self.index += 1;
        if self.index < self.source.len() {
            self.advance_character()?;
        }
        Some(())
    }

    fn advance_character(&mut self) -> Option<()> {
        self.index += self.source[self.index..].chars().next()?.len_utf8();
        Some(())
    }

    fn skip_comment(&mut self) -> bool {
        let bytes = self.source.as_bytes();
        if bytes[self.index] != b'#' {
            return false;
        }
        // A comment inside a parenthesized annotation is not significant text.
        while self.index < bytes.len() && bytes[self.index] != b'\n' {
            self.index += 1;
        }
        true
    }

    fn visit_character(
        &mut self,
        visit: &mut impl FnMut(&str, usize, usize) -> Option<()>,
    ) -> Option<()> {
        let character = self.source[self.index..].chars().next()?;
        // Numeric literals are consumed whole too, so `1e5` cannot expose `e5`.
        if is_identifier_continue(character) {
            self.visit_identifier(visit)?;
        } else {
            self.index += character.len_utf8();
            if !character.is_whitespace() {
                self.previous_significant = Some(character);
            }
        }
        Some(())
    }

    fn visit_identifier(
        &mut self,
        visit: &mut impl FnMut(&str, usize, usize) -> Option<()>,
    ) -> Option<()> {
        let start = self.index;
        self.consume_identifier()?;
        let token = &self.source[start..self.index];
        let string_prefix = self.is_string_prefix(token);
        if self.previous_significant != Some('.') && !string_prefix {
            visit(token, start, self.index)?;
        }
        self.previous_significant = Some(if string_prefix { ' ' } else { '_' });
        Some(())
    }

    fn consume_identifier(&mut self) -> Option<()> {
        self.advance_character()?;
        while self.index < self.source.len() {
            let next = self.source[self.index..].chars().next()?;
            if !is_identifier_continue(next) {
                break;
            }
            self.index += next.len_utf8();
        }
        Some(())
    }

    fn is_string_prefix(&self, token: &str) -> bool {
        matches!(
            token.to_ascii_lowercase().as_str(),
            "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf"
        ) && self
            .source
            .as_bytes()
            .get(self.index)
            .is_some_and(|byte| matches!(byte, b'\'' | b'"'))
    }
}

pub(super) fn is_identifier_continue(character: char) -> bool {
    character == '_' || character.is_alphanumeric() || !character.is_ascii()
}
