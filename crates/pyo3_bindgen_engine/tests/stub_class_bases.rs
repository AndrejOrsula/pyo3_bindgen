#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{Codegen, StubFailure, StubOptions, StubTargetProfile};
use std::fs;
use std::path::Path;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn profile() -> StubTargetProfile {
    StubTargetProfile::new(3, 12, "linux").unwrap()
}

fn write_source(root: &Path, name: &str, source: &str) {
    fs::write(root.join(name), source).unwrap();
}

#[test]
fn unsupported_class_bases_fail_strict_and_are_omitted_in_partial_ir() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_class_bases").unwrap();
    write_source(
        temp.path(),
        "bases.pyi",
        "class Base: ...\nclass Parameterized(Base[int]): ...\nclass Descendant(Parameterized): ...\nclass Dynamic(factory()): ...\nclass DynamicAttribute(factory().Base): ...\nclass Metaclass(Base, metaclass=Meta): ...\n",
    );
    let options = StubOptions::new(profile())
        .with_source_root(temp.path())
        .with_module_name("bases");

    assert!(
        matches!(
            pyo3_bindgen_engine::produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ),
        "unsupported class bases should fail strict stub parsing"
    );

    let partial = pyo3_bindgen_engine::produce_stubs(options.allow_partial(true)).unwrap();
    assert!(!partial.complete());
    assert_eq!(partial.diagnostics().len(), 4);
    let module = partial
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "bases")
        .unwrap();
    for name in ["Parameterized", "Dynamic", "DynamicAttribute", "Metaclass"] {
        let class = module
            .classes
            .iter()
            .find(|class| class.name == format!("bases.{name}"))
            .unwrap();
        assert!(
            class.base_classes.is_empty(),
            "{}: {:?}",
            class.name,
            class.base_classes
        );
    }
    assert!(
        module
            .classes
            .iter()
            .any(|class| class.name == "bases.Base")
    );
    let descendant = module
        .classes
        .iter()
        .find(|class| class.name == "bases.Descendant")
        .unwrap();
    assert_eq!(descendant.base_classes, ["bases.Parameterized"]);
    let generated = Codegen::default()
        .modules_from_stub(partial)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(generated.report.complete);
    assert!(generated.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "stub_source_incomplete"
            && diagnostic.path.as_deref() == Some("pyo3_bindgen.stub")
    }));
}

#[test]
fn aliased_nominal_class_bases_remain_resolved_and_replayable() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_class_base_alias").unwrap();
    write_source(temp.path(), "base_types.pyi", "class Base: ...\n");
    write_source(
        temp.path(),
        "host.pyi",
        "from base_types import Base as Parent\nclass Child(Parent): ...\n",
    );
    let output = pyo3_bindgen_engine::produce_stubs(
        StubOptions::new(profile())
            .with_source_root(temp.path())
            .with_module_name("host"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let child = output
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "host")
        .unwrap()
        .classes
        .iter()
        .find(|class| class.name == "host.Child")
        .unwrap();
    assert_eq!(child.base_classes, ["base_types.Base"]);
    Codegen::default()
        .modules_from_stub(output)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
}
