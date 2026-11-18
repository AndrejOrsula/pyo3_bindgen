#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{Codegen, StubFailure, StubOptions, StubTargetProfile};
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn options(root: &bounded_consumer::OwnedTempDir) -> StubOptions {
    StubOptions::new(StubTargetProfile::try_new(3, 8, "linux").unwrap())
        .with_source_root(root.path())
        .with_module_name("attribute_views")
}

fn fixture(root: &bounded_consumer::OwnedTempDir) {
    fs::write(
        root.path().join("attribute_views.pyi"),
        "import typing as t\nfrom typing import Final as Fixed, ClassVar as ClVar\nfrom typing_extensions import Final as ExtFinal\n\nclass Final: ...\nclass ClassVar: ...\n\nclass Values:\n    writable: int\n    alias_final: Fixed[int]\n    quoted_final: Fixed['int']\n    whole_quoted_final: 'Fixed[int]'\n    qualified_final: t.Final[int]\n    extension_final: ExtFinal[int]\n    alias_classvar: ClVar[int]\n    nested_final: ClVar[Fixed[int]]\n    nested_classvar: Fixed[t.ClassVar[int]]\n    local_final_name: Final\n    local_classvar_name: ClassVar\n\n    @property\n    def property_readonly(self) -> int: ...\n",
    )
    .unwrap();
    fs::write(
        root.path().join("typing_extensions.pyi"),
        "from typing import Final as Final\n",
    )
    .unwrap();
}

fn malformed_fixture(root: &bounded_consumer::OwnedTempDir) {
    fs::write(
        root.path().join("attribute_views.pyi"),
        "from typing import Final\nimport typing as t\n\nclass Values:\n    missing_final_arg: Final\n    malformed_classvar_arg: t.ClassVar[()]\n    malformed_quoted_arg: 'Final[int)'\n",
    )
    .unwrap();
}

#[test]
fn annotated_attribute_views_are_writable_or_qualifier_readonly() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_attribute_views").unwrap();
    fixture(&root);

    let first = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    let second = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    assert_eq!(first.diagnostics(), second.diagnostics());
    let class = first
        .schema()
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .find(|class| class.name == "attribute_views.Values")
        .unwrap();

    let property = |name: &str| {
        class
            .properties
            .iter()
            .find(|property| property.name == name)
            .unwrap_or_else(|| panic!("missing property {name}"))
    };
    assert!(!property("writable").readonly);
    for name in [
        "alias_final",
        "quoted_final",
        "whole_quoted_final",
        "qualified_final",
        "extension_final",
        "alias_classvar",
        "nested_final",
        "nested_classvar",
    ] {
        assert!(property(name).readonly, "{name} should be read-only");
        assert_eq!(
            property(name).py_type,
            "int",
            "{name} qualifier not unwrapped"
        );
    }
    for name in ["local_final_name", "local_classvar_name"] {
        assert!(
            !property(name).readonly,
            "{name} was treated as a typing qualifier without a resolved import"
        );
    }
    assert!(property("property_readonly").readonly);
    let generated = Codegen::default()
        .modules_from_stub(first)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .as_ref()
        .to_owned();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("stub_attribute_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        r#"
use pyo3::{prelude::*, types::PyModule};
include!("bindings.rs");
use attribute_views::{Values, ValuesMethods};

#[test]
fn generated_attribute_accessors_work_with_a_runtime_class() -> PyResult<()> {
    Python::attach(|py| {
        let code = std::ffi::CString::new(
            "class Values:\n    def __init__(self):\n        self.writable = 3\n        self.alias_final = 10\n        self.quoted_final = 20\n        self.whole_quoted_final = 21\n        self.qualified_final = 11\n        self.extension_final = 12\n        self.alias_classvar = 13\n        self.nested_final = 14\n        self.nested_classvar = 15\n        self.local_final_name = 16\n        self.local_classvar_name = 17\n        self.absent_final_name = 18\n    @property\n    def property_readonly(self): return 19\n",
        )
        .unwrap();
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("attribute_views.py"),
            pyo3::ffi::c_str!("attribute_views"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("attribute_views", module.clone())?;
        let instance = Values::from_py_any(module.getattr("Values")?.call0()?)?;
        assert_eq!(instance.writable(py)?, 3);
        instance.set_writable(py, 42)?;
        assert_eq!(instance.writable(py)?, 42);
        assert_eq!(instance.alias_final(py)?, 10);
        assert_eq!(instance.quoted_final(py)?, 20);
        assert_eq!(instance.whole_quoted_final(py)?, 21);
        assert_eq!(instance.qualified_final(py)?, 11);
        assert_eq!(instance.extension_final(py)?, 12);
        assert_eq!(instance.alias_classvar(py)?, 13);
        assert_eq!(instance.nested_final(py)?, 14);
        assert_eq!(instance.nested_classvar(py)?, 15);
        assert_eq!(instance.property_readonly(py)?, 19);
        println!("ATTRIBUTE_VIEW_RUNTIME_OK");
        Ok(())
    })
}

"#,
    )
    .unwrap();

    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"pyo3_bindgen_stub_attribute_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
            ),
        )
        .unwrap();
        let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        command
            .args([
                "test",
                "--offline",
                "--quiet",
                "--",
                "--exact",
                "generated_attribute_accessors_work_with_a_runtime_class",
                "--nocapture",
            ])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.status.success(),
            "edition-{edition} stub attribute consumer failed:\n{}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(
            result.stdout.contains("ATTRIBUTE_VIEW_RUNTIME_OK")
                && result.stdout.contains("1 passed"),
            "edition-{edition} consumer exited successfully without running the runtime check:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
}

#[test]
fn unimported_final_spelling_remains_an_ordinary_annotation() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_unimported_final").unwrap();
    fs::write(
        root.path().join("unimported_final.pyi"),
        "class Values:\n    value: Final\n",
    )
    .unwrap();
    let output = pyo3_bindgen_engine::produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 8, "linux").unwrap())
            .with_source_root(root.path())
            .with_module_name("unimported_final"),
    )
    .unwrap();
    let value = &output.schema().modules[0].classes[0].properties[0];
    assert_eq!(value.name, "value");
    assert!(!value.readonly);
}

#[test]
fn malformed_qualifier_arguments_are_diagnosed_and_omitted_deterministically() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_malformed_attribute_views").unwrap();
    malformed_fixture(&root);

    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root)),
        Err(StubFailure::Incomplete(_))
    ));
    let first = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    let second = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    assert_eq!(first.diagnostics(), second.diagnostics());
    let properties = &first.schema().modules[0].classes[0].properties;
    assert_eq!(properties.len(), 0);
    for line in [5, 6, 7] {
        assert!(
            first.diagnostics().iter().any(|diagnostic| {
                diagnostic.code() == "unsupported_typing"
                    && diagnostic.path() == Some("attribute_views.pyi")
                    && diagnostic.line() == Some(line)
                    && diagnostic.column().is_some()
            }),
            "missing malformed qualifier diagnostic on line {line}"
        );
    }
    assert!(first.diagnostics().iter().all(|diagnostic| {
        diagnostic.code() == "unsupported_typing"
            && diagnostic.path() == Some("attribute_views.pyi")
            && diagnostic.line().is_some()
            && diagnostic.column().is_some()
    }));
}

#[test]
fn quoted_named_escapes_keep_qualifier_views_and_unresolved_names_are_diagnosed() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_named_escape_views").unwrap();
    fs::write(
        root.path().join("attribute_views.pyi"),
        "from typing import Final, ClassVar\n\nclass Values:\n    escaped_type: Final['\\N{LATIN SMALL LETTER I}nt']\n    escaped_qualifier: '\\N{LATIN CAPITAL LETTER F}inal[\\N{latin small letter i}nt]'\n    escaped_classvar: 'ClassVar\\N{LEFT SQUARE BRACKET}int\\N{RIGHT SQUARE BRACKET}'\n    unknown_name: 'Final[\\N{NO SUCH UNICODE CHARACTER}]'\n",
    )
    .unwrap();

    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root)),
        Err(StubFailure::Incomplete(_))
    ));
    let first = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    let second = pyo3_bindgen_engine::produce_stubs(options(&root).allow_partial(true)).unwrap();
    assert_eq!(first.diagnostics(), second.diagnostics());
    let properties = &first.schema().modules[0].classes[0].properties;
    for name in ["escaped_type", "escaped_qualifier", "escaped_classvar"] {
        let property = properties
            .iter()
            .find(|property| property.name == name)
            .unwrap_or_else(|| panic!("missing property {name}"));
        assert!(property.readonly, "{name} should be read-only");
        assert_eq!(property.py_type, "int", "{name} qualifier not unwrapped");
    }
    assert_ne!(first.diagnostics(), []);
    assert!(
        first.diagnostics().iter().all(|diagnostic| {
            diagnostic.code() == "unsupported_annotation_string"
                && diagnostic.path() == Some("attribute_views.pyi")
                && diagnostic.line() == Some(7)
                && diagnostic.column().is_some()
        }),
        "{:?}",
        first.diagnostics()
    );
}
