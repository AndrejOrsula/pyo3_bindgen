//! Correlated overload parity through capture's actual borrowed wire records.
use super::capture_fixture;
use crate::overload::{OverloadGroup, OverloadSignature};
use crate::schema_parity_support::schema as schema_support;
use crate::{FunctionKindIr, MethodKindIr, ParameterIr};
use std::collections::BTreeMap;

use crate::schema_parity_support::callable as callable_fixture;

fn group(kind: FunctionKindIr) -> OverloadGroup {
    let name = callable_fixture::function_name(&kind);
    OverloadGroup {
        path: format!("parity.{name}"),
        kind,
        signatures: vec![
            OverloadSignature {
                parameters: callable_fixture::parameter_kinds()
                    .into_iter()
                    .map(|kind| {
                        let name = callable_fixture::parameter_name(kind);
                        ParameterIr {
                            name: name.into(),
                            kind,
                            annotation: "int".into(),
                            has_default: true,
                        }
                    })
                    .collect(),
                return_type: "int".into(),
            },
            OverloadSignature {
                parameters: callable_fixture::parameter_kinds()
                    .into_iter()
                    .map(|kind| {
                        let name = callable_fixture::parameter_name(kind);
                        ParameterIr {
                            name: name.into(),
                            kind,
                            annotation: "int".into(),
                            has_default: true,
                        }
                    })
                    .collect(),
                return_type: "str".into(),
            },
        ],
    }
}

#[test]
fn overloads_wire_parity() {
    let mut projection = capture_fixture::projection();
    let groups = callable_fixture::kinds().into_iter().map(group).collect();
    projection.overloads = Some(groups);
    let document =
        capture_fixture::extension(projection, BTreeMap::new(), "pyo3_bindgen.overloads");

    schema_support::check(
        include_str!("../../../../../schemas/overloads.json"),
        &[document],
        "/$defs/signature",
        &[],
    );
}

#[test]
fn unknown_method_kind_is_outside_overload_wire_contract() {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../../../schemas/overloads.json")).unwrap();
    let value = serde_json::to_value(FunctionKindIr::Method {
        method_type: MethodKindIr::Unknown,
    })
    .unwrap();
    let fragment = serde_json::json!({"$defs": schema["$defs"], "$ref": "#/$defs/function_kind"});
    assert!(
        !jsonschema::draft202012::new(&fragment)
            .unwrap()
            .is_valid(&value)
    );
}
