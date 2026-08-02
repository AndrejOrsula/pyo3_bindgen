//! Input adapters for the binding-generation pipeline.
//!
//! The source seam owns only acquisition. Registration, validation, lowering,
//! canonicalization, and emission remain behind [`crate::Codegen`], so adapters do not
//! depend on the orchestrator or its private domain model.

use crate::{PyBindgenResult, SchemaIr};
use serde::{Deserialize, Serialize};

/// A source that can acquire one input for the binding-generation pipeline.
///
/// Implementations consume themselves because source adapters may own files, network
/// responses, interpreter handles, or other one-shot acquisition state. It returns only
/// the neutral [`SchemaSource`] discriminator; the engine remains solely responsible for
/// applying source-mode invariants and lowering into its private model.
///
/// The engine ships two adapters at this seam: [`LiveModules`] and [`SchemaIr`]. Custom
/// adapters can acquire data however they need without receiving a [`crate::Codegen`].
pub trait BindingSource {
    /// Acquire this input and classify it for the engine.
    fn load(self) -> PyBindgenResult<SchemaSource>;
}

/// Live-introspection source adapter backed by Python module names.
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

/// Compatibility discriminator for callers that choose a source mode at runtime.
///
/// Generic callers should prefer [`BindingSource`] so custom acquisition adapters can
/// participate without extending this enum.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SchemaSource {
    /// Live introspection of the named modules.
    Live(Vec<String>),
    /// A pre-built external schema.
    Ir(SchemaIr),
}

impl BindingSource for SchemaSource {
    fn load(self) -> PyBindgenResult<SchemaSource> {
        Ok(self)
    }
}
