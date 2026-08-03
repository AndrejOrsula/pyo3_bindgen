//! External-IR validation and lowering seam.
//!
//! Serialized [`SchemaIr`] values stop at this module. The rest of generation consumes
//! the private [`Module`] domain model, so wire compatibility can evolve without leaking
//! serde concerns into orchestration and emission.

use crate::{schema::SchemaIr, schema_validation::validate_schema, syntax::Module, Config, Result};

/// Private acquisition state for incremental external-IR registration.
///
/// Re-lowering the whole accumulated schema is intentional: a later document can add a
/// type beneath a standard-looking root and thereby change import resolution for an
/// earlier module. This owner keeps the wire graph behind the validation/lowering phase
/// interface; [`crate::Codegen`] receives only the newly validated domain projection.
#[derive(Debug, Clone)]
pub(crate) struct ExternalIrState {
    schema: SchemaIr,
}

impl ExternalIrState {
    /// Merge, validate, and atomically lower one complete accumulated graph.
    pub(crate) fn register(
        existing: Option<Self>,
        incoming: SchemaIr,
        cfg: &Config,
    ) -> Result<(Self, Vec<Module>)> {
        let mut schema = existing.map_or_else(
            || SchemaIr {
                modules: Vec::new(),
            },
            |state| state.schema,
        );
        schema.modules.extend(incoming.modules);
        let schema = validate_schema(schema, cfg)?.into_schema();

        let modules = schema
            .modules
            .iter()
            .map(|module_ir| Module::from_ir_in_schema(cfg, module_ir, &schema.modules))
            .collect::<Result<Vec<_>>>()?;

        Ok((Self { schema }, modules))
    }
}
