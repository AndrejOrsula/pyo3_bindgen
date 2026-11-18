#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{Codegen, StubFailure, StubOptions, StubTargetProfile};
use std::fs;
use std::path::Path;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn profile() -> StubTargetProfile {
    StubTargetProfile::try_new(3, 12, "linux").unwrap()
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

#[test]
fn supported_marker_bases_are_omitted_without_losing_class_members() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_marker_bases").unwrap();
    for base in ["object", "typing.Generic", "Generic", "enum.Enum", "Enum"] {
        write_source(
            temp.path(),
            "host.pyi",
            &format!(
                "import typing\nimport enum\nfrom typing import Generic\nfrom enum import Enum\nclass Value({base}):\n    kept: int\n"
            ),
        );
        let output = pyo3_bindgen_engine::produce_stubs(
            StubOptions::new(profile())
                .with_source_root(temp.path())
                .with_module_name("host"),
        )
        .unwrap();
        assert!(output.complete(), "{base}: {:?}", output.diagnostics());
        assert_eq!(output.diagnostics(), []);
        let class = &output
            .schema()
            .modules
            .iter()
            .find(|module| module.name == "host")
            .unwrap()
            .classes[0];
        assert_eq!(class.name, "host.Value");
        assert_eq!(class.base_classes, Vec::<String>::new(), "{base}");
        assert_eq!(class.properties.len(), 1);
        assert_eq!(class.properties[0].name, "kept");
        assert_eq!(class.properties[0].py_type, "int");
    }
}

#[test]
fn dotted_nominal_bases_resolve_and_retain_inherited_methods() {
    type Case = (&'static str, &'static str);
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_dotted_bases").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    write_source(temp.path(), "pkg/__init__.pyi", "");
    write_source(
        temp.path(),
        "pkg/base.pyi",
        "class Base:\n    @staticmethod\n    def kept(value: int) -> str: ...\n",
    );
    let cases: &[Case] = &[
        ("from pkg import base", "base.Base"),
        ("import pkg.base", "pkg.base.Base"),
    ];
    for &(import, base) in cases {
        write_source(
            temp.path(),
            "host.pyi",
            &format!("{import}\nclass Child({base}): ...\n"),
        );
        let output = pyo3_bindgen_engine::produce_stubs(
            StubOptions::new(profile())
                .with_source_root(temp.path())
                .with_module_name("host"),
        )
        .unwrap();
        assert!(output.complete(), "{base}: {:?}", output.diagnostics());
        assert_eq!(output.diagnostics(), []);
        let child = &output
            .schema()
            .modules
            .iter()
            .find(|module| module.name == "host")
            .unwrap()
            .classes[0];
        assert_eq!(child.name, "host.Child");
        assert_eq!(child.base_classes, ["pkg.base.Base"]);
        assert_eq!(child.methods.len(), 1);
        assert_eq!(child.methods[0].name, "host.Child.kept");
        assert_eq!(child.methods[0].params.len(), 1);
        assert_eq!(child.methods[0].params[0].annotation, "builtins.int");
        assert_eq!(child.methods[0].return_type, "builtins.str");
    }
}
