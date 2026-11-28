//! Adapters acquire inputs. [`crate::Codegen`] registers, validates, lowers, and emits them.

use serde::{Deserialize, Serialize};

use crate::{PyBindgenResult, SchemaIr};

/// Transport facts for bounded external-IR input.
///
/// Use when byte count, limit, digest, and provenance are known. Materialized [`SchemaIr`] needs
/// no transport facts with [`crate::Codegen::modules_from_ir`].
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExternalIrSourceContext {
    sha256: String,
    content_bytes: usize,
    byte_limit: usize,
    provenance: String,
}

impl ExternalIrSourceContext {
    /// Validate transport facts before they can become normalized source identity.
    ///
    /// # Errors
    ///
    /// The error reports invalid source-context facts.
    pub fn bounded(
        sha256: impl Into<String>,
        content_bytes: usize,
        byte_limit: usize,
        provenance: impl Into<String>,
    ) -> PyBindgenResult<Self> {
        let sha256: String = sha256.into();
        let provenance: String = provenance.into();
        let digest = sha256.strip_prefix("sha256:").unwrap_or_default();
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(crate::PyBindgenError::CodegenError(
                "external-IR source identity must be a lowercase sha256:<64 hex digits> value"
                    .to_owned(),
            ));
        }
        if content_bytes > byte_limit {
            return Err(crate::PyBindgenError::CodegenError(format!(
                "external-IR source contains {content_bytes} bytes, exceeding its {byte_limit}-byte acquisition limit"
            )));
        }
        if provenance.is_empty() {
            return Err(crate::PyBindgenError::CodegenError(
                "external-IR source provenance must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            sha256,
            content_bytes,
            byte_limit,
            provenance,
        })
    }

    #[must_use]
    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }

    #[must_use]
    pub(crate) const fn content_bytes(&self) -> usize {
        self.content_bytes
    }

    #[must_use]
    pub(crate) const fn byte_limit(&self) -> usize {
        self.byte_limit
    }

    #[must_use]
    pub(crate) fn provenance(&self) -> &str {
        &self.provenance
    }
}

/// An adapter that acquires a complete generation input.
///
/// [`BindingSource::load`] consumes the adapter and returns a materialized [`SchemaSource`].
/// Enforce input bounds and retain any needed byte counts, limits, digests, or raw bytes
/// during acquisition.
///
/// The engine enforces source-mode rules and lowers the result. Built-ins are [`LiveModules`]
/// and [`SchemaIr`]. Custom adapters may run arbitrary acquisition or parsing code with side
/// effects. Only the built-in external-IR adapter guarantees no Python execution.
pub trait BindingSource {
    /// Acquire a complete, materialized source.
    ///
    /// # Errors
    ///
    /// The error reports invalid source context or a source acquisition failure.
    fn load(self) -> PyBindgenResult<SchemaSource>;
}

/// Python modules to import for live introspection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct LiveModules {
    names: Vec<String>,
}

impl LiveModules {
    /// Create a live source from Python module names, preserving their order.
    #[must_use]
    pub fn new<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            names: names.into_iter().map(Into::into).collect(),
        }
    }

    /// Return the configured Python module names in registration order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

impl BindingSource for LiveModules {
    fn load(self) -> PyBindgenResult<SchemaSource> {
        Ok(SchemaSource::Live(self.names))
    }
}

impl BindingSource for SchemaIr {
    fn load(self) -> PyBindgenResult<SchemaSource> {
        Ok(SchemaSource::Ir(self))
    }
}

/// A source mode chosen at runtime. Use [`BindingSource`] for custom adapters.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SchemaSource {
    /// [`crate::Codegen`] resolves and imports these modules during registration.
    Live(Vec<String>),
    /// A materialized external schema.
    ///
    /// This variant omits transport bytes, acquisition limits, and raw transport provenance.
    Ir(SchemaIr),
}

impl BindingSource for SchemaSource {
    fn load(self) -> PyBindgenResult<SchemaSource> {
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_external_context_rejects_unproven_transport_facts() {
        assert!(ExternalIrSourceContext::bounded("fnv1a64:deadbeef", 1, 1, "test").is_err());
        assert!(
            ExternalIrSourceContext::bounded(format!("sha256:{}", "A".repeat(64)), 1, 1, "test")
                .is_err()
        );
        assert!(
            ExternalIrSourceContext::bounded(format!("sha256:{}", "a".repeat(64)), 2, 1, "test")
                .is_err()
        );
        assert!(
            ExternalIrSourceContext::bounded(format!("sha256:{}", "a".repeat(64)), 1, 1, "")
                .is_err()
        );
    }
}
