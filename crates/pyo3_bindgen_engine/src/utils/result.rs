use super::error::PyBindgenError;

/// Result wrapper for `PyBindgenError`.
pub type PyBindgenResult<T> = std::result::Result<T, PyBindgenError>;

/// Crate-local alias for `PyBindgenResult`.
pub(crate) type Result<T> = PyBindgenResult<T>;
