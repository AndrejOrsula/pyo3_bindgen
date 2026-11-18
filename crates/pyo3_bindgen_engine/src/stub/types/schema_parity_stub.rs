//! Producer field parity. `SchemaIr` itself is checked by `schema_ir_parity`.
use super::*;
use crate::MethodKindIr;
use crate::schema_parity_support::schema as schema_support;
use serde_json::Value;

use crate::schema_parity_support::callable as callable_fixture;
use jsonschema::draft202012;

fn signature() -> StubOverloadSignature {
    StubOverloadSignature {
        parameters: callable_fixture::parameter_kinds()
            .into_iter()
            .map(|kind| {
                let kind = callable_fixture::parameter_name(kind);
                StubOverloadParameter {
                    name: kind.into(),
                    kind,
                    annotation: "int".into(),
                    has_default: true,
                }
            })
            .collect(),
        return_type: "str".into(),
    }
}

fn overload(kind: FunctionKindIr) -> StubOverload {
    let name = callable_fixture::function_name(&kind);
    StubOverload {
        path: format!("parity.{name}"),
        kind,
        signatures: vec![signature(), signature()],
    }
}

fn document() -> Value {
    let schema = SchemaIr { modules: vec![] };
    let sources = [StubSource {
        path: "parity.pyi".into(),
        sha256: "0".repeat(64),
        bytes: 1,
    }];
    let diagnostics = [StubDiagnostic {
        code: "parity".into(),
        message: "diagnostic".into(),
        path: Some("parity.pyi".into()),
        line: Some(1),
        column: Some(1),
    }];
    let overloads: Vec<_> = callable_fixture::kinds()
        .into_iter()
        .map(overload)
        .collect();
    serde_json::to_value(StubEnvelope {
        schema: &schema,
        extensions: StubExtensions {
            stub: StubManifest {
                producer_version: "0.6.0",
                target: TargetDocument {
                    python_major: 3,
                    python_minor: 12,
                    platform: "linux",
                },
                schema_identity: SchemaIdentity {
                    algorithm: SCHEMA_HASH_ALGORITHM,
                    sha256: "0".repeat(64),
                    bytes: 1,
                },
                sources: &sources,
                complete: false,
                diagnostics: &diagnostics,
                overloads: &overloads,
            },
        },
    })
    .unwrap()
}

#[test]
fn stub_wire_parity() {
    let documents = [document()];
    schema_support::check(
        include_str!("../../../../../schemas/stub.json"),
        &documents,
        "/$defs/producer",
        &[],
    );
}

#[test]
fn unknown_method_kind_is_outside_stub_wire_contract() {
    // The shared IR enum includes Unknown; the stub producer's restricted wire enum excludes it.
    let schema: Value =
        serde_json::from_str(include_str!("../../../../../schemas/stub.json")).unwrap();
    let mut document = document();
    document["extensions"]["pyo3_bindgen.stub"]["overloads"][0] =
        serde_json::to_value(overload(FunctionKindIr::Method {
            method_type: MethodKindIr::Unknown,
        }))
        .unwrap();
    assert!(
        !draft202012::new(
            &serde_json::json!({"$defs": schema["$defs"], "$ref": "#/$defs/overload"})
        )
        .unwrap()
        .is_valid(&document["extensions"]["pyo3_bindgen.stub"]["overloads"][0])
    );
}
