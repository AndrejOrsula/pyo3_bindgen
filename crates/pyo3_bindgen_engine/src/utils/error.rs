/// Error type for `pyo3_bindgen` operations.
use crate::resource;
use std::{convert, io};

#[must_use]
#[derive(thiserror::Error, Debug)]
pub enum PyBindgenError {
    #[error(transparent)]
    IoError(#[from] io::Error),
    #[error(transparent)]
    PyError(#[from] pyo3::PyErr),
    #[error("Failed to cast Python object")]
    PyDowncastError,
    #[error(transparent)]
    SynError(#[from] syn::Error),
    #[error("Failed to parse Python code: {0}")]
    ParseError(String),
    #[error("Failed to generate Rust code: {0}")]
    CodegenError(String),
    #[error(transparent)]
    ResourceLimitExceeded(#[from] resource::ResourceLimitExceeded),
    #[error(transparent)]
    ResourceMeasurementUnavailable(#[from] resource::ResourceMeasurementUnavailable),
    #[error(transparent)]
    Infallible(#[from] convert::Infallible),
}

impl PyBindgenError {
    /// An engine invariant failed: a selected observation contradicts the `surface` built from it.
    pub(crate) fn inconsistent_observation(surface: &str, detail: &str) -> Self {
        Self::CodegenError(format!(
            "selected {surface} observation is inconsistent: {detail}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::PyBindgenError;

    #[test]
    fn inconsistent_observation_names_the_surface_and_the_detail() {
        let PyBindgenError::CodegenError(message) =
            PyBindgenError::inconsistent_observation("precision", "slot 2 has no parameter")
        else {
            panic!("an inconsistent observation is a code generation error");
        };
        assert_eq!(
            message,
            "selected precision observation is inconsistent: slot 2 has no parameter"
        );
    }
}
