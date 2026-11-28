//! Generate Rust bindings for Python modules with [PyO3](https://pyo3.rs).
//!
//! ## Build script
//!
//! Generated code refers to `::pyo3`. Add `pyo3` as a regular dependency and
//! `pyo3_bindgen` as a build dependency. Enable `auto-initialize` to start Python automatically.
//!
//! ```toml
//! [build-dependencies]
//! pyo3_bindgen = { version = "0.6" }
//!
//! [dependencies]
//! pyo3 = { version = "0.30", features = ["auto-initialize"] }
//! ```
//!
//! Generate `bindings.rs` from `build.rs`.
//!
//! ```no_run
//! use pyo3_bindgen::Codegen;
//! use std::{env, path::PathBuf};
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is missing")?);
//!     Codegen::default().module_name("math")?.build(output.join("bindings.rs"))?;
//!     Ok(())
//! }
//! ```
//!
//! Include the output with `include!(concat!(env!("OUT_DIR"), "/bindings.rs"))`.
//!
//! ## Procedural macros (experimental)
//!
//! Enable the `macros` feature on `pyo3_bindgen`.
//!
//! ```toml
//! [dependencies]
//! pyo3 = { version = "0.30", features = ["auto-initialize"] }
//! pyo3_bindgen = { version = "0.6", features = ["macros"] }
//! ```
//!
//! `pyo3_bindgen::import_python!("math")` generates a `math` module by importing Python
//! during compilation. Use trusted modules and environments.
//!
//! ## CLI
//!
//! To generate a file from the command line, run `pyo3_bindgen -m math --root math.sqrt -o src/bindings.rs`.
//!
//! ## Python runtime
//!
//! Live generation runs Python with the process's privileges. Descriptors, annotations, and
//! callbacks can execute code. Use one main `CPython` interpreter per process. To avoid Python
//! during generation, pass reviewed [`SchemaIr`] to [`Codegen::modules_from_ir`]. Custom
//! [`BindingSource`] adapters may still run Python while loading. Generated bindings need a
//! compatible runtime.
//!
//! Generated code may need the optional `numpy` or `num-complex` crates.
//! The repository's `docs/USAGE.md` lists the supported type mappings.

#![warn(missing_docs)]
#![warn(clippy::panic, clippy::unreachable)]

pub use pyo3;

pub mod publication;

pub use pyo3_bindgen_engine::{analysis, capture, comparison, environment, selection};

#[cfg(feature = "stubs")]
pub use pyo3_bindgen_engine::{
    StubDiagnostic, StubFailure, StubLimits, StubOptions, StubOutput, StubOverload,
    StubOverloadParameter, StubOverloadSignature, StubSource, StubTargetProfile, produce_stubs,
};

pub use pyo3_bindgen_engine::{
    ArtifactDurability, ArtifactStatus, ArtifactUpdate, ArtifactWriteFailure, ArtifactWriteReceipt,
    BindingSource, BuildUpdate, ClassIr, Codegen, Config, DiagnosticSeverity, EnumAliasIr,
    EnumAliasReport, EnumIr, EnumKindIr, EnumReport, EnumVariantIr, EnumVariantPlan,
    EnumVariantReport, FunctionIr, FunctionKindIr, GeneratedArtifact, GeneratedArtifactFailure,
    GeneratedBindings, GeneratedCounts, GenerationBudget, GenerationDiagnostic, GenerationOptions,
    GenerationReport, GenerationReportDocument, GenerationWork, GeneratorMetadata, ImportIr,
    LiveModules, MethodKindIr, ModuleIr, ModuleReport, OutputMetadata, ParameterIr,
    ParameterKindIr, PropertyIr, PyBindgenError, PyBindgenResult, PythonMetadata, ResourceKind,
    ResourceLimitExceeded, ResourceMeasurementUnavailable, ResourcePhase, RustArtifact, SchemaIr,
    SchemaSource, TextArtifact, enum_variant_ident, plan_enum_variants, stable_hash,
};

#[doc(hidden)]
pub use pyo3_bindgen_engine::ExternalIrSourceContext;

#[doc(hidden)]
pub use pyo3_bindgen_engine::{
    ExternalIrMetadata, MetadataFamily, MetadataStatus, StubManifestError, StubManifestFacts,
    read_stub_manifest,
};

#[doc(hidden)]
pub use pyo3_bindgen_engine::{
    DeliveryDurability, DeliveryKind, DeliveryReceipt, DeliveryState, PublicationAttempt,
    ReportWriteAttempt, RunOutcome, RunState,
};

/// Workspace test hooks. For production, use the request and session types in `publication`.
#[cfg(feature = "__internal-test-hooks")]
#[doc(hidden)]
pub use pyo3_bindgen_engine::{PublicationPlan, PublicationPolicy, PublicationSession};

/// Test hooks enabled by the engine's `__internal-test-hooks` feature.
#[cfg(feature = "__internal-test-hooks")]
#[doc(hidden)]
pub use pyo3_bindgen_engine::{
    LOCK_OWNER_COUNTER, TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};

#[cfg(feature = "macros")]
pub use pyo3_bindgen_macros::import_python;
