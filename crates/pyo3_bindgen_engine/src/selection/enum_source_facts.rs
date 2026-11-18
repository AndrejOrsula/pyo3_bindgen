//! Source enum semantics which ordinary IR lowering may deliberately discard.

use crate::Result;
use crate::resource::{BudgetTracker, ResourcePhase};
use crate::schema::{EnumAliasIr, EnumKindIr, EnumVariantIr};
use crate::schema_validation::ValidatedSchema;
use crate::selection::meter::SelectionMeter;

/// Authored source facts, separate from the actual emitted enum or class wrapper.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct EnumSourceFacts {
    pub(crate) name: String,
    pub(crate) kind: EnumKindIr,
    pub(crate) is_flag: bool,
    pub(crate) is_open: bool,
    pub(crate) string_backed: bool,
    pub(crate) plain_mirror: bool,
    pub(crate) variants: Vec<EnumVariantIr>,
    pub(crate) aliases: Vec<EnumAliasIr>,
}

impl EnumSourceFacts {
    pub(crate) fn from_validated(
        validated: &ValidatedSchema<'_>,
        budget: &BudgetTracker,
    ) -> Result<Vec<Self>> {
        let schema = validated.schema();
        let mut meter = SelectionMeter::new(budget, ResourcePhase::Validation);
        meter.entry()?;
        let mut pending = Vec::new();
        for module in &schema.modules {
            meter.visit()?;
            pending.push(module);
        }
        let mut result = Vec::new();
        while let Some(module) = pending.pop() {
            for child in &module.submodules {
                meter.visit()?;
                pending.push(child);
            }
            for source in &module.enums {
                meter.visit()?;
                let mut variants = Vec::new();
                for variant in &source.variants {
                    meter.visit()?;
                    variants.push(variant.clone());
                }
                let mut aliases = Vec::new();
                for alias in &source.aliases {
                    meter.visit()?;
                    aliases.push(alias.clone());
                }
                result.push(Self {
                    name: source.name.clone(),
                    kind: source.kind,
                    is_flag: source.is_flag,
                    is_open: source.is_open,
                    string_backed: source.string_backed,
                    plain_mirror: source.plain_mirror,
                    variants,
                    aliases,
                });
            }
        }
        result.sort_by(|left, right| left.name.cmp(&right.name));
        meter.exit()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_validation;

    #[test]
    fn raw_enum_capture_bounds_each_variant_and_alias_before_cloning() {
        let schema = serde_json::from_value(serde_json::json!({"modules":[{
            "name":"raw_enum", "is_package":false,
            "enums":[{"name":"raw_enum.Mode", "kind":"IntEnum",
                "is_open":true, "is_flag":true, "plain_mirror":true,
                "variants":[{"py_name":"FIRST", "value_repr":"1"}],
                "aliases":[{"py_name":"ALIAS", "target_py_name":"FIRST", "value_repr":"1"}]
            }]
        }]}))
        .expect("enum source fixture deserializes");
        let config = crate::Config::default();
        let validated = schema_validation::validate_schema(&schema, &config)
            .expect("enum source fixture validates");
        for maximum in [0, 3, 4] {
            let result = EnumSourceFacts::from_validated(
                &validated,
                &BudgetTracker::new(crate::GenerationBudget {
                    max_model_nodes: maximum,
                    ..crate::GenerationBudget::default()
                }),
            );
            if maximum < 4 {
                assert!(matches!(result,
                    Err(crate::PyBindgenError::ResourceLimitExceeded(error))
                    if error.kind == crate::ResourceKind::ModelNodes
                        && error.phase == ResourcePhase::Validation
                        && error.observed == maximum as u128 + 1
                        && error.limit == maximum as u128
                ));
            } else {
                let facts = result.expect("fixture fits the four-node budget");
                assert!(facts[0].is_open && facts[0].is_flag && facts[0].plain_mirror);
                assert_eq!(facts[0].variants[0].value_repr, "1");
                assert_eq!(facts[0].aliases[0].target_py_name, "FIRST");
            }
        }
    }
}
