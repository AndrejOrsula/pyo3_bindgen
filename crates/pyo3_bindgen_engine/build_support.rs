//! Resolve the exact `PyO3` requirement that Cargo applies to this package.
//!
//! The build script and its tests share this dependency-free reader. It follows Cargo's
//! own rules: the package's normal `pyo3` dependency decides, and `workspace = true`
//! defers to the defining workspace (`package.workspace`, else the nearest ancestor
//! manifest with a `[workspace]` table). Unrelated ancestor manifests are never read.
//! Text inside multi-line strings is never read as a table header or key; forms this
//! reader does not recognize resolve to no version rather than a guessed one.

use std::path::Path;

/// How a manifest table declares the `pyo3` dependency.
#[must_use]
#[derive(Debug, PartialEq, Eq)]
enum Requirement<'a> {
    /// An exact `=X.Y.Z` requirement.
    Exact(&'a str),
    /// `workspace = true`: the defining workspace's entry applies.
    Workspace,
    /// Absent, non-exact, or another form that names no single version.
    Unresolved,
}

/// Resolve the exact `PyO3` version for the package whose manifest is `manifest_path`.
///
/// `read` returns a manifest's text, or `None` when that file cannot be read. It is
/// called only for manifests that can affect the answer, so callers may track each
/// successful read as a build input.
pub(crate) fn resolve_pyo3_version(
    manifest_path: &Path,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> Option<String> {
    let package = read(manifest_path)?;
    match dependency_requirement(&package, "dependencies") {
        Requirement::Exact(version) => Some(version.to_owned()),
        Requirement::Unresolved => None,
        Requirement::Workspace => {
            let directory = manifest_path.parent()?;
            let root = if declares_workspace(&package) {
                package
            } else if let Some(root) = package_workspace_root(&package) {
                read(&directory.join(root).join("Cargo.toml"))?
            } else {
                directory.ancestors().skip(1).find_map(|ancestor| {
                    read(&ancestor.join("Cargo.toml")).filter(|text| declares_workspace(text))
                })?
            };
            match dependency_requirement(&root, "workspace.dependencies") {
                Requirement::Exact(version) => Some(version.to_owned()),
                Requirement::Workspace | Requirement::Unresolved => None,
            }
        }
    }
}

/// Find `pyo3` in the `table` dependency table or its `[<table>.pyo3]` subtable.
fn dependency_requirement<'a>(manifest: &'a str, table: &str) -> Requirement<'a> {
    let mut current = String::new();
    for line in statement_lines(manifest) {
        if let Some(header) = table_header(line) {
            current = header;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if current == table {
            match key {
                "pyo3" => return value_requirement(value),
                "pyo3.workspace" if value == "true" => return Requirement::Workspace,
                "pyo3.version" => return string_requirement(value),
                _ => {}
            }
        } else if current.strip_prefix(table) == Some(".pyo3") {
            match key {
                "workspace" if value == "true" => return Requirement::Workspace,
                "version" => return string_requirement(value),
                _ => {}
            }
        }
    }
    Requirement::Unresolved
}

/// Interpret a dependency value: a bare version string or a one-line inline table.
fn value_requirement(value: &str) -> Requirement<'_> {
    let Some(fields) = value
        .strip_prefix('{')
        .and_then(|value| value.split_once('}'))
        .map(|(fields, _)| fields)
    else {
        return string_requirement(value);
    };
    let mut requirement = Requirement::Unresolved;
    for field in fields.split(',') {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("workspace", "true") => return Requirement::Workspace,
            ("version", value) => requirement = string_requirement(value),
            _ => {}
        }
    }
    requirement
}

/// Accept a quoted `=X.Y.Z` requirement with three numeric components.
fn string_requirement(value: &str) -> Requirement<'_> {
    let Some(version) = value
        .strip_prefix('"')
        .and_then(|value| value.split_once('"'))
        .and_then(|(requirement, _)| requirement.strip_prefix('='))
    else {
        return Requirement::Unresolved;
    };
    let mut components = version.split('.');
    if components.clone().count() == 3
        && components.all(|component| {
            !component.is_empty() && component.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        Requirement::Exact(version)
    } else {
        Requirement::Unresolved
    }
}

/// Return the `package.workspace` root directory, when declared.
fn package_workspace_root(manifest: &str) -> Option<&str> {
    let mut in_package = false;
    for line in statement_lines(manifest) {
        if let Some(header) = table_header(line) {
            in_package = header == "package";
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "workspace" {
                return value
                    .trim()
                    .strip_prefix('"')
                    .and_then(|value| value.split_once('"'))
                    .map(|(path, _)| path);
            }
        }
    }
    None
}

/// Whether the manifest defines a workspace root (`[workspace]` or one of its subtables).
fn declares_workspace(manifest: &str) -> bool {
    statement_lines(manifest)
        .filter_map(table_header)
        .any(|header| header == "workspace" || header.starts_with("workspace."))
}

/// Trimmed manifest lines that begin outside a multi-line string.
fn statement_lines(manifest: &str) -> impl Iterator<Item = &str> {
    let mut open = None;
    manifest.lines().filter_map(move |line| {
        let inside = open.is_some();
        open = open_string_after(line.as_bytes(), open);
        (!inside).then_some(line.trim())
    })
}

/// Track TOML strings and comments through one line, returning the multi-line string
/// delimiter (`"""` or `'''`) still open at its end.
fn open_string_after(line: &[u8], mut open: Option<&'static [u8]>) -> Option<&'static [u8]> {
    const BASIC: &[u8] = b"\"\"\"";
    const LITERAL: &[u8] = b"'''";
    let mut index = 0;
    while let Some(&byte) = line.get(index) {
        let rest = line.get(index..).unwrap_or_default();
        index += match open {
            Some(delimiter) if rest.starts_with(delimiter) => {
                open = None;
                delimiter.len()
            }
            Some(BASIC) if byte == b'\\' => 2,
            None if byte == b'#' => return None,
            None if rest.starts_with(BASIC) || rest.starts_with(LITERAL) => {
                open = Some(if byte == b'"' { BASIC } else { LITERAL });
                3
            }
            None if byte == b'"' || byte == b'\'' => single_line_string_length(rest),
            Some(_) | None => 1,
        };
    }
    open
}

/// Length of the one-line string starting at `rest[0]`, through its closing quote or the
/// end of the line.
fn single_line_string_length(rest: &[u8]) -> usize {
    let quote = rest.first().copied().unwrap_or_default();
    let mut index = 1;
    while let Some(&byte) = rest.get(index) {
        if byte == quote {
            return index + 1;
        }
        index += if quote == b'"' && byte == b'\\' { 2 } else { 1 };
    }
    rest.len()
}

/// Normalize a `[table]` header; array tables (`[[...]]`) never match a lookup.
fn table_header(line: &str) -> Option<String> {
    let header = line.strip_prefix('[')?;
    if header.starts_with('[') {
        return Some(String::new());
    }
    let (name, _) = header.split_once(']')?;
    Some(name.split('.').map(str::trim).collect::<Vec<_>>().join("."))
}
