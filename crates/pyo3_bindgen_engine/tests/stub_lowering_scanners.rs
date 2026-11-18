#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{StubOptions, StubOutput, StubTargetProfile, produce_stubs};
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn produce(source: &str) -> StubOutput {
    let root =
        bounded_consumer::OwnedTempDir::allocate("stub_lowering_scanners").expect("temporary root");
    fs::write(root.path().join("sample.pyi"), source).expect("write stub");
    produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").expect("valid target"))
            .with_source_root(root.path())
            .with_module_name("sample")
            .allow_partial(true),
    )
    .expect("partial stub output")
}

#[test]
fn quoted_qualifiers_ignore_nested_delimiters_and_escaped_quotes() {
    let output = produce(
        r#"from typing import Final, Literal
class Values:
    nested: 'Final[tuple[(int, str)]]'
    mapping: "Final[dict[str, {'key': int}]]"
    quoted: 'Final[Literal["a,b]"]]'
    escaped: r'Final[Literal["a\"],b"]]'
"#,
    );
    let properties = &output.schema().modules[0].classes[0].properties;
    assert_eq!(
        properties
            .iter()
            .map(|property| property.name.as_str())
            .collect::<Vec<_>>(),
        ["escaped", "mapping", "nested", "quoted"],
        "{:?}",
        output.diagnostics(),
    );
    assert!(properties.iter().all(|property| property.readonly));
}

#[test]
fn quoted_qualifiers_reject_missing_closers_commas_and_trailing_text() {
    let output = produce(
        r"from typing import Final
class Values:
    unclosed: 'Final[int'
    multiple: 'Final[int, str]'
    trailing: 'Final[int] tail'
    missing: 'Final'
    empty: 'Final[]'
    tuple: 'Final[()]'
    unmatched: 'Final[dict[str, int}]'
",
    );
    assert_eq!(output.schema().modules[0].classes[0].properties, []);
    assert_eq!(output.diagnostics().len(), 7);
    assert!(
        output
            .diagnostics()
            .iter()
            .all(|diagnostic| diagnostic.code() == "unsupported_typing")
    );
}

#[test]
fn subscript_qualifiers_keep_nested_commas_and_reject_outer_commas() {
    let output = produce(
        r"import typing as t
class Values:
    nested: t.Final[tuple[int, str]]
    outer: t.Final[int, str]
    tuple: t.Final[(int, str)]
",
    );
    let properties = &output.schema().modules[0].classes[0].properties;
    assert_eq!(properties.len(), 1, "{:?}", output.diagnostics());
    assert_eq!(properties[0].name, "nested");
    assert_eq!(properties[0].py_type, "tuple[int, str]");
    assert!(properties[0].readonly);
    assert_eq!(output.diagnostics().len(), 2);
}

#[test]
fn unsupported_module_statements_leave_later_declarations_intact() {
    let output = produce("assert True\ndef kept() -> int: ...\n");
    let functions = &output.schema().modules[0].functions;
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0].name, "sample.kept");
    let diagnostics = output.diagnostics();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code(), "unsupported_statement");
    assert_eq!(diagnostics[0].message(), "unsupported statement is omitted");
    assert_eq!(diagnostics[0].line(), Some(1));
    assert_eq!(diagnostics[0].column(), Some(1));
}

#[test]
fn overloads_of_an_omitted_class_lose_their_owner() {
    let output = produce(
        "from typing import overload\nclass Owner:\n    @overload\n    @staticmethod\n    def make(value: int) -> int: ...\n    @overload\n    @staticmethod\n    def make(value: str) -> str: ...\nOwner: int\n",
    );
    assert_eq!(output.schema().modules[0].classes, []);
    assert_eq!(output.overloads(), []);
    assert_eq!(
        output
            .diagnostics()
            .iter()
            .map(pyo3_bindgen_engine::StubDiagnostic::code)
            .collect::<Vec<_>>(),
        ["overload_noncallable_collision", "ambiguous_definition"],
    );
}

#[test]
fn subscript_scanner_ignores_quoted_commas_closers_and_escapes() {
    let output = produce(
        r#"import typing as t
class Values:
    quoted: t.Final[tuple["a,b]", str]]
    escaped: t.Final[tuple["a\"],b", str]]
"#,
    );
    let properties = &output.schema().modules[0].classes[0].properties;
    assert_eq!(
        properties
            .iter()
            .map(|property| property.name.as_str())
            .collect::<Vec<_>>(),
        ["escaped", "quoted"],
        "{:?}",
        output.diagnostics(),
    );
    assert!(properties.iter().all(|property| property.readonly));
}

#[test]
fn method_overloads_are_kept_beside_a_same_named_module_function() {
    let output = produce(
        r"from typing import overload
def f(x: int) -> int: ...
class sample:
    @overload
    def f(self, x: int) -> int: ...
    @overload
    def f(self, x: str) -> str: ...
",
    );
    assert_eq!(
        output
            .overloads()
            .iter()
            .map(pyo3_bindgen_engine::StubOverload::path)
            .collect::<Vec<_>>(),
        ["sample.sample.f"],
        "{:?}",
        output.diagnostics(),
    );
    assert!(
        output
            .diagnostics()
            .iter()
            .all(|diagnostic| diagnostic.code() != "overload_noncallable_collision"),
        "{:?}",
        output.diagnostics(),
    );
}
