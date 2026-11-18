use super::error::PyBindgenError;
use std::result;

/// Result wrapper for `PyBindgenError`.
pub type PyBindgenResult<T> = result::Result<T, PyBindgenError>;

/// Crate-local alias for `PyBindgenResult`.
pub(crate) type Result<T> = PyBindgenResult<T>;
