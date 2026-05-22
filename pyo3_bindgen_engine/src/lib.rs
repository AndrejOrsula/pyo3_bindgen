//! Engine for automatic generation of Rust FFI bindings to Python modules.

mod codegen;
mod config;
mod report;
mod syntax;
mod typing;
mod utils;

// Internal re-exports for convenience
use utils::io as io_utils;
use utils::result::Result;

// Public API re-exports
pub use codegen::{Codegen, GeneratedBindings};
pub use config::Config;
pub use report::{
    stable_hash, DiagnosticSeverity, EnumAliasReport, EnumReport, EnumVariantReport,
    GeneratedCounts, GenerationDiagnostic, GenerationReport, GeneratorMetadata, ModuleReport,
    OutputMetadata, PythonMetadata,
};
pub use utils::{error::PyBindgenError, result::PyBindgenResult};

mod test;
