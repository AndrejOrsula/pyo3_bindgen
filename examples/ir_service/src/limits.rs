//! Limits shared by the HTTP layer, worker, and sandbox.

/// Largest request document the service accepts. The browser client's
/// `MAX_REQUEST_BYTES` in `site/app.js` must match; a library test enforces it.
pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
