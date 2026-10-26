mod implementation;
#[path = "acquire/secure.rs"]
mod secure;

pub(super) use implementation::{AcquiredFile, produce, resolve_relative_import};
