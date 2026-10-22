//! Python string-literal boundaries shared by annotation scanners.
//!
//! Annotation text may embed string literals: `Literal` values and quoted forward
//! references. Every scanner that looks for brackets, separators, or identifiers must
//! skip those spans the same way, so the rules live here once.

/// A quoted span beginning at `start`: the byte after it, and whether it closed.
///
/// Single- and triple-quoted spans are recognized; a triple-quoted span may contain
/// unescaped single delimiters. Backslashes escape the following Unicode scalar
/// value. An unterminated span extends to the end of `text`.
pub(crate) fn quoted_span(text: &str, start: usize) -> Option<(usize, bool)> {
    let delimiter = text.as_bytes().get(start).copied()?;
    if !matches!(delimiter, b'\'' | b'"') {
        return None;
    }
    let width = quote_width(text, start)?;
    let triple = [delimiter; 3];
    let closing = &triple[..width];

    let mut index = start + width;
    let mut escaped = false;
    while index < text.len() {
        if !escaped && text.as_bytes()[index..].starts_with(closing) {
            return Some((index + width, true));
        }
        let character = text[index..]
            .chars()
            .next()
            .expect("the index is a character boundary inside the text");
        index += character.len_utf8();
        escaped = !escaped && character == '\\';
    }
    Some((text.len(), false))
}

/// The byte after the quoted span beginning at `start`, closed or not.
pub(crate) fn quoted_span_end(text: &str, start: usize) -> Option<usize> {
    quoted_span(text, start).map(|(end, _)| end)
}

/// The delimiter width (1 or 3) of a quote beginning at `start`.
pub(crate) fn quote_width(text: &str, start: usize) -> Option<usize> {
    let delimiter = text.as_bytes().get(start).copied()?;
    if !matches!(delimiter, b'\'' | b'"') {
        return None;
    }
    Some(if text.as_bytes()[start..].starts_with(&[delimiter; 3]) {
        3
    } else {
        1
    })
}

/// Characters of `text` outside quoted spans, with their byte offsets.
pub(crate) fn unquoted_chars(text: &str) -> UnquotedChars<'_> {
    UnquotedChars {
        text,
        index: 0,
        unterminated: false,
    }
}

/// Iterator returned by [`unquoted_chars`].
pub(crate) struct UnquotedChars<'a> {
    text: &'a str,
    index: usize,
    unterminated: bool,
}

impl UnquotedChars<'_> {
    /// Whether a quoted span seen so far ran to the end of the text unclosed.
    pub(crate) const fn unterminated(&self) -> bool {
        self.unterminated
    }
}

impl Iterator for UnquotedChars<'_> {
    type Item = (usize, char);

    fn next(&mut self) -> Option<Self::Item> {
        while let Some((end, closed)) = quoted_span(self.text, self.index) {
            self.index = end;
            self.unterminated |= !closed;
        }
        let character = self.text.get(self.index..)?.chars().next()?;
        let index = self.index;
        self.index += character.len_utf8();
        Some((index, character))
    }
}

#[cfg(test)]
mod tests {
    use super::{quoted_span, quoted_span_end, unquoted_chars};

    #[test]
    fn spans_cover_escapes_triple_quotes_and_unterminated_text() {
        let cases = [
            (r#""Color" rest"#, 7, true),
            (r"'it\'s' rest", 7, true),
            (r#""a\\" rest"#, 5, true),
            (r#""""a "Color" b""" rest"#, 17, true),
            ("'''it's''' rest", 10, true),
            ("\"\" rest", 2, true),
            ("'open", 5, false),
            ("'''open'", 8, false),
            ("'é' rest", 4, true),
        ];
        for (text, end, closed) in cases {
            assert_eq!(quoted_span(text, 0), Some((end, closed)), "{text}");
        }
        assert_eq!(quoted_span_end("Color", 0), None);
    }

    #[test]
    fn unquoted_characters_skip_every_string_literal() {
        let text = r#"Literal['a,b', """c "]" d"""], x"#;
        let mut characters = unquoted_chars(text);
        let visible = characters
            .by_ref()
            .map(|(_, character)| character)
            .collect::<String>();
        assert_eq!(visible, "Literal[, ], x");
        assert!(!characters.unterminated());

        let mut open = unquoted_chars("Literal['''a]");
        assert_eq!(open.by_ref().count(), 8);
        assert!(open.unterminated());
    }
}
