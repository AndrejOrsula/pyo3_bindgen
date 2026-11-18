#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    ImportIr, PropertyIr, StubOptions, StubOutput, StubTargetProfile, produce_stubs,
};
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn produce(source: &str) -> StubOutput {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_bindings").expect("temporary root");
    fs::write(root.path().join("sample.pyi"), source).expect("write stub");
    produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").expect("valid target"))
            .with_source_root(root.path())
            .with_module_name("sample")
            .allow_partial(true),
    )
    .expect("partial stub output")
}

type Diagnostic<'a> = (
    &'a str,
    &'a str,
    Option<&'a str>,
    Option<usize>,
    Option<usize>,
);

fn diagnostics(output: &StubOutput) -> Vec<Diagnostic<'_>> {
    output
        .diagnostics()
        .iter()
        .map(|item| {
            (
                item.code(),
                item.message(),
                item.path(),
                item.line(),
                item.column(),
            )
        })
        .collect()
}

#[test]
fn relative_import_above_the_package_reports_its_exact_location() {
    let output = produce("from ..missing import Value\ndef kept() -> int: ...\n");
    assert!(!output.complete());
    assert_eq!(
        diagnostics(&output),
        [(
            "unresolved_import",
            "cannot resolve import \"..missing\" from module sample",
            Some("sample.pyi"),
            Some(1),
            Some(1),
        )]
    );
    let functions = &output.schema().modules[0].functions;
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].name, "sample.kept");
    assert_eq!(functions[0].return_type, "int");
}

#[test]
fn unicode_import_bindings_report_both_items_in_source_order() {
    let output = produce("import typing as π\nfrom collections import π\n");
    assert!(!output.complete());
    assert_eq!(
        diagnostics(&output),
        [
            (
                "unsupported_alias_name",
                "import alias 'π' is outside the supported identifier subset",
                Some("sample.pyi"),
                Some(1),
                Some(8),
            ),
            (
                "unsupported_alias_name",
                "import alias 'π' is outside the supported identifier subset",
                Some("sample.pyi"),
                Some(2),
                Some(25),
            ),
        ]
    );
    assert_eq!(output.schema().modules[0].imports, Vec::<ImportIr>::new());
}

#[test]
fn nonidentifier_assignments_do_not_create_definition_collisions() {
    let output = produce("holder.value = 1\nholder.value = 2\ndef kept() -> int: ...\n");
    assert!(!output.complete());
    assert_eq!(
        diagnostics(&output),
        [
            (
                "unsupported_assignment",
                "unannotated module assignment is omitted",
                Some("sample.pyi"),
                Some(1),
                Some(1),
            ),
            (
                "unsupported_assignment",
                "unannotated module assignment is omitted",
                Some("sample.pyi"),
                Some(2),
                Some(1),
            ),
        ]
    );
    let functions = &output.schema().modules[0].functions;
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].name, "sample.kept");
    assert_eq!(
        output.schema().modules[0].properties,
        Vec::<PropertyIr>::new()
    );
}

#[test]
fn builtin_star_import_reports_only_the_wildcard_diagnostic() {
    let output = produce("from typing import *\n");
    assert!(!output.complete());
    assert_eq!(
        diagnostics(&output),
        [(
            "unsupported_star_import",
            "star imports are not represented by static stub acquisition",
            Some("sample.pyi"),
            Some(1),
            Some(20),
        )]
    );
    assert_eq!(output.schema().modules[0].imports, Vec::<ImportIr>::new());
}

#[test]
fn selected_guard_declarations_shadow_imports_and_unselected_ones_do_not() {
    let output = produce(
        "import sys\nfrom typing import Any as Shadowed, Any as Kept\nif sys.version_info >= (3, 8):\n    class Shadowed: ...\nelse:\n    class Kept: ...\n",
    );
    let shadowing: Vec<_> = diagnostics(&output)
        .into_iter()
        .filter(|(code, ..)| *code == "ambiguous_alias")
        .collect();
    assert_eq!(
        shadowing,
        [(
            "ambiguous_alias",
            "local declaration 'Shadowed' shadows an imported or aliased type binding; the competing binding was omitted",
            Some("sample.pyi"),
            Some(4),
            Some(5),
        )]
    );
}
