#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    FunctionKindIr, MethodKindIr, ParameterKindIr, StubOptions, StubOutput, StubTargetProfile,
    produce_stubs,
};
use std::fmt::Write as _;
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn produce(source: &str) -> StubOutput {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_parameters").expect("temporary root");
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
fn typed_parameters_preserve_separators_defaults_and_splats() {
    use ParameterKindIr::{
        KeywordOnly, PositionalOnly, PositionalOrKeyword, VarKeyword, VarPositional,
    };

    let output = produce(
        "def call(first: int = 1, /, second: str = 's', *args: float, third: bool = True, fourth: bytes, **kwargs: int) -> str: ...\n\
         def separated(first: int, /, second: str, *, third: bool) -> None: ...\n",
    );
    assert!(output.complete(), "{:?}", output.diagnostics());
    let functions = &output.schema().modules[0].functions;
    assert_eq!(functions.len(), 2);
    let parameters = |index: usize| {
        functions[index]
            .params
            .iter()
            .map(|parameter| {
                (
                    parameter.name.as_str(),
                    parameter.kind,
                    parameter.annotation.as_str(),
                    parameter.has_default,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(functions[0].name, "sample.call");
    assert_eq!(functions[0].return_type, "str");
    assert_eq!(
        parameters(0),
        [
            ("first", PositionalOnly, "int", true),
            ("second", PositionalOrKeyword, "str", true),
            ("args", VarPositional, "float", false),
            ("third", KeywordOnly, "bool", true),
            ("fourth", KeywordOnly, "bytes", false),
            ("kwargs", VarKeyword, "int", false),
        ]
    );
    assert_eq!(functions[1].name, "sample.separated");
    assert_eq!(functions[1].return_type, "None");
    assert_eq!(
        parameters(1),
        [
            ("first", PositionalOnly, "int", false),
            ("second", PositionalOrKeyword, "str", false),
            ("third", KeywordOnly, "bool", false),
        ]
    );
}

#[test]
fn rejected_functions_stop_before_return_annotations_and_keep_diagnostic_order() {
    let output = produce(
        "async def asynchronous(value: Missing) -> Missing: ...\n\
         def generic[T](value: T) -> T: ...\n\
         class C:\n    def missing() -> Missing: ...\n",
    );
    assert!(!output.complete());
    assert_eq!(output.schema().modules[0].functions, []);
    assert_eq!(output.schema().modules[0].classes[0].methods, []);
    let diagnostics: Vec<_> = output
        .diagnostics()
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.code(),
                diagnostic.message(),
                diagnostic.path(),
                diagnostic.line(),
                diagnostic.column(),
            )
        })
        .collect();
    assert_eq!(
        diagnostics,
        [
            (
                "async_semantics",
                "async function semantics are not represented",
                Some("sample.pyi"),
                Some(1),
                Some(1),
            ),
            (
                "unsupported_type_parameters",
                "generic function type parameters are not represented",
                Some("sample.pyi"),
                Some(2),
                Some(1),
            ),
            (
                "invalid_method_receiver",
                "bound method must declare a leading positional receiver",
                Some("sample.pyi"),
                Some(4),
                Some(5),
            ),
        ]
    );
}

#[test]
fn qualified_decorators_accumulate_and_conflicts_omit_methods() {
    let output = produce(
        "class C:
    @builtins.classmethod
    def bound(cls, value: int) -> str: ...
    @builtins.staticmethod
    def static(value: int) -> str: ...
    @builtins.property
    def item(self: C = ...) -> int: ...
    @item.setter
    def item(self: C, value: int = 1) -> None: ...
    @classmethod
    @staticmethod
    def conflict(cls) -> int: ...
    @unknown
    @builtins.staticmethod
    def rejected(value: int) -> int: ...
",
    );
    assert!(!output.complete());
    let class = &output.schema().modules[0].classes[0];
    assert_eq!(class.methods.len(), 2);
    for (name, kind) in [
        ("bound", MethodKindIr::Class),
        ("static", MethodKindIr::Static),
    ] {
        let method = class
            .methods
            .iter()
            .find(|method| method.name == format!("sample.C.{name}"))
            .expect("retained method");
        assert_eq!(method.kind, FunctionKindIr::Method { method_type: kind });
        assert_eq!(method.params.len(), 1);
        assert_eq!(method.params[0].name, "value");
        assert_eq!(method.params[0].annotation, "int");
        assert_eq!(method.return_type, "str");
    }
    assert_eq!(class.properties.len(), 1);
    assert_eq!(class.properties[0].name, "item");
    assert_eq!(class.properties[0].py_type, "int");
    assert_eq!(class.properties[0].setter_type.as_deref(), Some("int"));
    assert!(!class.properties[0].readonly);
    let diagnostics: Vec<_> = output
        .diagnostics()
        .iter()
        .map(|diagnostic| (diagnostic.code(), diagnostic.line()))
        .collect();
    assert_eq!(
        diagnostics,
        [
            ("unsupported_decorator", Some(10)),
            ("unsupported_decorator", Some(13)),
        ]
    );
}

#[test]
fn typed_accessor_patterns_require_fixed_positional_arguments() {
    for (getter, setter, getter_valid, setter_valid) in [
        ("self: C = ...", Some("self: C, value: int = 1"), true, true),
        ("*args: C, self: C", None, false, false),
        ("**kwargs: C", None, false, false),
        ("*, self: C", None, false, false),
        ("self", Some("self, *args: int"), true, false),
        ("self", Some("self, **kwargs: int"), true, false),
        ("self", Some("self, *, value: int = 1"), true, false),
    ] {
        let mut source = format!("class C:\n    @property\n    def item({getter}) -> int: ...\n");
        if let Some(setter) = setter {
            writeln!(
                source,
                "    @item.setter\n    def item({setter}) -> None: ..."
            )
            .expect("append setter");
        }
        let output = produce(&source);
        assert_eq!(output.complete(), getter_valid && setter_valid, "{source}");
        let properties = &output.schema().modules[0].classes[0].properties;
        assert_eq!(properties.len(), usize::from(getter_valid), "{source}");
        if getter_valid {
            assert_eq!(properties[0].py_type, "int");
            assert_eq!(properties[0].readonly, !setter_valid);
            assert_eq!(
                properties[0].setter_type.as_deref(),
                setter_valid.then_some("int")
            );
        }
        let codes: Vec<_> = output
            .diagnostics()
            .iter()
            .map(pyo3_bindgen_engine::StubDiagnostic::code)
            .collect();
        let expected = match (getter_valid, setter_valid) {
            (false, _) => vec!["invalid_property_getter"],
            (true, false) => vec!["invalid_property_setter"],
            (true, true) => Vec::new(),
        };
        assert_eq!(codes, expected, "{source}");
    }
}
