//! Generate Rust bindings for Python modules with [PyO3](https://pyo3.rs).
//! Use [`Codegen`] in a build script to choose which modules to bind and where to write them.
//!
//! ### Option 1: Build script
//!
//! Add the generator as a build dependency. Generated bindings use `::pyo3` directly, so
//! the consuming crate also needs `PyO3` as a regular dependency. Enable `auto-initialize`
//! for a standalone program that starts Python itself.
//!
//! ```toml
//! [build-dependencies]
//! pyo3_bindgen = { version = "0.6" }
//!
//! [dependencies]
//! pyo3 = { version = "0.30", features = ["auto-initialize"] }
//! ```
//!
//! In `build.rs`, write bindings for the standard library's `math` module:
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
//! In your program, use `include!(concat!(env!("OUT_DIR"), "/bindings.rs"))` to load
//! the bindings. The [build-script tutorial](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-1-build-script)
//! also shows how to register embedded source and track changes to build inputs.
//!
//! ### Option 2: Procedural macros (experimental)
//!
//! Enable `macros` on the facade and add both crates as regular dependencies:
//!
//! ```toml
//! [dependencies]
//! pyo3 = { version = "0.30", features = ["auto-initialize"] }
//! pyo3_bindgen = { version = "0.6", features = ["macros"] }
//! ```
//!
//! `pyo3_bindgen::import_python!("math")` generates a `math` module in place. The macro
//! imports Python during compilation. Use only trusted Python modules and environments.
//!
//! ### Option 3: CLI tool
//!
//! To write bindings directly to a file, use the [CLI](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#option-3-cli-tool).
//!
//! ## Python runtime
//!
//! Live generation imports and inspects Python modules with the generator's privileges.
//! Descriptors, annotations, and callbacks can execute code. Use one main `CPython` interpreter
//! for the lifetime of the process. To generate without running Python, pass a reviewed
//! [`SchemaIr`] to [`Codegen::modules_from_ir`]. Custom [`BindingSource`] adapters handle
//! their own acquisition. Calling the generated bindings still requires a compatible runtime.
//!
//! With the optional `numpy` or `num-complex` features, generated code may refer directly
//! to those crates. See the [type mappings and consumer dependencies](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#optional-type-mappings).

// Google Rust Style Guide: every public API item has a doc comment.
#![warn(missing_docs)]
#![warn(clippy::panic, clippy::unreachable)]

// Public re-export of PyO3 for convenience
pub use pyo3;

pub mod publication;

pub use pyo3_bindgen_engine::{analysis, capture, comparison, environment, selection};

#[cfg(feature = "stubs")]
pub use pyo3_bindgen_engine::{
    StubDiagnostic, StubFailure, StubLimits, StubOptions, StubOutput, StubOverload,
    StubOverloadParameter, StubOverloadSignature, StubSource, StubTargetProfile, produce_stubs,
};

// Public API re-exports from engine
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

/// Engine publication plans and sessions, re-exported only for this workspace's own tests;
/// production callers use the `publication` request and session types instead.
#[cfg(feature = "__internal-test-hooks")]
#[doc(hidden)]
pub use pyo3_bindgen_engine::{PublicationPlan, PublicationPolicy, PublicationSession};

/// Re-exported only for this workspace's own tests; see the engine's `__internal-test-hooks` feature.
#[cfg(feature = "__internal-test-hooks")]
#[doc(hidden)]
pub use pyo3_bindgen_engine::{
    LOCK_OWNER_COUNTER, TestPublicationFailure, inject_analysis_publication_failure_once,
    inject_output_publication_failure_once, inject_report_publication_failure_once,
    inject_semantic_publication_failure_once,
};

// Public API re-exports from macros
#[cfg(feature = "macros")]
pub use pyo3_bindgen_macros::import_python;
