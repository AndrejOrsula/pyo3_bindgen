#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    FunctionIr, PropertyIr, StubOptions, StubOutput, StubTargetProfile, produce_stubs,
};
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn produce(source: &str) -> StubOutput {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_classes").expect("temporary root");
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
fn generic_class_header_keeps_own_members_and_exact_diagnostic() {
    let output = produce("class C[T]:\n    kept: int\n");
    assert!(!output.complete());
    assert_eq!(
        diagnostics(&output),
        [(
            "unsupported_type_parameters",
            "generic class type parameters are not represented",
            Some("sample.pyi"),
            Some(1),
            Some(1),
        )]
    );
    let class = &output.schema().modules[0].classes[0];
    assert_eq!(class.name, "sample.C");
    assert_eq!(class.properties.len(), 1);
    assert_eq!(class.properties[0].name, "kept");
    assert_eq!(class.properties[0].py_type, "int");
}

#[test]
fn decorated_nested_class_is_diagnosed_as_a_member_declaration() {
    let output = produce("class Outer:\n    @staticmethod\n    class Inner: ...\n    kept: int\n");
    assert_eq!(
        diagnostics(&output),
        [(
            "unsupported_declaration",
            "class member declaration is unsupported",
            Some("sample.pyi"),
            Some(2),
            Some(5),
        )]
    );
    let classes = &output.schema().modules[0].classes;
    assert_eq!(classes.len(), 1);
    assert_eq!(classes[0].methods, Vec::<FunctionIr>::new());
    assert_eq!(classes[0].properties.len(), 1);
    assert_eq!(classes[0].properties[0].name, "kept");
}

#[test]
fn orphan_setter_and_duplicate_method_keep_diagnostics_and_later_slot() {
    let output = produce(
        "class C:\n    def first(self) -> int: ...\n    def second(self) -> bool: ...\n    def first(self) -> str: ...\n    @missing.setter\n    def replacement(self, value: int) -> None: ...\n    kept: int\n",
    );
    assert_eq!(
        diagnostics(&output),
        [
            (
                "duplicate_declaration",
                "duplicate method declaration is not marked as an overload; the later declaration was retained",
                Some("sample.pyi"),
                Some(4),
                Some(5),
            ),
            (
                "orphan_property_setter",
                "property setter has no supported getter",
                Some("sample.pyi"),
                Some(5),
                Some(5),
            ),
        ]
    );
    let class = &output.schema().modules[0].classes[0];
    let methods: Vec<_> = class
        .methods
        .iter()
        .map(|method| (method.name.as_str(), method.return_type.as_str()))
        .collect();
    assert_eq!(
        methods,
        [("sample.C.first", "str"), ("sample.C.second", "bool")]
    );
    assert_eq!(class.properties.len(), 1);
    assert_eq!(class.properties[0].name, "kept");
}

#[test]
fn unknown_class_suite_blocks_inherited_dispatch_through_descendants() {
    let output = produce(
        "class Base:\n    @staticmethod\n    def inherited() -> int: ...\nclass Barrier(Base):\n    while False:\n        pass\n    kept: int\nclass Child(Barrier): ...\nclass Direct(Base): ...\n",
    );
    assert_eq!(
        diagnostics(&output),
        [(
            "unsupported_class_member",
            "unsupported class member is omitted",
            Some("sample.pyi"),
            Some(5),
            Some(5),
        )]
    );
    let classes = &output.schema().modules[0].classes;
    let barrier = classes
        .iter()
        .find(|class| class.name == "sample.Barrier")
        .expect("barrier");
    assert_eq!(barrier.methods, Vec::<FunctionIr>::new());
    assert_eq!(barrier.properties[0].name, "kept");
    let child = classes
        .iter()
        .find(|class| class.name == "sample.Child")
        .expect("child");
    assert_eq!(child.methods, Vec::<FunctionIr>::new());
    assert_eq!(child.base_classes, ["sample.Barrier"]);
    let direct = classes
        .iter()
        .find(|class| class.name == "sample.Direct")
        .expect("direct child");
    assert_eq!(direct.methods[0].name, "sample.Direct.inherited");
}

#[test]
fn repeated_class_aliases_restore_module_bindings_and_remove_temporary_names() {
    let output = produce(
        "from typing import TypeAlias\nValue: TypeAlias = int\nclass C:\n    def before(self, value: Value) -> Value: ...\n    Value: TypeAlias = str\n    Value: TypeAlias = bytes\n    Missing: TypeAlias = int\n    def after(self, value: Value) -> Value: ...\nclass D:\n    def restored(self, value: Value) -> Value: ...\n    def absent(self, value: Missing) -> Missing: ...\n",
    );
    let expected = [5, 6, 7].map(|line| {
        (
            "unsupported_type_alias_scope",
            "class-scoped TypeAlias declarations are not represented",
            Some("sample.pyi"),
            Some(line),
            Some(5),
        )
    });
    assert_eq!(diagnostics(&output), expected);
    let classes = &output.schema().modules[0].classes;
    let methods: Vec<_> = classes
        .iter()
        .flat_map(|class| &class.methods)
        .map(|method| {
            (
                method.name.as_str(),
                method.params[1].annotation.as_str(),
                method.return_type.as_str(),
            )
        })
        .collect();
    assert_eq!(
        methods,
        [
            ("sample.C.before", "int", "int"),
            ("sample.C.after", "Any", "Any"),
            ("sample.D.restored", "int", "int"),
            ("sample.D.absent", "Missing", "Missing"),
        ]
    );
    assert!(classes.iter().all(|class| class.properties.is_empty()));
}

#[test]
fn nonidentifier_class_alias_does_not_shadow_the_module_alias() {
    let output = produce(
        "from typing import TypeAlias\nValue: TypeAlias = int\nclass C:\n    holder.Value: TypeAlias = str\n    def kept(self, value: Value) -> Value: ...\n",
    );
    assert_eq!(
        diagnostics(&output),
        [(
            "unsupported_type_alias_scope",
            "class-scoped TypeAlias declarations are not represented",
            Some("sample.pyi"),
            Some(4),
            Some(5),
        )]
    );
    let class = &output.schema().modules[0].classes[0];
    assert_eq!(class.properties, Vec::<PropertyIr>::new());
    assert_eq!(class.methods.len(), 1);
    assert_eq!(class.methods[0].params[1].annotation, "int");
    assert_eq!(class.methods[0].return_type, "int");
}

#[test]
fn mixed_header_clears_valid_bases_and_member_diagnostics_keep_source_order() {
    let output = produce(
        "class Base: ...\nclass C(Base, metaclass=Meta):\n    import os\n    type T = int\n    pass\n    if FLAG:\n        x: int\n    class Inner: ...\n    def kept(self) -> int: ...\n",
    );
    assert!(!output.complete());
    let codes: Vec<_> = diagnostics(&output)
        .into_iter()
        .map(|(code, _, _, line, column)| (code, line, column))
        .collect();
    assert_eq!(
        codes,
        [
            ("unsupported_class_header", Some(2), Some(15)),
            ("unsupported_class_member", Some(3), Some(5)),
            ("unsupported_type_alias_scope", Some(4), Some(5)),
            ("conditional_class_member", Some(6), Some(5)),
            ("nested_class", Some(8), Some(5)),
        ]
    );
    let class = output.schema().modules[0]
        .classes
        .iter()
        .find(|class| class.name == "sample.C")
        .expect("class C");
    assert!(class.base_classes.is_empty(), "{:?}", class.base_classes);
    assert_eq!(class.methods.len(), 1);
    assert_eq!(class.methods[0].name, "sample.C.kept");
}
