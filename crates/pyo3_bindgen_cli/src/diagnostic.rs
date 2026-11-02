/// Renders a rejected command line as plain text that cannot forge diagnostic lines.
///
/// Clap's report spans several lines and may quote argument values, so each line has its
/// control characters escaped, and a line that would start with `ERROR[` is indented.
#[must_use]
pub fn render_argument_error(error: &clap::Error) -> String {
    let rendered = error.render().to_string();
    let mut output = String::with_capacity(rendered.len());
    for line in rendered.lines() {
        let line = escape_diagnostic(line);
        if line.starts_with("ERROR[") {
            output.push_str("  ");
        }
        output.push_str(&line);
        output.push('\n');
    }
    output
}

use crate::{ExitClass, OperationCode};
use std::io::{self, Write};

/// Prints the help or version text that clap returned as an error, flushing it, and
/// returns the exit class: success, or a partial publication when stdout rejected it,
/// because some of the text may already have been written.
#[must_use]
pub fn print_help_or_version(error: &clap::Error) -> ExitClass {
    match error.print().and_then(|()| io::stdout().flush()) {
        Ok(()) => ExitClass::Success,
        Err(failure) => {
            eprintln!(
                "ERROR[{}]: cannot print help or version: {}",
                OperationCode::OutputPublicationUncertain.as_str(),
                escape_diagnostic(&failure.to_string())
            );
            ExitClass::PartialPublication
        }
    }
}

/// Escapes control characters, so one diagnostic stays on one line, and the bidirectional
/// embedding, override, isolate, and mark characters, so a terminal cannot reorder it;
/// other text, including quotes and non-ASCII characters, is kept as written.
#[must_use]
pub fn escape_diagnostic(message: &str) -> String {
    let mut escaped = String::with_capacity(message.len());
    for character in message.chars() {
        if character.is_control()
            || matches!(
                character,
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{61c}'
            )
        {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}
