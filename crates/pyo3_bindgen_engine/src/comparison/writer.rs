use super::types::ComparisonError;
use crate::TextArtifact;
use std::io::{self, Write};

pub(super) fn output_limit() -> ComparisonError {
    ComparisonError::new(
        "comparison_output_limit",
        "comparison output exceeds its inclusive byte limit",
    )
}

pub(super) struct BoundedWriter {
    bytes: Vec<u8>,
    maximum: usize,
}
impl BoundedWriter {
    pub(super) fn new(maximum: usize) -> Self {
        Self {
            bytes: Vec::new(),
            maximum,
        }
    }
    pub(super) fn artifact(self) -> Result<TextArtifact, ComparisonError> {
        String::from_utf8(self.bytes)
            .map(TextArtifact::new)
            .map_err(|_| {
                ComparisonError::new("comparison_encoding", "comparison encoding is not UTF-8")
            })
    }
}
impl Write for BoundedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.maximum.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("comparison byte limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
