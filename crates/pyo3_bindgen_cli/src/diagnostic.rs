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

/// Escapes control characters so one diagnostic stays on one line; other text, including
/// quotes and non-ASCII characters, is kept as written.
#[must_use]
pub fn escape_diagnostic(message: &str) -> String {
    let mut escaped = String::with_capacity(message.len());
    for character in message.chars() {
        if character.is_control() {
            escaped.extend(character.escape_default());
        } else {
            escaped.push(character);
        }
    }
    escaped
}
