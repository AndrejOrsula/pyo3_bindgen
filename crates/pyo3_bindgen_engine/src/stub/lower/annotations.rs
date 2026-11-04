//! Annotation spelling resolution: alias, import, and local-name qualification.

use super::super::syntax;
use super::ModuleContext;
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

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

pub(super) fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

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
    let mut output_len = 0usize;
    let mut previous_end = 0usize;
    for_each_annotation_identifier(source, |_, start, end| {
        *work_remaining = work_remaining.checked_sub(1)?;
        output_len = output_len.checked_add(start.checked_sub(previous_end)?)?;
        if let Some(replacement) = replacements.get(&source[start..end]) {
            output_len = output_len.checked_add(replacement.len())?;
        } else {
            output_len = output_len.checked_add(end.checked_sub(start)?)?;
        }
        previous_end = end;
        max_output_bytes
            .is_some_and(|limit| output_len <= limit)
            .then_some(())
    })?;
    output_len = output_len.checked_add(source.len().checked_sub(previous_end)?)?;
    if max_output_bytes.is_none_or(|limit| output_len > limit) {
        return None;
    }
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
    debug_assert_eq!(result.len(), output_len);
    Some(result)
}

fn for_each_annotation_identifier(
    source: &str,
    mut visit: impl FnMut(&str, usize, usize) -> Option<()>,
) -> Option<()> {
    let bytes = source.as_bytes();
    let mut index = 0;
    let mut previous_significant = None;
    while index < bytes.len() {
        if matches!(bytes[index], b'\'' | b'"') {
            let quote = bytes[index];
            let triple = bytes.get(index..index + 3) == Some(&[quote, quote, quote]);
            index += if triple { 3 } else { 1 };
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index += 1;
                    if index < bytes.len() {
                        index += source[index..].chars().next()?.len_utf8();
                    }
                } else if triple && bytes.get(index..index + 3) == Some(&[quote, quote, quote]) {
                    index += 3;
                    break;
                } else if !triple && bytes[index] == quote {
                    index += 1;
                    break;
                } else {
                    let character = source[index..].chars().next()?;
                    index += character.len_utf8();
                }
            }
            // A string is an opaque annotation atom. Its contents cannot be alias names.
            previous_significant = Some(' ');
            continue;
        }

        if bytes[index] == b'#' {
            // A comment inside a parenthesized annotation is not significant text.
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }

        let character = source[index..].chars().next()?;
        // Numeric literals are consumed whole too, so `1e5` cannot expose `e5`.
        if is_identifier_continue(character) {
            let start = index;
            index += character.len_utf8();
            while index < bytes.len() {
                let next = source[index..].chars().next()?;
                if !is_identifier_continue(next) {
                    break;
                }
                index += next.len_utf8();
            }
            let token = &source[start..index];
            let string_prefix = matches!(
                token.to_ascii_lowercase().as_str(),
                "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf"
            ) && bytes
                .get(index)
                .is_some_and(|byte| matches!(byte, b'\'' | b'"'));
            if previous_significant != Some('.') && !string_prefix {
                visit(token, start, index)?;
            }
            previous_significant = Some(if string_prefix { ' ' } else { '_' });
        } else {
            index += character.len_utf8();
            if !character.is_whitespace() {
                previous_significant = Some(character);
            }
        }
    }
    Some(())
}

pub(super) fn is_identifier_continue(character: char) -> bool {
    character == '_' || character.is_alphanumeric() || !character.is_ascii()
}
