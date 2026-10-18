//! Name-based probes over generated bindings.
//!
//! A generated callable names `'py` only when another part of its signature borrows the
//! interpreter lifetime, so these probes match a declaration in either spelling.
#![allow(dead_code)]

/// Whether `source` declares `fn name`.
pub fn declares_fn(source: &str, name: &str) -> bool {
    after_fn(source, name).is_some()
}

/// The text after the first `fn name(`, or failing that the first `fn name<'py>(`.
pub fn after_fn<'a>(source: &'a str, name: &str) -> Option<&'a str> {
    ["(", "<'py>("].into_iter().find_map(|generics| {
        source
            .split_once(&format!("fn {name}{generics}"))
            .map(|(_, rest)| rest)
    })
}
