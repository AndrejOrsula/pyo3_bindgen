//! Capture trusted live Python as portable external IR before Rust generation.
//!
//! Enable [`CaptureOptions`] before source registration with
//! [`crate::Codegen::with_capture`], then consume it with [`crate::Codegen::capture`].
//! Strict capture rejects unknown discovery or representational losses. Explicit
//! partial capture returns a valid subset and retains those limitations.
//!
//! ```
//! use pyo3_bindgen_engine::{Codegen, Config, capture::CaptureOptions};
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let config = Config::builder().traverse_submodules(false).build();
//! let captured = Codegen::new(config.clone())
//!     .with_capture(CaptureOptions::default().with_allow_partial(true))?
//!     .module_from_str("def answer(value: int = 42) -> int: return value", "example")?
//!     .capture()?;
//! // Inspect captured.manifest().assessment() before accepting partial coverage.
//! let bindings = Codegen::new(config)
//!     .modules_from_ir(captured.schema().clone())?
//!     .generate()?;
//! # let _ = bindings;
//! # Ok(())
//! # }
//! ```

mod model;
mod wire;

pub use model::{
    CaptureAssessment, CaptureByteLimitExceeded, CaptureDiscovery, CaptureFailure,
    CaptureFailureKind, CaptureLoss, CaptureLossReason, CaptureManifest, CaptureObservation,
    CaptureOptions, CaptureOutput, CapturePackage, CapturePosition, CaptureRuntime,
};

pub(crate) use wire::finish;
