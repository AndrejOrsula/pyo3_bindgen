//! Nested ownership parity through capture's function-local manifest and owner DTOs.
use super::capture_fixture;
use crate::schema_parity_support::schema as schema_support;
use std::collections::BTreeMap;

#[test]
fn nested_classes_wire_parity() {
    let mut projection = capture_fixture::projection();
    projection.nested_owners = Some(BTreeMap::from([(
        "parity.Outer.Inner".into(),
        "parity.Outer".into(),
    )]));
    let document =
        capture_fixture::extension(projection, BTreeMap::new(), "pyo3_bindgen.nested_classes");

    schema_support::check(
        include_str!("../../../../../schemas/nested_classes.json"),
        &[document],
        "/$defs/owner",
        &[],
    );
}
