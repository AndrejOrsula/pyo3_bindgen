#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{StubFailure, StubLimits, StubOptions, StubTargetProfile, produce_stubs};
use std::fmt::Write as _;
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

#[test]
fn opaque_ancestors_stop_lookup_before_older_callable_declarations() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_opaque_ancestor")
        .expect("fixture directory");
    fs::write(
        temp.path().join("opaque.pyi"),
        "from typing import overload\nclass Root:\n    @staticmethod\n    def choose() -> int: ...\n    @overload\n    @staticmethod\n    def make(value: int) -> int: ...\n    @overload\n    @staticmethod\n    def make(value: str) -> str: ...\nclass Barrier(Root):\n    if dynamic_guard:\n        ...\nclass Child(Barrier): ...\nclass Direct(Root): ...\n",
    )
    .expect("write fixture");
    let profile = StubTargetProfile::try_new(3, 12, "linux").expect("valid profile");
    let output = produce_stubs(
        StubOptions::new(profile)
            .with_source_root(temp.path())
            .with_module_name("opaque")
            .allow_partial(true),
    )
    .expect("partial output");
    let class = |name: &str| {
        output
            .schema()
            .modules
            .iter()
            .flat_map(|module| &module.classes)
            .find(|class| class.name == name)
            .unwrap_or_else(|| panic!("{name} class"))
    };
    // Control: without the opaque barrier, the same declarations are inherited.
    let direct = class("opaque.Direct");
    assert!(
        direct
            .methods
            .iter()
            .any(|method| method.name == "opaque.Direct.choose"),
        "{:?}",
        direct.methods
    );
    assert!(
        output
            .overloads()
            .iter()
            .any(|group| group.path() == "opaque.Direct.make")
    );
    let child = class("opaque.Child");
    assert_eq!(child.base_classes, ["opaque.Barrier"]);
    assert!(child.methods.is_empty(), "{:?}", child.methods);
    assert!(
        !output
            .overloads()
            .iter()
            .any(|group| group.path().starts_with("opaque.Child."))
    );
    assert!(
        output
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code() == "conditional_class_member")
    );
}

#[test]
fn c3_resource_exhaustion_remains_a_limit_even_when_partial_output_is_allowed() {
    let temp =
        bounded_consumer::OwnedTempDir::allocate("stub_c3_limit").expect("fixture directory");
    let mut source = String::from("class C0: ...\n");
    for index in 1..60 {
        writeln!(source, "class C{index}(C{}): ...", index - 1).expect("append class");
    }
    fs::write(temp.path().join("chain.pyi"), source).expect("write fixture");
    let profile = StubTargetProfile::try_new(3, 12, "linux").expect("valid profile");
    let result = produce_stubs(
        StubOptions::new(profile)
            .with_source_root(temp.path())
            .with_module_name("chain")
            .allow_partial(true)
            .with_limits(StubLimits::default().with_max_total_bytes(16_384)),
    );
    assert!(
        matches!(result, Err(StubFailure::Limit(ref message))
        if message.starts_with("inherited class hierarchy exceeded its configured bound: ")),
        "{result:?}"
    );
}
