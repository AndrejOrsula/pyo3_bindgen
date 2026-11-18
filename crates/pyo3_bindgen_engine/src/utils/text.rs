/// Sanitize and format the given docstring.
///
/// The summary paragraph, the lines before the first blank line, becomes documentation
/// text. When a body follows the blank line, the body keeps its relative indentation inside
/// a `text` code fence, so Python examples, argument lists, and tables survive and rustdoc
/// never compiles any of it as a doctest.
pub fn format_docstring(docstring: &mut String) {
    *docstring = escape_controls(docstring);
    let lines: Vec<&str> = docstring.lines().map(str::trim_end).collect();
    let is_blank = |line: &&str| line.trim_start().is_empty();
    let summary_start = lines.iter().position(|line| !is_blank(line));
    let summary_end = summary_start.map(|start| {
        lines[start..]
            .iter()
            .position(is_blank)
            .map_or(lines.len(), |offset| start + offset)
    });
    let body = summary_end.map_or(&[][..], |end| {
        let body = &lines[end..];
        let first = body.iter().position(|line| !is_blank(line));
        let last = body.iter().rposition(|line| !is_blank(line));
        match (first, last) {
            (Some(first), Some(last)) => &body[first..=last],
            _ => &[][..],
        }
    });
    let (Some(summary_start), Some(summary_end), false) =
        (summary_start, summary_end, body.is_empty())
    else {
        format_text(docstring);
        return;
    };

    let mut summary = lines[summary_start..summary_end].join("\n");
    format_text(&mut summary);
    let summary = summary.trim_end_matches('\n');
    let body = dedent(body);
    // A fence longer than every backtick run in the body cannot be closed by the body.
    let fence = "`".repeat(longest_run(&body, '`').max(2) + 1);
    *docstring = format!("{summary}\n\n{fence}text\n{body}\n{fence}\n");
}

/// Make every line break a `\n` and show other control characters as `\u{…}` text.
///
/// rustc rejects a bare carriage return in a doc comment and denies the bidirectional
/// override and isolate code points (U+202A–U+202E, U+2066–U+2069) in comments, so
/// neither may reach the generated documentation verbatim. Tabs stay whitespace.
fn escape_controls(docstring: &str) -> String {
    let mut escaped = String::with_capacity(docstring.len());
    let mut chars = docstring.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                escaped.push('\n');
            }
            '\n' | '\t' => escaped.push(c),
            _ if c.is_control()
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                escaped.push_str(&c.escape_unicode().to_string());
            }
            _ => escaped.push(c),
        }
    }
    escaped
}

/// Format documentation text that is not fenced, so it can never open a code block.
fn format_text(docstring: &mut String) {
    // Remove leading and trailing whitespace for each line
    *docstring = docstring
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");

    // NOTE: a trailing `/` is deliberately preserved. Docstrings routinely end in a
    // URL or a path whose final slash is meaningful, and it is safe in every form
    // the docstring is rendered as: both `/// text/` and `/** text/\n*/` terminate
    // correctly, and a docstring containing `*/` never becomes a block comment in
    // the first place.

    // Remove duplicate whitespace characters (except line breaks)
    conditioned_dedup(docstring, |c| c.is_whitespace() && c != '\n');

    // Remove duplicate backticks to avoid potential doctests
    conditioned_dedup(docstring, |c| c == '`');

    // Likewise collapse tilde runs: rustdoc treats a `~~~` fence as a code block and
    // would compile it as a doctest in the generated crate, exactly like a ``` fence.
    conditioned_dedup(docstring, |c| c == '~');

    // If the docstring has multiple lines, make sure it is properly formatted
    if docstring.contains('\n') {
        // Make sure the first line is not empty
        let leading_newlines = docstring.bytes().take_while(|&byte| byte == b'\n').count();
        docstring.replace_range(..leading_newlines, "");
        // Make sure it ends with a single newline
        if docstring.ends_with('\n') {
            while docstring.ends_with("\n\n") {
                docstring.pop();
            }
        } else {
            docstring.push('\n');
        }
    }
    // Pad the docstring with a leading whitespace (looks better in the generated code)
    docstring.insert(0, ' ');
}

/// Remove the indentation common to every non-blank line, counting a tab as advancing to
/// the next multiple of eight columns as Python's `inspect.cleandoc` does, and drop the
/// indentation of blank lines.
fn dedent(lines: &[&str]) -> String {
    let indentation = |line: &str| {
        let mut columns = 0;
        let mut bytes = 0;
        let leading_whitespace = line
            .chars()
            .take_while(|character| character.is_whitespace());
        for character in leading_whitespace {
            columns = if character == '\t' {
                (columns / 8 + 1) * 8
            } else {
                columns + 1
            };
            bytes += character.len_utf8();
        }
        (columns, bytes)
    };
    let margin = lines
        .iter()
        .filter(|line| !line.trim_start().is_empty())
        .map(|line| indentation(line).0)
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| {
            let (columns, bytes) = indentation(line);
            if bytes == line.len() {
                String::new()
            } else {
                format!("{}{}", " ".repeat(columns - margin), &line[bytes..])
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The length of the longest run of `target` in `text`.
fn longest_run(text: &str, target: char) -> usize {
    let (longest, _) = text.chars().fold((0, 0), |(longest, current), character| {
        let current = if character == target { current + 1 } else { 0 };
        (longest.max(current), current)
    });
    longest
}

/// Remove duplicate characters from the input string that satisfy the given predicate.
fn conditioned_dedup(input: &mut String, mut predicate: impl FnMut(char) -> bool) {
    let mut previous = None;
    input.retain(|c| {
        if predicate(c) {
            Some(c) != previous.replace(c)
        } else {
            previous = None;
            true
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docstring_keeps_a_meaningful_trailing_slash() {
        let mut docstring = "See https://example.com/docs/".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " See https://example.com/docs/");
    }

    #[test]
    fn multiline_docstring_keeps_a_meaningful_trailing_slash() {
        let mut docstring = "Summary.\n\nSee https://example.com/docs/".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(
            docstring,
            " Summary.\n\n```text\nSee https://example.com/docs/\n```\n"
        );
    }

    #[test]
    fn docstring_body_keeps_relative_indentation_in_a_text_fence() {
        let mut docstring = "\n    Parse  the value.\n    Wrapped summary.\n\n    \
            Example:\n        >>> parse(\"x\")  \n        'x'\n\n    Args:\n\
            \t    value: text\n    \n"
            .to_owned();
        format_docstring(&mut docstring);
        assert_eq!(
            docstring,
            " Parse the value.\nWrapped summary.\n\n```text\nExample:\n    >>> parse(\"x\")\n    \
             'x'\n\nArgs:\n        value: text\n```\n"
        );
    }

    #[test]
    fn docstring_fence_outlasts_every_backtick_run_in_the_body() {
        let mut docstring = "Summary.\n\n````python\nprint(1)\n````".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(
            docstring,
            " Summary.\n\n`````text\n````python\nprint(1)\n````\n`````\n"
        );
    }

    #[test]
    fn docstring_body_dedents_unicode_indentation_and_line_endings() {
        let mut docstring = "Summary\r\n\r\n\u{3000}A\r\n\u{3000}\u{a0}B \r\n".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " Summary\n\n```text\nA\n B\n```\n");
    }

    #[test]
    fn docstring_lone_carriage_return_breaks_the_line() {
        let mut docstring = "First\rsecond\r\rBody\rmore".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " First\nsecond\n\n```text\nBody\nmore\n```\n");
    }

    #[test]
    fn docstring_shows_controls_and_bidi_code_points_as_text() {
        let mut docstring = "a\u{7}b \u{202e}c\u{202c} \u{2066}d\u{2069}\te\u{85}".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(
            docstring,
            " a\\u{7}b \\u{202e}c\\u{202c} \\u{2066}d\\u{2069}\te\\u{85}"
        );
    }

    #[test]
    fn docstring_without_a_body_is_not_fenced() {
        for (input, expected) in [
            ("\n\nSummary\n", " Summary\n"),
            ("Summary\n\n\n", " Summary\n"),
            ("Wrapped\n   summary", " Wrapped\nsummary\n"),
            ("   ", " "),
        ] {
            let mut docstring = input.to_owned();
            format_docstring(&mut docstring);
            assert_eq!(docstring, expected, "{input:?}");
        }
    }

    #[test]
    fn docstring_trims_each_line_and_dedups_spaces() {
        let mut docstring = "  Summary   with   spaces  \n\t indented  ".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " Summary with spaces\nindented\n");
    }

    #[test]
    fn docstring_dedups_backticks_to_avoid_doctests() {
        let mut docstring = "Use ```python``` here".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " Use `python` here");
    }

    #[test]
    fn docstring_dedups_tildes_to_avoid_doctests() {
        let mut docstring = "Use ~~~python~~~ here".to_owned();
        format_docstring(&mut docstring);
        assert_eq!(docstring, " Use ~python~ here");
    }
}
