//! Engine for automatic generation of Rust FFI bindings to Python modules.

mod artifact;
mod codegen;
mod config;
mod external_ir;
mod report;
mod runtime_sentinels;
mod schema;
mod schema_validation;
mod source;
mod syntax;
mod typing;
mod utils;

// Internal re-exports for convenience
use utils::io as io_utils;
use utils::result::Result;

// Public API re-exports
pub use artifact::{
    ArtifactDurability, ArtifactStatus, ArtifactWriteFailure, ArtifactWriteReceipt, RustArtifact,
    TextArtifact,
};
pub use codegen::{Codegen, GeneratedBindings};
pub use config::Config;
pub use report::{
    stable_hash, DiagnosticSeverity, EnumAliasReport, EnumReport, EnumVariantReport,
    GeneratedCounts, GenerationDiagnostic, GenerationReport, GeneratorMetadata, ModuleReport,
    OutputMetadata, PythonMetadata,
};
pub use schema::{
    ClassIr, EnumAliasIr, EnumIr, EnumKindIr, EnumVariantIr, FunctionIr, FunctionKindIr, ImportIr,
    MethodKindIr, ModuleIr, ParameterIr, ParameterKindIr, PropertyIr, SchemaIr,
};
pub use source::{BindingSource, LiveModules, SchemaSource};
pub use utils::{error::PyBindgenError, result::PyBindgenResult};
