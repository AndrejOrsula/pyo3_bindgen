//! External-IR validation and lowering seam.
//!
//! Serialized [`SchemaIr`] values stop at this module. The rest of generation consumes
//! the private [`Module`] domain model, so wire compatibility can evolve without leaking
//! serde concerns into orchestration and emission.

use crate::{schema::SchemaIr, schema_validation::validate_schema, syntax::Module, Config, Result};

/// Merge an incoming wire document with previously registered IR, validate the complete
/// graph, and atomically lower it into the private generation model.
///
/// Re-lowering the whole accumulated schema is intentional: a later document can add a
/// type beneath a standard-looking root and thereby change import resolution for an
/// earlier module. Returning both representations lets [`crate::Codegen`] retain the wire
/// graph for a future incremental registration without exposing domain internals publicly.
pub(crate) fn merge_validate_lower(
    existing: Option<SchemaIr>,
    incoming: SchemaIr,
    cfg: &Config,
) -> Result<(SchemaIr, Vec<Module>)> {
    let mut combined = existing.unwrap_or(SchemaIr {
        modules: Vec::new(),
    });
    combined.modules.extend(incoming.modules);
    let combined = validate_schema(combined, cfg)?.into_schema();

    let modules = combined
        .modules
        .iter()
        .map(|module_ir| Module::from_ir_in_schema(cfg, module_ir, &combined.modules))
        .collect::<Result<Vec<_>>>()?;

    Ok((combined, modules))
}
