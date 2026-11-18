//! Shared support loaded once by the engine's unit-test crate.
use crate::{FunctionKindIr, MethodKindIr, ParameterKindIr};
use std::thread;
#[path = "callable.rs"]
pub(crate) mod callable;
#[path = "config.rs"]
pub(crate) mod config;
#[path = "mod.rs"]
pub(crate) mod schema;

#[test]
fn schema_parity_covers_property_names() {
    let schema = serde_json::json!({
        "type": "object",
        "propertyNames": {"enum": ["left", "right"]},
        "additionalProperties": {"type": "integer"}
    });
    schema::assert_parity(&schema, &[serde_json::json!({"left": 1, "right": 2})], &[]);
    for incomplete in [serde_json::json!({"left": 1}), serde_json::json!({})] {
        let failure = thread::scope(|scope| {
            scope
                .spawn(|| {
                    schema::assert_parity(&schema, &[incomplete], &[]);
                })
                .join()
        });
        assert!(
            failure.is_err(),
            "property-name coverage must be exhaustive"
        );
    }
}
