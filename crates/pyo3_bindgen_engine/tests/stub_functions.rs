#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    FunctionKindIr, ParameterKindIr, StubDiagnostic, StubFailure, StubOptions, StubOutput,
    StubTargetProfile, produce_stubs,
};
use std::fmt::Write as _;
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn produce(source: &str, partial: bool) -> Result<StubOutput, StubFailure> {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_functions").unwrap();
    fs::write(root.path().join("sample.pyi"), source).unwrap();
    produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").unwrap())
            .with_source_root(root.path())
            .with_module_name("sample")
            .allow_partial(partial),
    )
}

#[test]
fn orphan_property_decorators_diagnose_and_omit_only_the_decorated_function() {
    for decorator in ["property", "value.setter"] {
        let source = format!("def kept() -> int: ...\n@{decorator}\ndef value(self) -> str: ...\n");
        assert!(
            matches!(produce(&source, false), Err(StubFailure::Incomplete(_))),
            "{decorator}"
        );
        let output = produce(&source, true).unwrap();
        assert!(!output.complete(), "{decorator}");
        let functions = &output.schema().modules[0].functions;
        assert_eq!(functions.len(), 1, "{decorator}");
        assert_eq!(functions[0].name, "sample.kept");
        assert_eq!(functions[0].return_type, "int");
        let diagnostics: Vec<_> = output
            .diagnostics()
            .iter()
            .map(|diagnostic| (diagnostic.code(), diagnostic.path(), diagnostic.line()))
            .collect();
        assert_eq!(
            diagnostics,
            [("orphan_property", Some("sample.pyi"), Some(2))]
        );
    }
}

#[test]
fn unannotated_parameters_retain_names_kinds_and_defaults() {
    use ParameterKindIr::{
        KeywordOnly, PositionalOnly, PositionalOrKeyword, VarKeyword, VarPositional,
    };
    type Parameter = (&'static str, ParameterKindIr, bool);
    type Case = (&'static str, &'static [Parameter]);
    let cases: &[Case] = &[
        ("value=1", &[("value", PositionalOrKeyword, true)]),
        (
            "first=1, /, second=2, *, third=3",
            &[
                ("first", PositionalOnly, true),
                ("second", PositionalOrKeyword, true),
                ("third", KeywordOnly, true),
            ],
        ),
        (
            "first, /, second, *args, third, fourth=4, **kwargs",
            &[
                ("first", PositionalOnly, false),
                ("second", PositionalOrKeyword, false),
                ("args", VarPositional, false),
                ("third", KeywordOnly, false),
                ("fourth", KeywordOnly, true),
                ("kwargs", VarKeyword, false),
            ],
        ),
        (
            "*args, **kwargs",
            &[
                ("args", VarPositional, false),
                ("kwargs", VarKeyword, false),
            ],
        ),
    ];
    for &(parameters, expected) in cases {
        let output = produce(&format!("def call({parameters}) -> int: ...\n"), false).unwrap();
        assert!(
            output.complete(),
            "{parameters}: {:?}",
            output.diagnostics()
        );
        let functions = &output.schema().modules[0].functions;
        assert_eq!(functions.len(), 1, "{parameters}");
        let function = &functions[0];
        assert_eq!(function.name, "sample.call");
        assert_eq!(function.kind, FunctionKindIr::Function);
        assert_eq!(function.return_type, "int");
        let actual: Vec<_> = function
            .params
            .iter()
            .map(|parameter| {
                assert_eq!(parameter.annotation, "", "{parameters}");
                (
                    parameter.name.as_str(),
                    parameter.kind,
                    parameter.has_default,
                )
            })
            .collect();
        assert_eq!(actual, expected, "{parameters}");
    }
}

#[test]
fn abstract_and_final_decorators_preserve_callable_ir() {
    for decorator in ["abstractmethod", "final", "typing.final"] {
        let source = format!(
            "from typing import final\nimport typing\n\n@{decorator}\ndef call(value: int) -> str: ...\n\nclass C:\n    @{decorator}\n    def call(self, value: int) -> str: ...\n"
        );
        let output = produce(&source, false).unwrap();
        assert!(output.complete(), "{decorator}: {:?}", output.diagnostics());
        let module = &output.schema().modules[0];
        assert_eq!(module.functions.len(), 1, "{decorator}");
        assert_eq!(module.classes.len(), 1, "{decorator}");
        assert_eq!(module.classes[0].methods.len(), 1, "{decorator}");
        for (function, name) in [
            (&module.functions[0], "sample.call"),
            (&module.classes[0].methods[0], "sample.C.call"),
        ] {
            assert_eq!(function.name, name);
            assert_eq!(function.return_type, "str");
            let value = function.params.last().unwrap();
            assert_eq!(value.name, "value");
            assert_eq!(value.annotation, "int");
        }
    }
}

#[test]
fn property_accessors_require_fixed_positional_receivers_and_values() {
    type Case = (&'static str, Option<&'static str>, bool, bool);
    let cases: &[Case] = &[
        ("self", Some("self, value: int"), true, true),
        ("self, /", Some("self, value: int, /"), true, true),
        ("self: C, /", Some("self: C, /, value: int"), true, true),
        ("self=...", Some("self, value: int = 1"), true, true),
        ("*, self", None, false, false),
        ("self", Some("*, self, value: int"), true, false),
        ("self, *args", None, false, false),
        ("self, **kwargs", None, false, false),
        ("*args, self", None, false, false),
        ("self", Some("self, value: int, *args"), true, false),
        ("self", Some("self, value: int, **kwargs"), true, false),
    ];
    for &(getter, setter, valid_getter, valid_setter) in cases {
        let mut source = format!(
            "class C:\n    @property\n    def kept(self) -> str: ...\n    @property\n    def item({getter}) -> int: ...\n"
        );
        if let Some(setter) = setter {
            writeln!(
                source,
                "    @item.setter\n    def item({setter}) -> None: ..."
            )
            .unwrap();
        }
        let valid = valid_getter && (setter.is_none() || valid_setter);
        if !valid {
            assert!(
                matches!(produce(&source, false), Err(StubFailure::Incomplete(_))),
                "{getter}, {setter:?}"
            );
        }
        let output = produce(&source, true).unwrap();
        assert_eq!(output.complete(), valid, "{getter}, {setter:?}");
        let properties = &output.schema().modules[0].classes[0].properties;
        assert_eq!(properties.len(), 1 + usize::from(valid_getter));
        let kept = properties
            .iter()
            .find(|property| property.name == "kept")
            .unwrap();
        assert_eq!(kept.py_type, "str");
        assert!(kept.readonly);
        if valid_getter {
            let item = properties
                .iter()
                .find(|property| property.name == "item")
                .unwrap();
            assert_eq!(item.py_type, "int");
            assert_eq!(item.readonly, !valid_setter);
            assert_eq!(item.setter_type.as_deref(), valid_setter.then_some("int"));
        }
        let codes: Vec<_> = output
            .diagnostics()
            .iter()
            .map(StubDiagnostic::code)
            .collect();
        let expected = if !valid_getter {
            vec!["invalid_property_getter"]
        } else if !valid_setter && setter.is_some() {
            vec!["invalid_property_setter"]
        } else {
            Vec::new()
        };
        assert_eq!(codes, expected, "{getter}, {setter:?}");
    }
}
