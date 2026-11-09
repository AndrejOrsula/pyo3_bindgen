//! Awaited-return metadata parity through the actual capture wire DTOs.
use super::capture_fixture;
use crate::async_metadata::{AsyncCallable, AsyncRole};
use crate::schema_parity_support::schema as schema_support;
use std::collections::BTreeMap;

#[test]
fn async_wire_parity() {
    let mut projection = capture_fixture::projection();
    projection.schema.modules.push(capture_fixture::module());
    projection.async_callables = Some(
        [AsyncRole::Callable, AsyncRole::Getter]
            .into_iter()
            .map(|role| AsyncCallable {
                path: match role {
                    AsyncRole::Callable => "parity.call",
                    AsyncRole::Getter => "parity.value",
                }
                .into(),
                role,
                awaited_return: Some("int".into()),
            })
            .collect(),
    );
    let document = capture_fixture::extension(projection, BTreeMap::new(), "pyo3_bindgen.async");

    schema_support::check(
        include_str!("../../../../../schemas/async.json"),
        &[document],
        "/$defs/callable",
        &[],
    );
}
