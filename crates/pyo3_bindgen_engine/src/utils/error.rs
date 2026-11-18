/// Error type for `pyo3_bindgen` operations.
use crate::resource;
use std::{convert, io};

/// Represents failures from Python binding generation and its supporting operations.
#[must_use]
#[derive(thiserror::Error, Debug)]
#[non_exhaustive]
pub enum PyBindgenError {
    /// An operating-system or filesystem operation failed.
    #[error(transparent)]
    IoError(#[from] io::Error),
    /// A Python operation raised an exception.
    #[error(transparent)]
    PyError(#[from] pyo3::PyErr),
    /// A Python object could not be cast to the expected Rust wrapper type.
    #[error("Failed to cast Python object")]
    PyDowncastError,
    /// Rust syntax could not be parsed or constructed.
    #[error(transparent)]
    SynError(#[from] syn::Error),
    /// Python source parsing failed with the supplied diagnostic.
    #[error("Failed to parse Python code: {0}")]
    ParseError(String),
    /// Binding generation failed with the supplied diagnostic.
    #[error("Failed to generate Rust code: {0}")]
    CodegenError(String),
    /// A configured resource limit was exceeded during generation.
    #[error(transparent)]
    ResourceLimitExceeded(#[from] resource::ResourceLimitExceeded),
    /// A required resource measurement could not be obtained.
    #[error(transparent)]
    ResourceMeasurementUnavailable(#[from] resource::ResourceMeasurementUnavailable),
    /// An operation returned an uninhabited error value.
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
