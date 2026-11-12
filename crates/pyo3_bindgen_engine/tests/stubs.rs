#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use jsonschema::Registry;
use pyo3::ffi;
use pyo3_bindgen_engine::{
    Codegen, FunctionKindIr, MethodKindIr, ParameterKindIr, SchemaIr, StubFailure, StubLimits,
    StubOptions, StubTargetProfile, produce_stubs,
};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/stubs")
}

fn profile(major: u8, minor: u8, platform: &str) -> StubTargetProfile {
    StubTargetProfile::new(major, minor, platform).unwrap()
}

fn options(module: &str) -> StubOptions {
    StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(fixture_root())
        .with_module_name(module)
}

/// Compile the stub wire schema with its `schema_ir.json` reference resolved offline.
fn stub_validator() -> jsonschema::Validator {
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/schema_ir.json")).unwrap(),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::from_str::<Value>(include_str!("../../../schemas/stub.json")).unwrap())
        .unwrap()
}

fn module<'a>(schema: &'a SchemaIr, name: &str) -> &'a pyo3_bindgen_engine::ModuleIr {
    schema
        .modules
        .iter()
        .find(|item| item.name == name)
        .unwrap()
}

#[test]
fn static_stubs_are_execution_free_complete_and_match_the_independent_wire_oracle() {
    const CHILD: &str = "PYO3_BINDGEN_STUB_NO_PYTHON_CHILD";
    const TEST: &str =
        "static_stubs_are_execution_free_complete_and_match_the_independent_wire_oracle";
    if std::env::var_os(CHILD).is_some() {
        // SAFETY: Py_IsInitialized is a nullary status query that is valid before Python is initialized.
        assert_eq!(unsafe { ffi::Py_IsInitialized() }, 0);
        let output = produce_stubs(options("static_safe")).unwrap();
        assert!(output.complete());
        // SAFETY: Py_IsInitialized is a nullary status query that is valid before Python is initialized.
        assert_eq!(unsafe { ffi::Py_IsInitialized() }, 0);
        let wire: Value = serde_json::from_str(&output.to_json().unwrap()).unwrap();
        assert!(stub_validator().is_valid(&wire), "invalid wire: {wire}");
        return;
    }

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(CHILD, "1")
        .env("PYTHONHOME", "/path/that/does/not/exist/pyo3-bindgen-stubs")
        .env("PYO3_PYTHON", "/path/that/does/not/exist/python")
        .env("PYTHONPATH", fixture_root())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "static producer child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn declarations_preserve_binding_shapes_defaults_properties_exports_and_public_calls() {
    let output = produce_stubs(options("static_safe")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let root = module(output.schema(), "static_safe");
    assert_eq!(root.prelude, ["convert", "Client"]);
    let answer = root
        .functions
        .iter()
        .find(|item| item.name == "static_safe.answer")
        .unwrap();
    assert_eq!(answer.kind, FunctionKindIr::Function);
    assert_eq!(answer.params, []);
    assert_eq!(answer.return_type, "int");

    let convert = root
        .functions
        .iter()
        .find(|item| item.name == "static_safe.convert")
        .unwrap();
    assert_eq!(convert.params.len(), 5);
    assert_eq!(convert.params[0].kind, ParameterKindIr::PositionalOnly);
    assert!(!convert.params[0].has_default);
    assert_eq!(convert.params[1].kind, ParameterKindIr::PositionalOrKeyword);
    assert!(convert.params[1].has_default);
    assert_eq!(convert.params[2].kind, ParameterKindIr::VarPositional);
    assert_eq!(convert.params[3].kind, ParameterKindIr::KeywordOnly);
    assert!(convert.params[3].has_default);
    assert_eq!(convert.params[4].kind, ParameterKindIr::VarKeyword);

    let client = root
        .classes
        .iter()
        .find(|item| item.name == "static_safe.Client")
        .unwrap();
    assert!(client.methods.iter().any(|item| {
        item.name == "static_safe.Client.__init__"
            && matches!(
                &item.kind,
                FunctionKindIr::Method {
                    method_type: MethodKindIr::Constructor
                }
            )
    }));
    assert!(client.methods.iter().any(|item| {
        item.name == "static_safe.Client.__call__"
            && matches!(
                &item.kind,
                FunctionKindIr::Method {
                    method_type: MethodKindIr::Callable
                }
            )
    }));
    assert!(client.methods.iter().any(|item| {
        item.name == "static_safe.Client.read"
            && matches!(
                &item.kind,
                FunctionKindIr::Method {
                    method_type: MethodKindIr::Instance
                }
            )
    }));
    assert!(client.methods.iter().any(|item| {
        item.name == "static_safe.Client.named"
            && matches!(
                &item.kind,
                FunctionKindIr::Method {
                    method_type: MethodKindIr::Class
                }
            )
    }));
    let named = client
        .methods
        .iter()
        .find(|item| item.name == "static_safe.Client.named")
        .unwrap();
    assert_eq!(named.params.len(), 2);
    assert_eq!(named.params[0].name, "self");
    assert_eq!(named.params[1].name, "cls");
    let read = client
        .methods
        .iter()
        .find(|item| item.name == "static_safe.Client.read")
        .unwrap();
    assert_eq!(read.params[0].name, "self");
    assert!(client.methods.iter().any(|item| {
        item.name == "static_safe.Client.normalize"
            && matches!(
                &item.kind,
                FunctionKindIr::Method {
                    method_type: MethodKindIr::Static
                }
            )
    }));
    let ready = client
        .properties
        .iter()
        .find(|item| item.name == "ready")
        .unwrap();
    assert_eq!(ready.py_type, "bool");
    assert!(!ready.readonly);
}

#[test]
fn properties_retain_readonly_state_and_reject_malformed_accessors() {
    assert!(matches!(
        produce_stubs(options("properties")),
        Err(StubFailure::Incomplete(_))
    ));
    let partial = produce_stubs(options("properties").allow_partial(true)).unwrap();
    let properties = module(partial.schema(), "properties")
        .classes
        .iter()
        .find(|item| item.name == "properties.Properties")
        .unwrap();
    let read_only = properties
        .properties
        .iter()
        .find(|item| item.name == "read_only")
        .unwrap();
    assert!(read_only.readonly);
    let writable = properties
        .properties
        .iter()
        .find(|item| item.name == "writable")
        .unwrap();
    assert!(!writable.readonly);
    assert!(
        !properties
            .properties
            .iter()
            .any(|item| item.name == "bad_getter")
    );
    let bad_setter = properties
        .properties
        .iter()
        .find(|item| item.name == "bad_setter")
        .unwrap();
    assert!(
        bad_setter.readonly,
        "invalid setter must not make a property writable"
    );
    for code in ["invalid_property_getter", "invalid_property_setter"] {
        assert!(
            partial.diagnostics().iter().any(|item| {
                item.code() == code
                    && item.path() == Some("properties.pyi")
                    && item.line().is_some()
                    && item.column().is_some()
            }),
            "missing source-located {code}: {:?}",
            partial.diagnostics()
        );
    }
}

#[test]
fn profiles_choose_version_platform_and_type_checking_branches_without_guessing_unknowns() {
    let root = fixture_root();
    let read_profile = |major, minor, platform| {
        let opts = StubOptions::new(profile(major, minor, platform))
            .with_source_root(&root)
            .with_module_name("profiles");
        produce_stubs(opts.allow_partial(true)).unwrap()
    };
    let newer = read_profile(3, 12, "win32");
    let older = read_profile(3, 11, "linux");
    let newer_module = module(newer.schema(), "profiles");
    let older_module = module(older.schema(), "profiles");
    assert!(
        newer_module
            .functions
            .iter()
            .any(|item| item.name == "profiles.versioned" && item.return_type == "str")
    );
    assert!(
        older_module
            .functions
            .iter()
            .any(|item| item.name == "profiles.versioned" && item.return_type == "int")
    );
    assert!(
        newer_module
            .functions
            .iter()
            .any(|item| item.name == "profiles.platform_name" && item.return_type == "int")
    );
    assert!(
        older_module
            .functions
            .iter()
            .any(|item| item.name == "profiles.platform_name" && item.return_type == "str")
    );
    assert!(
        newer_module
            .imports
            .iter()
            .any(|item| item.target == "profiles.ProfileKind")
    );
    assert!(
        newer
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unknown_condition")
    );
    assert!(
        newer
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unsupported_decorator")
    );
    assert!(newer.diagnostics().iter().any(|item| {
        item.code() == "unsupported_typing"
            && item.path() == Some("profiles/__init__.pyi")
            && item.line().is_some()
            && item.column().is_some()
    }));
    assert!(
        !newer_module
            .functions
            .iter()
            .any(|item| item.name == "profiles.unresolved_feature")
    );
    assert!(!newer.complete());
}

#[test]
fn platform_guard_decodes_checked_python_string_literals() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_escaped_platform_guard").unwrap();
    fs::write(
        temp.path().join("escaped_platform.pyi"),
        r#"if sys.platform == 'lin\x75x':
    def selected() -> int: ...
else:
    def selected() -> str: ...
if sys.platform == r"""linux""":
    def raw() -> int: ...
else:
    def raw() -> str: ...
if sys.platform == u"linux":
    def unicode_prefix() -> int: ...
else:
    def unicode_prefix() -> str: ...
"#,
    )
    .unwrap();

    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("escaped_platform"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let functions = &module(output.schema(), "escaped_platform").functions;
    assert_eq!(functions.len(), 3);
    assert!(
        functions
            .iter()
            .all(|function| function.return_type == "int")
    );
    assert!(
        functions
            .iter()
            .any(|function| function.name == "escaped_platform.selected")
    );
    assert!(
        functions
            .iter()
            .any(|function| function.name == "escaped_platform.raw")
    );
    assert!(
        functions
            .iter()
            .any(|function| function.name == "escaped_platform.unicode_prefix")
    );
}

#[test]
fn class_method_property_collisions_are_omitted_from_partial_ir() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_method_property_collision").unwrap();
    fs::write(
        temp.path().join("collisions.pyi"),
        "from typing import overload

class PropertyThenMethod:
    @property
    def value(self) -> int: ...
    def value(self) -> str: ...

class MethodThenProperty:
    def value(self) -> str: ...
    @property
    def value(self) -> int: ...

class AttributeThenMethod:
    value: int
    def value(self) -> str: ...

class MethodThenAttribute:
    def value(self) -> str: ...
    value: int

class Supported:
    @property
    def writable(self) -> int: ...
    @writable.setter
    def writable(self, value: int) -> None: ...
    @overload
    def lookup(self, value: int) -> int: ...
    @overload
    def lookup(self, value: str) -> str: ...
",
    )
    .unwrap();
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name("collisions");
    assert!(matches!(
        produce_stubs(options.clone()),
        Err(StubFailure::Incomplete(_))
    ));

    let partial = produce_stubs(options.allow_partial(true)).unwrap();
    assert!(!partial.complete());
    assert_eq!(
        partial
            .diagnostics()
            .iter()
            .filter(|item| item.code() == "class_member_collision")
            .count(),
        4,
        "diagnostics: {:?}",
        partial.diagnostics()
    );
    let schema_module = module(partial.schema(), "collisions");
    for class_name in [
        "PropertyThenMethod",
        "MethodThenProperty",
        "AttributeThenMethod",
        "MethodThenAttribute",
    ] {
        let class = schema_module
            .classes
            .iter()
            .find(|item| item.name == format!("collisions.{class_name}"))
            .unwrap();
        let conflicting_method = format!("collisions.{class_name}.value");
        assert!(
            !class
                .methods
                .iter()
                .any(|item| item.name == conflicting_method)
        );
        assert!(!class.properties.iter().any(|item| item.name == "value"));
    }
    let supported = schema_module
        .classes
        .iter()
        .find(|item| item.name == "collisions.Supported")
        .unwrap();
    assert!(supported.properties.iter().any(|item| {
        item.name == "writable" && !item.readonly && item.setter_type.as_deref() == Some("int")
    }));
    assert_eq!(partial.overloads().len(), 1);
    assert_eq!(partial.overloads()[0].path(), "collisions.Supported.lookup");
    Codegen::default()
        .modules_from_ir(partial.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
}

#[test]
fn module_definition_collisions_are_omitted_in_either_order() {
    let declarations = [
        (
            "class_before_function",
            "class Shared: ...\ndef Shared(value: int) -> int: ...\n",
            false,
        ),
        (
            "function_before_class",
            "def Shared(value: int) -> int: ...\nclass Shared: ...\n",
            false,
        ),
        (
            "overload_before_property",
            "from typing import overload\n@overload\ndef Shared(value: int) -> int: ...\n@overload\ndef Shared(value: str) -> str: ...\nShared: int\n",
            true,
        ),
        (
            "property_before_overload",
            "from typing import overload\nShared: int\n@overload\ndef Shared(value: int) -> int: ...\n@overload\ndef Shared(value: str) -> str: ...\n",
            true,
        ),
    ];

    let module_name = "canonical_collisions";
    let temp =
        bounded_consumer::OwnedTempDir::allocate("stub_module_definition_collision").unwrap();
    let source_path = temp.path().join(format!("{module_name}.pyi"));
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name(module_name);
    let mut baseline_schemas = [None, None];
    for (case, source, overload_noncallable) in declarations {
        fs::write(&source_path, source).unwrap();
        assert!(matches!(
            produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ));

        let partial = produce_stubs(options.clone().allow_partial(true)).unwrap();
        assert!(!partial.complete());
        let expected_diagnostic = if overload_noncallable {
            "overload_noncallable_collision"
        } else {
            "ambiguous_definition"
        };
        assert!(
            partial.diagnostics().iter().any(|item| {
                item.code() == expected_diagnostic
                    && (overload_noncallable
                        || (item.message().contains("Shared")
                            && item
                                .message()
                                .contains("all competing definitions were omitted")))
            }),
            "diagnostics for {case}: {:?}",
            partial.diagnostics()
        );
        let lowered = module(partial.schema(), module_name);
        assert!(lowered.classes.is_empty(), "{case}");
        assert!(lowered.functions.is_empty(), "{case}");
        if overload_noncallable {
            assert_eq!(lowered.properties.len(), 1, "{case}");
            assert_eq!(lowered.properties[0].name, "canonical_collisions.Shared");
        } else {
            assert!(lowered.properties.is_empty(), "{case}");
        }
        assert!(partial.overloads().is_empty(), "{case}");
        let schema = serde_json::to_value(partial.schema()).unwrap();
        let baseline = &mut baseline_schemas[usize::from(overload_noncallable)];
        if let Some(baseline) = baseline {
            assert_eq!(&schema, baseline, "partial schema for {case}");
        } else {
            *baseline = Some(schema);
        }
        Codegen::default()
            .modules_from_ir(partial.schema().clone())
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
    }
}

#[test]
fn unannotated_module_assignments_conflict_with_every_typed_definition() {
    let declarations = [
        (
            "function_then_assignment",
            "def Shared() -> int: ...\nShared = 1\n",
        ),
        (
            "assignment_then_function",
            "Shared = 1\ndef Shared() -> int: ...\n",
        ),
        ("class_then_assignment", "class Shared: ...\nShared = 1\n"),
        ("assignment_then_class", "Shared = 1\nclass Shared: ...\n"),
        ("property_then_assignment", "Shared: int\nShared = 1\n"),
        ("assignment_then_property", "Shared = 1\nShared: int\n"),
    ];

    let module_name = "unannotated_collisions";
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_unannotated_collision").unwrap();
    let source_path = temp.path().join(format!("{module_name}.pyi"));
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name(module_name);
    for (case, source) in declarations {
        fs::write(&source_path, source).unwrap();
        assert!(matches!(
            produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ));

        let partial = produce_stubs(options.clone().allow_partial(true)).unwrap();
        assert!(!partial.complete(), "{case}");
        assert!(
            partial
                .diagnostics()
                .iter()
                .any(|item| item.code() == "ambiguous_definition"),
            "{case}: {:?}",
            partial.diagnostics()
        );
        let lowered = module(partial.schema(), module_name);
        assert!(lowered.functions.is_empty(), "{case}");
        assert!(lowered.classes.is_empty(), "{case}");
        assert!(lowered.properties.is_empty(), "{case}");
        assert!(partial.overloads().is_empty(), "{case}");

        let replay: SchemaIr =
            serde_json::from_str(&serde_json::to_string(partial.schema()).unwrap()).unwrap();
        Codegen::default()
            .modules_from_ir(replay)
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
    }

    fs::write(&source_path, "value = 1\n").unwrap();
    let standalone = produce_stubs(options.allow_partial(true)).unwrap();
    assert!(!standalone.complete());
    assert!(
        standalone
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unsupported_assignment")
    );
    assert!(
        !standalone
            .diagnostics()
            .iter()
            .any(|item| item.code() == "ambiguous_definition")
    );
}

#[test]
fn module_overload_implementations_remain_valid_in_both_orders() {
    let declarations = [
        (
            "implementation_after_signatures",
            "from typing import overload\n@overload\ndef choose(value: int) -> int: ...\n@overload\ndef choose(value: str) -> str: ...\ndef choose(value): ...\n",
        ),
        (
            "implementation_before_signatures",
            "from typing import overload\ndef choose(value): ...\n@overload\ndef choose(value: int) -> int: ...\n@overload\ndef choose(value: str) -> str: ...\n",
        ),
    ];

    let module_name = "overload_implementations";
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_overload_implementation").unwrap();
    let source_path = temp.path().join(format!("{module_name}.pyi"));
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name(module_name);
    for (case, source) in declarations {
        fs::write(&source_path, source).unwrap();
        let output = produce_stubs(options.clone()).unwrap();
        assert!(output.complete(), "{case}: {:?}", output.diagnostics());
        assert_eq!(output.overloads().len(), 1, "{case}");
        assert_eq!(
            output.overloads()[0].path(),
            "overload_implementations.choose"
        );
        assert_eq!(output.overloads()[0].signatures().len(), 2, "{case}");
        assert!(
            module(output.schema(), module_name)
                .functions
                .iter()
                .all(|function| function.name != "overload_implementations.choose")
        );
        assert!(
            !output
                .diagnostics()
                .iter()
                .any(|item| item.code() == "ambiguous_definition")
        );
        Codegen::default()
            .modules_from_ir(output.schema().clone())
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
    }
}

#[test]
fn registered_stub_overloads_emit_only_when_overloads_are_enabled() {
    let module_name = "stub_overload_replay";
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_overload_replay").unwrap();
    fs::write(
        temp.path().join(format!("{module_name}.pyi")),
        "from typing import overload\n@overload\ndef choose(value: int) -> int: ...\n@overload\ndef choose(value: str) -> str: ...\n",
    )
    .unwrap();
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name(module_name);
    let generate = |overloads: bool| {
        Codegen::default()
            .with_generation_options(
                pyo3_bindgen_engine::GenerationOptions::new().with_overloads(overloads),
            )
            .modules_from_stub(produce_stubs(options.clone()).unwrap())
            .unwrap()
            .generate_artifact_with_report()
            .unwrap()
    };
    let unconsumed = |generated: &pyo3_bindgen_engine::GeneratedArtifact| {
        generated
            .report
            .diagnostics
            .iter()
            .filter(|item| item.code == "overload_unconsumed")
            .map(|item| item.message.clone())
            .collect::<Vec<_>>()
    };

    let enabled = generate(true);
    assert!(
        enabled.artifact.as_ref().contains("choose_overload_1")
            && enabled.artifact.as_ref().contains("choose_overload_2"),
        "{}",
        enabled.artifact.as_ref()
    );
    assert!(
        unconsumed(&enabled).is_empty(),
        "{:?}",
        unconsumed(&enabled)
    );

    let disabled = generate(false);
    assert!(
        !disabled.artifact.as_ref().contains("choose_overload_1"),
        "{}",
        disabled.artifact.as_ref()
    );
    assert_eq!(
        unconsumed(&disabled),
        [
            "1 recognized static stub overload group(s) were not emitted because overload generation is disabled"
        ]
    );
}

#[test]
fn standalone_module_and_class_properties_keep_owner_qualified_ir_paths() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_property_paths").unwrap();
    fs::write(
        temp.path().join("property_paths.pyi"),
        "from typing import TypeAlias\nUserId: TypeAlias = int\nvalue: UserId\ndef accepts(value: UserId) -> UserId: ...\nclass Item:\n    value: str\n",
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("property_paths"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let lowered = module(output.schema(), "property_paths");
    assert_eq!(lowered.properties.len(), 1);
    assert_eq!(lowered.properties[0].name, "property_paths.value");
    assert_eq!(lowered.properties[0].py_type, "int");
    assert_eq!(lowered.functions[0].params[0].annotation, "int");
    assert_eq!(lowered.imports, []);
    assert_eq!(lowered.classes.len(), 1);
    assert_eq!(lowered.classes[0].properties.len(), 1);
    assert_eq!(lowered.classes[0].properties[0].name, "value");
    Codegen::default()
        .modules_from_ir(output.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
}

#[test]
fn conditional_imports_acquire_only_the_selected_platform_branch() {
    for (platform, expected_path, excluded_path, selected_module) in [
        (
            "win32",
            "selected_imports/windows.pyi",
            "selected_imports/linux.pyi",
            "windows",
        ),
        (
            "linux",
            "selected_imports/linux.pyi",
            "selected_imports/windows.pyi",
            "linux",
        ),
    ] {
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, platform))
                .with_source_root(fixture_root())
                .with_module_name("selected_imports"),
        )
        .unwrap();
        assert!(output.complete(), "{platform}: {:?}", output.diagnostics());
        assert!(
            output
                .sources()
                .iter()
                .any(|source| source.path() == expected_path)
        );
        assert!(
            !output
                .sources()
                .iter()
                .any(|source| source.path() == excluded_path)
        );
        let root = module(output.schema(), "selected_imports");
        assert_eq!(root.imports.len(), 1, "{platform}: {:?}", root.imports);
        assert_eq!(
            root.imports[0].origin,
            format!("selected_imports.{selected_module}.Item")
        );
        assert_eq!(root.imports[0].target, "selected_imports.Selected");
        let selected = root
            .functions
            .iter()
            .find(|item| item.name == "selected_imports.selected")
            .unwrap();
        assert_eq!(selected.params[0].annotation, root.imports[0].origin);
        assert_eq!(selected.return_type, root.imports[0].origin);
        let branch = module(
            output.schema(),
            &format!("selected_imports.{selected_module}"),
        );
        let item = branch
            .classes
            .iter()
            .find(|item| item.name.ends_with(".Item"))
            .unwrap();
        let property = item
            .properties
            .iter()
            .find(|item| item.name == "value")
            .unwrap();
        assert_eq!(
            property.py_type,
            if platform == "win32" { "int" } else { "str" }
        );
    }
}

#[test]
fn overload_metadata_is_correlated_and_strict_mode_accepts_represented_groups() {
    let partial = produce_stubs(options("overloads")).unwrap();
    assert!(partial.complete(), "{:?}", partial.diagnostics());
    assert!(
        module(partial.schema(), "overloads")
            .functions
            .iter()
            .all(|f| f.name != "overloads.lookup")
    );
    assert_eq!(partial.overloads().len(), 1);
    let overload = &partial.overloads()[0];
    assert_eq!(overload.path(), "overloads.lookup");
    assert_eq!(overload.kind(), &FunctionKindIr::Function);
    assert_eq!(overload.signatures().len(), 2);
    assert_eq!(overload.signatures()[0].parameters()[0].name(), "value");
    assert_eq!(overload.signatures()[0].parameters()[0].annotation(), "int");
    assert_eq!(overload.signatures()[0].return_type(), "str");
    assert_eq!(overload.signatures()[1].parameters()[0].annotation(), "str");
    assert_eq!(overload.signatures()[1].return_type(), "int");
    let wire: Value = serde_json::from_str(&partial.to_json().unwrap()).unwrap();
    assert!(
        stub_validator().is_valid(&wire),
        "invalid overload wire: {wire}"
    );
}

#[test]
fn overload_preserves_callable_kinds_bound_receivers_defaults_and_correlation() {
    let output = produce_stubs(options("overload_kinds")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(output.overloads().len(), 5);
    let schema = output.schema();
    assert!(
        module(schema, "overload_kinds")
            .functions
            .iter()
            .all(|function| function.name != "overload_kinds.free")
    );

    let find = |path: &str| {
        output
            .overloads()
            .iter()
            .find(|overload| overload.path() == path)
            .unwrap()
    };
    assert_eq!(
        find("overload_kinds.free").kind(),
        &FunctionKindIr::Function
    );
    assert_eq!(
        find("overload_kinds.Factory.instance").kind(),
        &FunctionKindIr::Method {
            method_type: MethodKindIr::Instance
        }
    );
    assert_eq!(
        find("overload_kinds.Factory.class_method").kind(),
        &FunctionKindIr::Method {
            method_type: MethodKindIr::Class
        }
    );
    assert_eq!(
        find("overload_kinds.Factory.static").kind(),
        &FunctionKindIr::Method {
            method_type: MethodKindIr::Static
        }
    );
    assert_eq!(
        find("overload_kinds.Factory.__init__").kind(),
        &FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor
        }
    );

    let class_method = find("overload_kinds.Factory.class_method");
    assert_eq!(class_method.signatures()[0].parameters()[0].name(), "self");
    assert_eq!(class_method.signatures()[0].parameters().len(), 1);
    assert!(class_method.signatures()[1].parameters()[0].has_default());
    let static_method = find("overload_kinds.Factory.static");
    assert_eq!(static_method.signatures()[0].parameters()[0].name(), "self");
    let instance = find("overload_kinds.Factory.instance");
    assert_eq!(instance.signatures()[0].parameters()[0].name(), "self");
    let constructor = find("overload_kinds.Factory.__init__");
    assert_eq!(constructor.signatures()[0].parameters()[0].name(), "self");

    let wire: Value = serde_json::from_str(&output.to_json().unwrap()).unwrap();
    assert!(stub_validator().is_valid(&wire), "invalid wire: {wire}");
}

#[test]
fn contradictory_overload_kinds_are_diagnosed_and_not_retained() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_overload_kind_conflict").unwrap();
    fs::write(
        temp.path().join("conflict.pyi"),
        "from typing import overload\nclass C:\n    @overload\n    def build(self, value: int) -> int: ...\n    @classmethod\n    @overload\n    def build(cls, value: str) -> str: ...\n    @overload\n    @classmethod\n    @staticmethod\n    def ambiguous(self, value: int) -> int: ...\n    @overload\n    @classmethod\n    @staticmethod\n    def ambiguous(self, value: str) -> str: ...\n",
    )
    .unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name("conflict")
        ),
        Err(StubFailure::Incomplete(_))
    ));
    let partial = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("conflict")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!partial.complete());
    assert_eq!(partial.overloads(), []);
    assert!(
        partial
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code() == "contradictory_overload_kind")
    );
    assert!(
        partial
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code() == "unsupported_decorator")
    );
}

#[test]
fn overload_groups_colliding_with_noncallables_are_omitted_from_metadata() {
    let temp =
        bounded_consumer::OwnedTempDir::allocate("stub_overload_noncallable_collision").unwrap();
    fs::write(temp.path().join("dep.pyi"), "class Item: ...\n").unwrap();
    fs::write(
        temp.path().join("collisions.pyi"),
        "from typing import overload\nfrom dep import Item as Imported\n@overload\ndef free(value: int) -> int: ...\n@overload\ndef free(value: str) -> str: ...\n@overload\ndef attribute(value: int) -> int: ...\n@overload\ndef attribute(value: str) -> str: ...\nattribute: int\n@overload\ndef Imported(value: int) -> int: ...\n@overload\ndef Imported(value: str) -> str: ...\nclass C:\n    @overload\n    def value(self, item: int) -> int: ...\n    @overload\n    def value(self, item: str) -> str: ...\n    @property\n    def value(self) -> int: ...\n    from dep import Item as Member\n    @overload\n    def Member(self, item: int) -> int: ...\n    @overload\n    def Member(self, item: str) -> str: ...\n",
    )
    .unwrap();
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name("collisions");
    assert!(matches!(
        produce_stubs(options.clone()),
        Err(StubFailure::Incomplete(_))
    ));

    let partial = produce_stubs(options.allow_partial(true)).unwrap();
    assert!(!partial.complete());
    assert_eq!(
        partial
            .overloads()
            .iter()
            .map(pyo3_bindgen_engine::StubOverload::path)
            .collect::<Vec<_>>(),
        ["collisions.free"]
    );
    assert!(
        partial
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.code() == "overload_noncallable_collision")
            .count()
            >= 4,
        "diagnostics: {:?}",
        partial.diagnostics()
    );
    let schema_module = module(partial.schema(), "collisions");
    assert!(
        schema_module
            .properties
            .iter()
            .any(|property| property.name == "collisions.attribute")
    );
    let class = schema_module
        .classes
        .iter()
        .find(|class| class.name == "collisions.C")
        .unwrap();
    assert!(
        class
            .properties
            .iter()
            .any(|property| property.name == "value")
    );

    let wire: Value = serde_json::from_str(&partial.to_json().unwrap()).unwrap();
    assert!(
        stub_validator().is_valid(&wire),
        "invalid collision wire: {wire}"
    );
    assert_eq!(
        wire["extensions"]["pyo3_bindgen.stub"]["overloads"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn malformed_unindented_class_body_is_rejected() {
    let invalid_cases = [
        ("class", "class Box:\n"),
        ("class_comment", "class Box:\n    # only a comment\n"),
        ("function", "def parse():\n"),
        ("function_comment", "def parse():\n    # only a comment\n"),
        ("if", "if True:\n"),
        ("if_comment", "if True:\n    # only a comment\n"),
        ("elif", "if False:\n    pass\nelif True:\n"),
        (
            "elif_comment",
            "if False:\n    pass\nelif True:\n    # only a comment\n",
        ),
        ("else", "if False:\n    pass\nelse:\n"),
        (
            "else_comment",
            "if True:\n    pass\nelse:\n    # only a comment\n",
        ),
        (
            "unindented",
            "from typing import overload\nclass Box:\n@overload\ndef parse(self, value: int) -> int: ...\n@overload\ndef parse(self, value: str) -> str: ...\n",
        ),
    ];
    for (module_name, source) in invalid_cases {
        let temp = bounded_consumer::OwnedTempDir::allocate(&format!(
            "stub_malformed_empty_{module_name}"
        ))
        .unwrap();
        fs::write(temp.path().join(format!("{module_name}.pyi")), source).unwrap();
        let result = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name(module_name),
        );
        assert!(
            matches!(result, Err(StubFailure::MalformedSyntax { .. })),
            "producer accepted malformed {module_name} suite: {result:?}"
        );
        let partial = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name(module_name)
                .allow_partial(true),
        );
        assert!(
            matches!(partial, Err(StubFailure::MalformedSyntax { .. })),
            "partial mode accepted malformed {module_name} suite: {partial:?}"
        );
    }

    let temp =
        bounded_consumer::OwnedTempDir::allocate("stub_malformed_empty_valid_bodies").unwrap();
    fs::write(
        temp.path().join("valid.pyi"),
        "class Box:\n    ...\nclass Other:\n    pass\ndef parse(value: int) -> int: ...\nif True:\n    ...\nelse:\n    pass\n",
    )
    .unwrap();
    let valid = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("valid"),
    )
    .unwrap();
    assert!(valid.complete(), "{:?}", valid.diagnostics());

    fs::write(
        temp.path().join("docstrings.pyi"),
        "class Documented:\n    \"class docs\"\ndef documented():\n    \"function docs\"\n",
    )
    .unwrap();
    let docstrings = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("docstrings")
            .allow_partial(true),
    )
    .unwrap();
    assert_eq!(
        module(docstrings.schema(), "docstrings").classes[0]
            .docstring
            .as_deref(),
        Some("class docs")
    );
    assert_eq!(
        module(docstrings.schema(), "docstrings").functions[0]
            .docstring
            .as_deref(),
        Some("function docs")
    );
}

#[test]
fn absent_annotations_stay_distinct_from_any_and_declared_none() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_annotation_presence").unwrap();
    fs::write(
        temp.path().join("annotation_presence.pyi"),
        "from typing import Any, overload\ndef missing(value): ...\ndef explicit_any(value: Any) -> Any: ...\ndef declared_none(value: None) -> None: ...\nclass C:\n    @property\n    def missing_property(self): ...\n    @property\n    def explicit_property(self) -> Any: ...\n@overload\ndef choose(value): ...\n@overload\ndef choose(value: Any) -> Any: ...\n",
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("annotation_presence")
            .allow_partial(true),
    )
    .unwrap();
    let ordinary = module(output.schema(), "annotation_presence");
    let missing = ordinary
        .functions
        .iter()
        .find(|function| function.name == "annotation_presence.missing")
        .unwrap();
    assert_eq!(missing.params[0].annotation, "");
    assert_eq!(missing.return_type, "");
    let explicit_any = ordinary
        .functions
        .iter()
        .find(|function| function.name == "annotation_presence.explicit_any")
        .unwrap();
    assert_eq!(explicit_any.params[0].annotation, "Any");
    assert_eq!(explicit_any.return_type, "Any");
    let declared_none = ordinary
        .functions
        .iter()
        .find(|function| function.name == "annotation_presence.declared_none")
        .unwrap();
    assert_eq!(declared_none.params[0].annotation, "None");
    assert_eq!(declared_none.return_type, "None");
    let class = &ordinary.classes[0];
    assert_eq!(
        class
            .properties
            .iter()
            .find(|property| property.name == "missing_property")
            .unwrap()
            .py_type,
        ""
    );
    assert_eq!(
        class
            .properties
            .iter()
            .find(|property| property.name == "explicit_property")
            .unwrap()
            .py_type,
        "Any"
    );

    let overload = output
        .overloads()
        .iter()
        .find(|overload| overload.path() == "annotation_presence.choose")
        .unwrap();
    assert_eq!(overload.signatures()[0].parameters()[0].annotation(), "");
    assert_eq!(overload.signatures()[0].return_type(), "");
    assert_eq!(overload.signatures()[1].parameters()[0].annotation(), "Any");
    assert_eq!(overload.signatures()[1].return_type(), "Any");
}

#[test]
fn codegen_from_stub_retains_producer_diagnostics_completeness_and_source_identity() {
    let make_output = || produce_stubs(options("overloads")).unwrap();
    let output = make_output();
    assert!(output.complete());
    let ordinary = Codegen::default()
        .modules_from_ir(output.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let generated = Codegen::default()
        .modules_from_stub(output)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(
        generated.report.complete,
        "IR generation completeness is separate from producer completeness"
    );
    assert!(!generated.report.diagnostics.iter().any(|item| {
        item.code == "stub_source_incomplete" && item.path.as_deref() == Some("pyo3_bindgen.stub")
    }));
    assert_ne!(generated.report.operation_id, ordinary.report.operation_id);
    let repeated = Codegen::default()
        .modules_from_stub(make_output())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert_eq!(generated.report.operation_id, repeated.report.operation_id);
}

#[test]
fn malformed_method_receivers_are_diagnosed_and_omitted() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_method_receivers").unwrap();
    fs::write(
        temp.path().join("bad_receivers.pyi"),
        "class C:\n    @classmethod\n    def missing() -> int: ...\n    @classmethod\n    def keyword(*, cls: int) -> int: ...\n    def keyword_only(*, this: int) -> int: ...\n",
    )
    .unwrap();

    let partial = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("bad_receivers")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!partial.complete());
    let class = &module(partial.schema(), "bad_receivers").classes[0];
    assert_eq!(class.methods, []);
    assert_eq!(
        partial
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.code() == "invalid_method_receiver")
            .count(),
        3
    );
}

#[test]
fn imports_aliases_cycles_and_malformed_syntax_have_bounded_stable_outcomes() {
    let imported = produce_stubs(options("import_graph")).unwrap();
    assert!(imported.complete(), "{:?}", imported.diagnostics());
    assert!(
        module(imported.schema(), "import_graph")
            .imports
            .iter()
            .any(|item| item.target.ends_with("PublicRecord"))
    );
    assert!(
        imported
            .sources()
            .iter()
            .any(|item| item.path() == "import_graph/models.pyi")
    );
    assert!(
        !module(imported.schema(), "import_graph")
            .imports
            .iter()
            .any(|item| item.target == "import_graph.model_module")
    );

    let typing_aliases = produce_stubs(options("aliases")).unwrap();
    assert!(
        typing_aliases.complete(),
        "{:?}",
        typing_aliases.diagnostics()
    );
    let accept = module(typing_aliases.schema(), "aliases")
        .functions
        .iter()
        .find(|item| item.name == "aliases.accept")
        .unwrap();
    assert!(accept.params[0].annotation.contains("Optional"));
    assert!(accept.params[0].annotation.contains("models.Record"));
    assert!(accept.return_type.contains("Sequence"));
    assert!(accept.return_type.contains("models.Record"));

    let alias_chain = produce_stubs(options("aliases_chain")).unwrap();
    let resolve = module(alias_chain.schema(), "aliases_chain")
        .functions
        .iter()
        .find(|item| item.name == "aliases_chain.resolve")
        .unwrap();
    assert_eq!(resolve.params[0].annotation, "int");
    assert_eq!(resolve.return_type, "int");

    assert!(matches!(
        produce_stubs(options("aliases_cycle")),
        Err(StubFailure::Incomplete(_))
    ));
    let alias_cycle = produce_stubs(options("aliases_cycle").allow_partial(true)).unwrap();
    assert!(
        alias_cycle
            .diagnostics()
            .iter()
            .any(|item| item.code() == "alias_cycle")
    );

    assert!(matches!(
        produce_stubs(options("aliases_cycle_graph")),
        Err(StubFailure::Incomplete(_))
    ));
    let cycle_graph = produce_stubs(options("aliases_cycle_graph").allow_partial(true)).unwrap();
    let cycle_diagnostic = cycle_graph
        .diagnostics()
        .iter()
        .find(|item| item.code() == "alias_cycle")
        .expect("three-node alias cycle must be diagnosed");
    assert!(
        cycle_diagnostic
            .message()
            .contains("Alpha -> Beta -> Gamma -> Alpha"),
        "cycle diagnostic must report the full graph path: {}",
        cycle_diagnostic.message()
    );

    let cyclic = produce_stubs(options("cycle_a").allow_partial(true)).unwrap();
    assert!(
        cyclic.sources().len() <= 2,
        "cycle traversal must stop at visited source identities"
    );

    let first = produce_stubs(options("malformed").allow_partial(true)).unwrap_err();
    let second = produce_stubs(options("malformed").allow_partial(true)).unwrap_err();
    assert!(matches!(first, StubFailure::MalformedSyntax { .. }));
    assert_eq!(first.to_string(), second.to_string());
}

#[test]
fn duplicate_modules_and_ambiguous_aliases_are_reported_without_guessing() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_ambiguity").unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    fs::write(first.join("same.pyi"), "def value() -> int: ...\n").unwrap();
    fs::write(second.join("same.pyi"), "def value() -> str: ...\n").unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(&first)
                .with_source_root(&second)
                .with_module_name("same")
        ),
        Err(StubFailure::DuplicateModule(_))
    ));

    let aliases = temp.path().join("aliases");
    fs::create_dir_all(&aliases).unwrap();
    fs::write(aliases.join("left.pyi"), "class Item: ...\n").unwrap();
    fs::write(aliases.join("right.pyi"), "class Item: ...\n").unwrap();
    fs::write(
        aliases.join("host.pyi"),
        "from left import Item as Ref\nfrom right import Item as Ref\ndef accept(value: Ref) -> Ref: ...\n",
    )
    .unwrap();
    let partial = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(&aliases)
            .with_module_name("host")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!partial.complete());
    assert!(
        partial
            .diagnostics()
            .iter()
            .any(|item| item.code() == "ambiguous_alias")
    );
}

#[test]
fn adversarial_alias_accessors_guards_and_diagnostic_budgets_fail_closed() {
    use std::fmt::Write as _;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_adversarial_lowering").unwrap();
    let root = temp.path();
    fs::write(
        root.join("dep.pyi"),
        "class Item:\n    pass\nclass T:\n    pass\n",
    )
    .unwrap();
    fs::write(
        root.join("sample.pyi"),
        "from dep import Item\ndef f(value: Item) -> Item: ...\n",
    )
    .unwrap();
    let imported = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("sample")
            .allow_partial(true),
    )
    .unwrap();
    assert!(imported.complete(), "{:?}", imported.diagnostics());
    let sample = module(imported.schema(), "sample");
    let function = sample
        .functions
        .iter()
        .find(|function| function.name == "sample.f")
        .unwrap();
    assert_eq!(function.params[0].annotation, "dep.Item");
    assert_eq!(function.return_type, "dep.Item");
    assert_eq!(sample.imports.len(), 1);
    assert_eq!(sample.imports[0].target, "sample.Item");
    assert_eq!(sample.imports[0].origin, "dep.Item");

    fs::write(
        root.join("properties_bad.pyi"),
        "class C:\n    @property\n    def bad_getter(**kwargs: int) -> int: ...\n    @property\n    def writable(self) -> int: ...\n    @writable.setter\n    def writable(self, *, value: int) -> None: ...\n    @property\n    def bad_setter(self) -> int: ...\n    @bad_setter.setter\n    def bad_setter(self, **kwargs: int) -> None: ...\n    @property\n    def vararg_setter(self) -> int: ...\n    @vararg_setter.setter\n    def vararg_setter(self, *values: int) -> None: ...\n",
    )
    .unwrap();
    let partial = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("properties_bad")
            .allow_partial(true),
    )
    .unwrap();
    let properties = &module(partial.schema(), "properties_bad").classes[0].properties;
    assert!(
        !properties
            .iter()
            .any(|property| property.name == "bad_getter")
    );
    for name in ["writable", "bad_setter", "vararg_setter"] {
        assert!(
            properties
                .iter()
                .find(|property| property.name == name)
                .unwrap()
                .readonly
        );
    }
    assert!(partial.diagnostics().iter().any(|item| {
        item.code() == "invalid_property_getter" && item.path() == Some("properties_bad.pyi")
    }));
    assert!(partial.diagnostics().iter().any(|item| {
        item.code() == "invalid_property_setter" && item.path() == Some("properties_bad.pyi")
    }));

    fs::write(
        root.join("profiles_bad.pyi"),
        "import sys\nif sys.platform == 'win32':\n    def selected() -> int: ...\nelif sys.platform == 'darwin':\n    def selected() -> bytes: ...\nelif FEATURE:\n    def selected() -> str: ...\n",
    )
    .unwrap();
    let guarded = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("profiles_bad")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!guarded.complete());
    assert!(
        guarded
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unknown_condition")
    );

    let unsupported = (0..40).fold(String::new(), |mut unsupported, index| {
        writeln!(unsupported, "if FEATURE_{index}:\n    pass").unwrap();
        unsupported
    });
    fs::write(root.join("diagnostics.pyi"), &unsupported).unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(root)
                .with_module_name("diagnostics")
                .allow_partial(true)
                .with_limits(StubLimits::default().with_max_total_bytes(unsupported.len()))
        ),
        Err(StubFailure::Limit(_))
    ));
}

#[test]
fn module_aliases_are_scoped_and_namespace_collisions_are_diagnosed() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_alias_scope").unwrap();
    let root = temp.path();
    fs::write(root.join("dep.pyi"), "class T: ...\n").unwrap();
    fs::write(
        root.join("user_id.pyi"),
        "from typing import TypeAlias\nUserId: TypeAlias = int\ndef f(value: UserId) -> UserId: ...\n",
    )
    .unwrap();
    let aliases = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("user_id"),
    )
    .unwrap();
    let user_id = module(aliases.schema(), "user_id");
    assert_eq!(user_id.properties, []);
    assert_eq!(user_id.functions[0].params[0].annotation, "int");
    assert_eq!(user_id.functions[0].return_type, "int");

    fs::write(
        root.join("shadowed.pyi"),
        "from dep import T\nclass T: ...\ndef f(value: T) -> T: ...\n",
    )
    .unwrap();
    let shadowed = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("shadowed")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!shadowed.complete());
    assert!(
        shadowed
            .diagnostics()
            .iter()
            .any(|item| item.code() == "ambiguous_alias")
    );
    assert_eq!(module(shadowed.schema(), "shadowed").imports, []);

    fs::write(
        root.join("alias_import_collision.pyi"),
        "from typing import TypeAlias\nfrom dep import T\nT: TypeAlias = str\ndef f(value: T) -> T: ...\n",
    )
    .unwrap();
    let collision = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("alias_import_collision")
            .allow_partial(true),
    )
    .unwrap();
    assert!(!collision.complete());
    assert!(collision.diagnostics().iter().any(|item| {
        item.code() == "ambiguous_alias"
            && item.message().contains("both a type alias and an import")
    }));
    assert_eq!(
        module(collision.schema(), "alias_import_collision").imports,
        []
    );

    fs::write(
        root.join("class_alias.pyi"),
        "from typing import TypeAlias\nclass A:\n    Value: TypeAlias = int\n    def f(self, value: Value) -> Value: ...\n",
    )
    .unwrap();
    let class_alias = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("class_alias")
            .allow_partial(true),
    )
    .unwrap();
    assert!(
        class_alias
            .diagnostics()
            .iter()
            .any(|item| { item.code() == "unsupported_type_alias_scope" })
    );
    assert!(
        module(class_alias.schema(), "class_alias").classes[0]
            .properties
            .iter()
            .all(|property| property.name != "Value")
    );
    let class_method = module(class_alias.schema(), "class_alias").classes[0]
        .methods
        .iter()
        .find(|method| method.name == "class_alias.A.f")
        .unwrap();
    assert_eq!(class_method.params[1].annotation, "Any");
    assert_eq!(class_method.return_type, "Any");

    fs::write(
        root.join("unicode_alias.pyi"),
        "type π = int\ndef f(value: π) -> π: ...\n",
    )
    .unwrap();
    let unicode = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("unicode_alias")
            .allow_partial(true),
    )
    .unwrap();
    assert!(
        unicode
            .diagnostics()
            .iter()
            .any(|item| { item.code() == "unsupported_alias_name" })
    );

    fs::write(
        root.join("duplicate_class.pyi"),
        "class C:\n    def first(self) -> int: ...\nclass C:\n    def second(self) -> str: ...\n",
    )
    .unwrap();
    let duplicate = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("duplicate_class")
            .allow_partial(true),
    )
    .unwrap();
    assert!(
        duplicate
            .diagnostics()
            .iter()
            .any(|item| item.code() == "ambiguous_definition")
    );
    let classes = &module(duplicate.schema(), "duplicate_class").classes;
    assert_eq!(classes.as_slice(), []);

    fs::write(
        root.join("duplicate_function.pyi"),
        "def value() -> int: ...\ndef value() -> str: ...\n",
    )
    .unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(root)
                .with_module_name("duplicate_function")
        ),
        Err(StubFailure::Incomplete(_))
    ));
    let duplicate_function = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("duplicate_function")
            .allow_partial(true),
    )
    .unwrap();
    assert!(duplicate_function.diagnostics().iter().any(|item| {
        item.code() == "duplicate_declaration"
            && item.message().contains("duplicate function declaration")
    }));
    assert!(
        duplicate_function
            .diagnostics()
            .iter()
            .any(|item| item.code() == "ambiguous_definition")
    );
    assert_eq!(
        module(duplicate_function.schema(), "duplicate_function").functions,
        []
    );
}

#[test]
fn file_byte_node_and_nesting_limits_reject_even_in_partial_mode() {
    use std::fmt::Write as _;

    let limits = [
        StubLimits::default().with_max_files(0),
        StubLimits::default().with_max_file_bytes(1),
        StubLimits::default().with_max_total_bytes(1),
        StubLimits::default().with_max_syntax_nodes(1),
        StubLimits::default().with_max_nesting(0),
    ];
    for limit in limits {
        let result = produce_stubs(
            options("static_safe")
                .allow_partial(true)
                .with_limits(limit),
        );
        assert!(
            matches!(result, Err(StubFailure::Limit(_))),
            "limit unexpectedly accepted"
        );
    }
    assert!(matches!(
        produce_stubs(options("import_graph").with_limits(StubLimits::default().with_max_files(1))),
        Err(StubFailure::Limit(_))
    ));

    let expanded = bounded_consumer::OwnedTempDir::allocate("stub_alias_budget").unwrap();
    let source_budget = 4_096;
    let mut source = String::from("type T0 = int\n");
    for index in 1..=14 {
        writeln!(
            source,
            "type T{index} = tuple[T{}, T{}]",
            index - 1,
            index - 1
        )
        .unwrap();
    }
    source.push_str("def expand(value: T14) -> T14: ...\n");
    assert!(source.len() < source_budget);
    fs::write(expanded.path().join("expand.pyi"), &source).unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(expanded.path())
                .with_module_name("expand")
                .allow_partial(true)
                .with_limits(StubLimits::default().with_max_total_bytes(source_budget))
        ),
        Err(StubFailure::Limit(_))
    ));
}

#[test]
fn large_stub_with_many_unreferenced_imports_does_not_exhaust_alias_budget() {
    use std::fmt::Write as _;

    let root =
        bounded_consumer::OwnedTempDir::allocate("stub_unreferenced_import_aliases").unwrap();
    let mut source = String::new();
    for index in 0..200 {
        writeln!(source, "from typing import Any as Unused{index}").unwrap();
    }
    for index in 0..20 {
        writeln!(source, "def function_{index}(value: int) -> str: ...").unwrap();
    }
    assert!(source.len() < 32 * 1024, "{} bytes", source.len());
    assert_eq!(source.matches("from typing import").count(), 200);
    fs::write(root.path().join("many_imports.pyi"), source).unwrap();

    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root.path())
            .with_module_name("many_imports")
            .with_limits(StubLimits::default().with_max_total_bytes(32 * 1024)),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let module = module(output.schema(), "many_imports");
    assert_eq!(module.functions.len(), 20);
    assert_eq!(module.imports, vec![]);
    assert!(module.functions.iter().all(|function| {
        function.params[0].annotation == "int" && function.return_type == "str"
    }));
}

#[test]
fn import_origins_are_not_reresolved_through_other_local_imports() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_import_origin_once").unwrap();
    let source = "import a.b as x\nimport q as a\ndef f(value: x.Foo) -> x.Foo: ...\n";
    fs::write(root.path().join("origins.pyi"), source).unwrap();
    fs::create_dir(root.path().join("a")).unwrap();
    fs::write(root.path().join("a/__init__.pyi"), "").unwrap();
    fs::write(root.path().join("a/b.pyi"), "class Foo: ...\n").unwrap();
    fs::write(root.path().join("q.pyi"), "").unwrap();

    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root.path())
            .with_module_name("origins"),
    )
    .unwrap();
    let function = &module(output.schema(), "origins").functions[0];
    assert_eq!(function.params[0].annotation, "a.b.Foo");
    assert_eq!(function.return_type, "a.b.Foo");
}

#[test]
fn aggregate_source_overflow_keeps_limit_failure_and_diagnostic() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_aggregate_read_limit").unwrap();
    let source = "import child\n";
    fs::write(root.path().join("parent.pyi"), source).unwrap();
    fs::write(root.path().join("child.pyi"), "x".repeat(64)).unwrap();

    let result = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root.path())
            .with_module_name("parent")
            .with_limits(
                StubLimits::default()
                    .with_max_file_bytes(128)
                    .with_max_total_bytes(source.len() + 4),
            ),
    );

    assert!(matches!(
        result,
        Err(StubFailure::Limit(message))
            if message == format!("combined .pyi sources exceed {} bytes", source.len() + 4)
    ));
}

#[cfg(unix)]
#[test]
fn symlink_roots_and_stub_files_are_rejected() {
    use std::os::unix::fs::symlink;
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_symlink").unwrap();
    let link = temp.path().join("root-link");
    symlink(fixture_root(), &link).unwrap();
    assert!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(&link)
                .with_module_name("static_safe")
        )
        .is_err(),
        "symlink root must be rejected"
    );

    let file_root = temp.path().join("files");
    fs::create_dir(&file_root).unwrap();
    symlink(
        fixture_root().join("static_safe.pyi"),
        file_root.join("static_safe.pyi"),
    )
    .unwrap();
    assert!(matches!(
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(&file_root)
                .with_module_name("static_safe")
        ),
        Err(StubFailure::Symlink(_))
    ));
}

#[cfg(unix)]
#[test]
fn relative_import_probe_propagates_source_errors_but_allows_missing_symbols() {
    use std::os::unix::fs::symlink;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_relative_import_probe").unwrap();
    let root = temp.path();
    let package = root.join("pkg");
    fs::create_dir(&package).unwrap();
    fs::write(package.join("__init__.pyi"), "from . import child\n").unwrap();
    let produce = |allow_partial| {
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(root)
                .with_module_name("pkg")
                .allow_partial(allow_partial),
        )
    };

    let outside_file = root.join("outside.pyi");
    fs::write(&outside_file, "def value() -> int: ...\n").unwrap();
    symlink(&outside_file, package.join("child.pyi")).unwrap();
    for allow_partial in [false, true] {
        assert!(matches!(
            produce(allow_partial),
            Err(StubFailure::Symlink(_))
        ));
    }
    fs::remove_file(package.join("child.pyi")).unwrap();

    let outside_dir = root.join("outside_dir");
    fs::create_dir(&outside_dir).unwrap();
    fs::write(
        outside_dir.join("__init__.pyi"),
        "def value() -> int: ...\n",
    )
    .unwrap();
    symlink(&outside_dir, package.join("child")).unwrap();
    for allow_partial in [false, true] {
        assert!(matches!(
            produce(allow_partial),
            Err(StubFailure::Symlink(_))
        ));
    }
    fs::remove_file(package.join("child")).unwrap();

    fs::create_dir(package.join("child")).unwrap();
    fs::write(package.join("child/__init__.pyi"), "...").unwrap();
    fs::write(package.join("child.pyi"), "...").unwrap();
    for allow_partial in [false, true] {
        assert!(matches!(
            produce(allow_partial),
            Err(StubFailure::DuplicateModule(_))
        ));
    }
    fs::remove_dir_all(package.join("child")).unwrap();
    fs::remove_file(package.join("child.pyi")).unwrap();

    for allow_partial in [false, true] {
        let missing = produce(allow_partial).unwrap();
        assert!(missing.complete());
        assert_eq!(module(missing.schema(), "pkg").name, "pkg");
    }
}

#[test]
fn absolute_package_import_probes_child_modules_and_propagates_candidate_errors() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_absolute_import_probe").unwrap();
    let root = temp.path();
    let app = root.join("app");
    let package = root.join("pkg");
    fs::create_dir(&app).unwrap();
    fs::create_dir(&package).unwrap();
    fs::write(app.join("__init__.pyi"), "from pkg import child\n").unwrap();
    fs::write(package.join("__init__.pyi"), "").unwrap();
    fs::write(package.join("child.pyi"), "class Item: ...\n").unwrap();
    let produce = |allow_partial, limits| {
        produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(root)
                .with_module_name("app")
                .with_limits(limits)
                .allow_partial(allow_partial),
        )
    };

    let output = produce(false, StubLimits::default()).unwrap();
    assert_eq!(
        output
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["app/__init__.pyi", "pkg/__init__.pyi", "pkg/child.pyi"]
    );
    assert!(output.complete(), "{:?}", output.diagnostics());
    for allow_partial in [false, true] {
        assert!(matches!(
            produce(allow_partial, StubLimits::default().with_max_files(2)),
            Err(StubFailure::Limit(_))
        ));
    }

    fs::remove_file(package.join("child.pyi")).unwrap();
    let missing_child = produce(false, StubLimits::default()).unwrap();
    assert!(
        missing_child.complete(),
        "{:?}",
        missing_child.diagnostics()
    );
    assert_eq!(
        missing_child
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["app/__init__.pyi", "pkg/__init__.pyi"]
    );

    fs::create_dir(package.join("child")).unwrap();
    fs::write(package.join("child/__init__.pyi"), "class Item: ...\n").unwrap();
    fs::write(package.join("child.pyi"), "class Other: ...\n").unwrap();
    for allow_partial in [false, true] {
        assert!(matches!(
            produce(allow_partial, StubLimits::default()),
            Err(StubFailure::DuplicateModule(_))
        ));
    }
}

#[cfg(unix)]
#[test]
fn absolute_package_import_propagates_symlink_candidate_errors() {
    use std::os::unix::fs::symlink;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_absolute_symlink_probe").unwrap();
    let root = temp.path();
    fs::create_dir(root.join("app")).unwrap();
    fs::create_dir(root.join("pkg")).unwrap();
    fs::write(root.join("app/__init__.pyi"), "from pkg import child\n").unwrap();
    fs::write(root.join("pkg/__init__.pyi"), "").unwrap();
    fs::write(root.join("outside.pyi"), "class Item: ...\n").unwrap();
    symlink(root.join("outside.pyi"), root.join("pkg/child.pyi")).unwrap();
    for allow_partial in [false, true] {
        assert!(matches!(
            produce_stubs(
                StubOptions::new(profile(3, 12, "linux"))
                    .with_source_root(root)
                    .with_module_name("app")
                    .allow_partial(allow_partial),
            ),
            Err(StubFailure::Symlink(_))
        ));
    }
}

#[test]
fn class_imports_do_not_change_module_imports_or_module_annotations() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_class_import_scope").unwrap();
    let root = temp.path();
    fs::create_dir(root.join("pkg")).unwrap();
    fs::create_dir(root.join("dep")).unwrap();
    fs::write(
        root.join("pkg/__init__.pyi"),
        "class C:\n    from dep import Item\n\ndef f(value: Item) -> Item: ...\n",
    )
    .unwrap();
    fs::write(root.join("dep/__init__.pyi"), "class Item: ...\n").unwrap();

    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("pkg")
            .allow_partial(true),
    )
    .unwrap();
    let pkg = module(output.schema(), "pkg");
    let function = pkg
        .functions
        .iter()
        .find(|item| item.name == "pkg.f")
        .unwrap();
    assert_eq!(pkg.imports, []);
    assert_eq!(function.params[0].annotation, "Item");
    assert_eq!(function.return_type, "Item");
    assert_eq!(
        output
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["pkg/__init__.pyi"]
    );
    assert!(!output.complete());
    assert!(
        output
            .diagnostics()
            .iter()
            .any(|item| item.code() == "unsupported_class_member")
    );
}

#[test]
fn quoted_forward_annotation_escapes_are_decoded_and_generated_bindings_run() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_escaped_forward").unwrap();
    let root = temp.path();
    fs::write(
        root.join("escaped_forward.pyi"),
        "def f(value: \"\\u0069nt\", octal_value: \"\\151nt\", unicode_lower: u\"int\", unicode_upper: U\"int\") -> \"\\x69nt\": ...\n",
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(root)
            .with_module_name("escaped_forward"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let function = &module(output.schema(), "escaped_forward").functions[0];
    assert_eq!(function.params[0].annotation, "int");
    assert_eq!(function.params[1].annotation, "int");
    assert_eq!(function.params[2].annotation, "int");
    assert_eq!(function.params[3].annotation, "int");
    assert_eq!(function.return_type, "int");

    let generated = Codegen::default()
        .modules_from_ir(output.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .as_ref()
        .to_owned();
    assert!(
        generated.contains("value: ::core::primitive::i64"),
        "{generated}"
    );
    assert!(
        generated.contains("octal_value: ::core::primitive::i64"),
        "{generated}"
    );
    assert!(
        generated.contains("unicode_lower: ::core::primitive::i64"),
        "{generated}"
    );
    assert!(
        generated.contains("unicode_upper: ::core::primitive::i64"),
        "{generated}"
    );
    assert!(
        generated.contains("PyResult<::core::primitive::i64>"),
        "{generated}"
    );
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("stub_escaped_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        "use pyo3::{prelude::*, types::PyModule};\ninclude!(\"bindings.rs\");\n#[test]\nfn generated_call_runs() -> PyResult<()> { Python::attach(|py| { let code = std::ffi::CString::new(\"def f(value, octal_value, unicode_lower, unicode_upper): return value + octal_value + unicode_lower + unicode_upper + 1\\n\").unwrap(); let module = PyModule::from_code(py, &code, pyo3::ffi::c_str!(\"escaped_forward.py\"), pyo3::ffi::c_str!(\"escaped_forward\"))?; py.import(\"sys\")?.getattr(\"modules\")?.set_item(\"escaped_forward\", module)?; assert_eq!(escaped_forward::f(py, 39, 1, 1, 0)?, 42); Ok(()) }) }\n",
    )
    .unwrap();
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"pyo3_bindgen_escaped_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={}\", features = [\"auto-initialize\"] }}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION")
        ),
    )
    .unwrap();
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    let result = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap();
    assert!(
        result.status.success(),
        "escaped annotation consumer failed:\n{}\n{}",
        result.stdout,
        result.stderr
    );
}

#[test]
fn octal_annotation_escapes_consume_up_to_three_digits() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_octal_annotation_escape").unwrap();
    fs::write(
        temp.path().join("octal_escape.pyi"),
        r#"def f(one: "\1", two: "\12", three: "\151nt", stop: "\15x") -> int: ...
"#,
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("octal_escape"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let function = &module(output.schema(), "octal_escape").functions[0];
    assert_eq!(function.params[0].annotation, "\u{1}");
    assert_eq!(function.params[1].annotation, "\n");
    assert_eq!(function.params[2].annotation, "int");
    assert_eq!(function.params[3].annotation, "\rx");
}

#[test]
fn unsupported_annotation_and_export_string_escapes_are_diagnosed() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_unsupported_string_escape").unwrap();
    fs::write(
        temp.path().join("named_escape.pyi"),
        "def f(value: \"\\N{GREEK SMALL LETTER ALPHA}\") -> \"\\N{NO SUCH UNICODE CHARACTER}\": ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("invalid_escape.pyi"),
        "def f(value: \"\\x6\") -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("raw_escape.pyi"),
        "def f(value: r\"\\x6\") -> int: ...\ndef g(value: r\"\\N{LATIN SMALL LETTER I}\") -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("named_export.pyi"),
        "__all__ = [\"\\N{GREEK SMALL LETTER ALPHA}\"]\ndef item() -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("docstring_escape.pyi"),
        "\"\\N{GREEK SMALL LETTER ALPHA}\"\ndef item() -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("bytes_annotation.pyi"),
        "def f(value: b\"int\") -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("fstring_annotation.pyi"),
        "def f(value: f\"int\") -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("raw_fstring_annotation.pyi"),
        "def f(value: rf\"int\") -> int: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("template_annotation.pyi"),
        "def f(value: t\"int\") -> int: ...\n",
    )
    .unwrap();

    for (name, diagnostic) in [
        ("fstring_annotation", "unsupported_annotation_string"),
        ("raw_fstring_annotation", "unsupported_annotation_string"),
        ("template_annotation", "unsupported_annotation_string"),
        ("bytes_annotation", "unsupported_annotation_string"),
        ("named_export", "dynamic_exports"),
        ("docstring_escape", "unsupported_string_literal"),
        ("invalid_escape", "unsupported_annotation_string"),
        ("named_escape", "unsupported_annotation_string"),
    ] {
        assert!(
            matches!(
                produce_stubs(
                    StubOptions::new(profile(3, 12, "linux"))
                        .with_source_root(temp.path())
                        .with_module_name(name),
                ),
                Err(StubFailure::Incomplete(_))
            ),
            "{name} unexpectedly produced strict output"
        );
        let partial = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name(name)
                .allow_partial(true),
        )
        .unwrap();
        assert!(!partial.complete(), "{name} claimed complete");
        assert!(
            partial
                .diagnostics()
                .iter()
                .any(|item| item.code() == diagnostic),
            "{name} lacks {diagnostic}: {:?}",
            partial.diagnostics()
        );
    }

    fs::write(
        temp.path().join("ascii_named_escape.pyi"),
        "\"\\N{LATIN SMALL LETTER I}nt\"\n__all__ = [\"\\N{LATIN SMALL LETTER I}tem\"]\ndef item(value: \"\\N{latin small letter i}nt\") -> \"\\N{LATIN SMALL LETTER I}nt\": ...\n",
    )
    .unwrap();
    let ascii = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("ascii_named_escape"),
    )
    .unwrap();
    assert!(ascii.complete(), "{:?}", ascii.diagnostics());
    let ascii_module = module(ascii.schema(), "ascii_named_escape");
    assert_eq!(ascii_module.docstring.as_deref(), Some("int"));
    assert_eq!(ascii_module.prelude, ["item"]);
    assert_eq!(ascii_module.functions[0].params[0].annotation, "int");
    assert_eq!(ascii_module.functions[0].return_type, "int");

    let raw = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("raw_escape"),
    )
    .unwrap();
    assert!(raw.complete(), "{:?}", raw.diagnostics());
    assert_eq!(
        module(raw.schema(), "raw_escape").functions[0].params[0].annotation,
        r"\x6"
    );
    assert_eq!(
        module(raw.schema(), "raw_escape").functions[1].params[0].annotation,
        r"\N{LATIN SMALL LETTER I}"
    );

    fs::write(
        temp.path().join("ordinary_import.pyi"),
        "from dep import Item\ndef f(value: Item) -> Item: ...\n",
    )
    .unwrap();
    fs::write(temp.path().join("dep.pyi"), "class Item: ...\n").unwrap();
    let imported = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("ordinary_import"),
    )
    .unwrap();
    assert!(imported.complete(), "{:?}", imported.diagnostics());
}

#[test]
fn duplicate_literal_all_names_are_deduplicated_in_source_order() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_duplicate_all").unwrap();
    fs::write(
        temp.path().join("duplicate_all.pyi"),
        "__all__ = [\"g\", \"f\", \"g\"]\ndef f() -> int: ...\ndef g() -> int: ...\n",
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("duplicate_all"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(module(output.schema(), "duplicate_all").prelude, ["g", "f"]);
}

#[test]
fn deterministic_output_ignores_source_root_location_and_default_ir_generation_stays_stable() {
    let first = produce_stubs(options("static_safe")).unwrap();
    let relocated = bounded_consumer::OwnedTempDir::allocate("stub_relocated").unwrap();
    copy_tree(&fixture_root(), relocated.path());
    let second = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(relocated.path())
            .with_module_name("static_safe"),
    )
    .unwrap();
    assert_eq!(first.to_json().unwrap(), second.to_json().unwrap());
    assert_eq!(
        first.to_json().unwrap(),
        produce_stubs(options("static_safe"))
            .unwrap()
            .to_json()
            .unwrap()
    );

    let ordinary: SchemaIr =
        serde_json::from_str(r#"{"modules":[{"name":"unchanged","is_package":false}]}"#).unwrap();
    let generated = Codegen::default()
        .modules_from_ir(ordinary)
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(generated.artifact.as_ref().contains("pub mod unchanged"));
}

fn copy_tree(source: &std::path::Path, destination: &std::path::Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(from, to).unwrap();
        }
    }
}

#[test]
fn a_stub_generated_rust_consumer_compiles_and_calls_the_declared_function_in_both_editions() {
    let output = produce_stubs(options("static_safe")).unwrap();
    let generated = Codegen::default()
        .modules_from_ir(output.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap()
        .artifact
        .as_ref()
        .to_owned();
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("stub_consumer").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/bindings.rs"), generated).unwrap();
    fs::write(
        consumer.path().join("src/lib.rs"),
        r#"
use pyo3::{prelude::*, types::PyModule};
include!("bindings.rs");

#[test]
fn generated_call_runs_against_a_runtime_module() -> PyResult<()> {
    Python::attach(|py| {
        let code = std::ffi::CString::new(
            "def answer(): return 42\nclass Client:\n    def __init__(self, name='default'): self.name = name\n    @classmethod\n    def named(target, self, cls): return target(self + str(cls))\n    @staticmethod\n    def normalize(value): return value.upper()\n",
        )
        .unwrap();
        let module = PyModule::from_code(
            py,
            &code,
            pyo3::ffi::c_str!("static_safe.py"),
            pyo3::ffi::c_str!("static_safe"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("static_safe", module)?;
        assert_eq!(static_safe::answer(py)?, 42);
        let _client = static_safe::Client::named(py, "bound", 3)?;
        assert_eq!(static_safe::Client::normalize(py, "mixed")?, "MIXED");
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
                "[package]\nname = \"pyo3_bindgen_stub_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
            ),
        )
        .unwrap();
        let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        command
            .args(["test", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.status.success(),
            "edition-{edition} stub consumer failed:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
}

#[test]
fn module_assignments_shadow_imports_before_annotations_are_resolved() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_assignment_shadow").unwrap();
    fs::write(temp.path().join("dep.pyi"), "class Item: ...\n").unwrap();
    for assignment in ["Item: int", "Item = 1"] {
        fs::write(
            temp.path().join("host.pyi"),
            format!("from dep import Item\n{assignment}\ndef accept(value: Item) -> Item: ...\n"),
        )
        .unwrap();
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name("host")
                .allow_partial(true),
        )
        .unwrap();
        assert!(
            output.diagnostics().iter().any(|diagnostic| {
                diagnostic.code() == "ambiguous_alias"
                    && diagnostic.message().contains("local declaration 'Item'")
            }),
            "{assignment}: {:?}",
            output.diagnostics()
        );
        let host = module(output.schema(), "host");
        assert!(host.imports.is_empty(), "{assignment}: {:?}", host.imports);
        assert_eq!(host.functions[0].params[0].annotation, "Item");
        assert_eq!(host.functions[0].return_type, "Item");
    }
}

#[test]
fn module_collisions_distinguish_properties_functions_and_overload_owners() {
    let cases = [
        (
            "guard",
            "if sys.platform == 'linux':\n    def Shared() -> int: ...\n    def Shared() -> str: ...\n",
            1,
            0,
        ),
        (
            "property",
            "@property\ndef Shared() -> int: ...\ndef Shared() -> str: ...\n",
            0,
            0,
        ),
        (
            "setter",
            "@Shared.setter\ndef Shared(value: int) -> None: ...\ndef Shared() -> str: ...\n",
            0,
            0,
        ),
        (
            "functions",
            "def Shared() -> int: ...\ndef Shared() -> str: ...\n",
            1,
            0,
        ),
        (
            "overloaded_functions",
            "@overload\ndef Shared(value: int) -> int: ...\n@overload\ndef Shared(value: str) -> str: ...\ndef Shared() -> int: ...\ndef Shared() -> str: ...\n",
            1,
            0,
        ),
        (
            "one_noncallable",
            "@overload\ndef Shared(value: int) -> int: ...\n@overload\ndef Shared(value: str) -> str: ...\ndef Shared() -> int: ...\nShared: int\n",
            1,
            1,
        ),
        (
            "two_noncallables",
            "@overload\ndef Shared(value: int) -> int: ...\n@overload\ndef Shared(value: str) -> str: ...\nShared: int\nShared: str\n",
            1,
            1,
        ),
    ];
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_collision_kinds").unwrap();
    for (case, declarations, ambiguous, noncallable) in cases {
        fs::write(
            temp.path().join("host.pyi"),
            format!("import sys\nfrom typing import overload\n{declarations}"),
        )
        .unwrap();
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name("host")
                .allow_partial(true),
        )
        .unwrap();
        for (code, count) in [
            ("ambiguous_definition", ambiguous),
            ("overload_noncallable_collision", noncallable),
        ] {
            assert_eq!(
                output
                    .diagnostics()
                    .iter()
                    .filter(|diagnostic| diagnostic.code() == code)
                    .count(),
                count,
                "{case}: {code}: {:?}",
                output.diagnostics()
            );
        }
        if ambiguous == 0 {
            assert_eq!(module(output.schema(), "host").functions.len(), 1, "{case}");
            assert_eq!(
                module(output.schema(), "host").functions[0].return_type,
                "str",
                "{case}"
            );
        }
    }
}

#[test]
fn guarded_star_imports_suppress_only_selected_module_overloads() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_star_overload").unwrap();
    fs::write(temp.path().join("dep.pyi"), "class Item: ...\n").unwrap();
    for (platform, collision_count, overload_count) in [("linux", 1, 0), ("win32", 0, 1)] {
        fs::write(temp.path().join("host.pyi"), "import sys\nfrom typing import overload\nif sys.platform == 'linux':\n    from dep import *\n@overload\ndef lookup(value: int) -> int: ...\n@overload\ndef lookup(value: str) -> str: ...\n").unwrap();
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, platform))
                .with_source_root(temp.path())
                .with_module_name("host")
                .allow_partial(true),
        )
        .unwrap();
        assert_eq!(
            output
                .diagnostics()
                .iter()
                .filter(|diagnostic| diagnostic.code() == "overload_noncallable_collision")
                .count(),
            collision_count,
            "{platform}: {:?}",
            output.diagnostics()
        );
        assert_eq!(output.overloads().len(), overload_count, "{platform}");
        assert_eq!(
            module(output.schema(), "host").functions,
            Vec::<pyo3_bindgen_engine::FunctionIr>::new(),
            "{platform}"
        );
    }
}

#[test]
fn type_alias_redefinitions_and_cycles_report_exact_diagnostics() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_alias_diagnostics").unwrap();
    for (source, code, message) in [
        (
            "type Value = int\ntype Value = str\n",
            "ambiguous_alias",
            "type alias 'Value' has conflicting definitions; the first binding was retained",
        ),
        (
            "type Alpha = Beta\ntype Beta = Gamma\ntype Gamma = Alpha\n",
            "alias_cycle",
            "type alias cycle includes Alpha -> Beta -> Gamma -> Alpha",
        ),
    ] {
        fs::write(temp.path().join("host.pyi"), source).unwrap();
        let options = StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("host");
        assert!(matches!(
            produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ));
        let output = produce_stubs(options.allow_partial(true)).unwrap();
        let diagnostics = output
            .diagnostics()
            .iter()
            .filter(|diagnostic| diagnostic.code() == code)
            .collect::<Vec<_>>();
        assert_eq!(diagnostics.len(), 1, "{source}: {:?}", output.diagnostics());
        assert_eq!(diagnostics[0].message(), message);
    }
    fs::write(
        temp.path().join("host.pyi"),
        "type Value = int\ntype Value = int\ndef accept(value: Value) -> Value: ...\n",
    )
    .unwrap();
    let output = produce_stubs(
        StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("host"),
    )
    .unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(
        module(output.schema(), "host").functions[0].return_type,
        "int"
    );
}

#[test]
fn cyclic_annotation_aliases_stop_at_the_first_repeated_spelling() {
    type Case = (&'static str, &'static str, &'static str);
    let cases: &[Case] = &[
        ("type A = B\ntype B = A\n", "A", "A"),
        ("type A = B\ntype B = C\ntype C = A\n", "B", "B"),
        ("type A = B\ntype B = int\n", "A", "int"),
    ];
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_alias_repeat").unwrap();
    for &(aliases, annotation, expected) in cases {
        fs::write(
            temp.path().join("host.pyi"),
            format!("{aliases}def accept(value: {annotation}) -> {annotation}: ...\n"),
        )
        .unwrap();
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name("host")
                .allow_partial(true),
        )
        .unwrap();
        let function = &module(output.schema(), "host").functions[0];
        assert_eq!(function.params[0].annotation, expected, "{aliases}");
        assert_eq!(function.return_type, expected, "{aliases}");
    }
}

#[test]
fn retained_stub_overload_annotations_obey_terminal_node_and_depth_budgets() {
    use pyo3_bindgen_engine::{
        GenerationBudget, GenerationOptions, PyBindgenError, ResourceKind, ResourcePhase,
    };

    type Row = (String, GenerationBudget, ResourceKind);

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_terminal_budget").unwrap();
    let options = StubOptions::new(profile(3, 12, "linux"))
        .with_source_root(temp.path())
        .with_module_name("bounded_overload");
    let wide = format!("tuple[{}]", vec!["int"; 40].join(", "));
    let deep = format!("{}int{}", "list[".repeat(10), "]".repeat(10));
    let rows: [Row; 2] = [
        (
            wide,
            GenerationBudget {
                max_model_nodes: 20,
                ..GenerationBudget::default()
            },
            ResourceKind::ModelNodes,
        ),
        (
            deep,
            GenerationBudget {
                max_recursion_depth: 3,
                ..GenerationBudget::default()
            },
            ResourceKind::RecursionDepth,
        ),
    ];
    for (annotation, budget, kind) in rows {
        fs::write(temp.path().join("bounded_overload.pyi"), format!(
            "from typing import overload\n@overload\ndef choose(value: int) -> {annotation}: ...\n@overload\ndef choose(value: str) -> {annotation}: ...\n"
        )).unwrap();
        let output = produce_stubs(options.clone()).unwrap();
        assert!(output.complete());
        assert_eq!(output.overloads().len(), 1);
        for enabled in [false, true] {
            let make_codegen = || {
                Codegen::default()
                    .with_generation_options(GenerationOptions::new().with_overloads(enabled))
                    .modules_from_stub(output.clone())
                    .unwrap()
            };
            let error = make_codegen().with_budget(budget).generate_artifact_with_report()
                .expect_err("retained overload annotations must be budgeted before lowering, even when disabled");
            assert!(
                matches!(error, PyBindgenError::ResourceLimitExceeded(ref detail)
                if detail.kind == kind && detail.phase == ResourcePhase::Validation && detail.observed > detail.limit),
                "enabled={enabled}: {error}"
            );
            let generated = make_codegen().generate_artifact_with_report().unwrap();
            if enabled {
                assert!(
                    generated
                        .artifact
                        .as_ref()
                        .contains("pub fn choose_overload_1")
                );
                assert!(
                    generated
                        .artifact
                        .as_ref()
                        .contains("pub fn choose_overload_2")
                );
            } else {
                assert_eq!(
                    generated
                        .report
                        .diagnostics
                        .iter()
                        .filter(|item| item.code == "overload_unconsumed")
                        .count(),
                    1
                );
            }
        }
    }
}

#[test]
fn unsupported_class_declarations_keep_specific_diagnostics_and_other_members() {
    type Case = (&'static str, &'static str, &'static str);
    let cases: &[Case] = &[
        (
            "type Value = int",
            "unsupported_type_alias_scope",
            "class-scoped type alias declarations are not represented",
        ),
        (
            "class Inner: ...",
            "nested_class",
            "nested classes are not represented",
        ),
    ];
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_class_declarations").unwrap();
    for &(declaration, code, message) in cases {
        fs::write(
            temp.path().join("host.pyi"),
            format!("class Outer:\n    {declaration}\n    kept: int\n"),
        )
        .unwrap();
        let options = StubOptions::new(profile(3, 12, "linux"))
            .with_source_root(temp.path())
            .with_module_name("host");
        assert!(matches!(
            produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ));
        let output = produce_stubs(options.allow_partial(true)).unwrap();
        assert!(!output.complete());
        let diagnostics: Vec<_> = output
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
            .collect();
        assert_eq!(
            diagnostics,
            [(code, message, Some("host.pyi"), Some(2), Some(5))],
            "{declaration}"
        );
        let classes = &module(output.schema(), "host").classes;
        assert_eq!(classes.len(), 1);
        assert_eq!(classes[0].name, "host.Outer");
        assert_eq!(classes[0].properties.len(), 1);
        assert_eq!(classes[0].properties[0].name, "kept");
        assert_eq!(classes[0].properties[0].py_type, "int");
    }
}

#[test]
fn conflicting_type_aliases_keep_statement_order_in_partial_annotations() {
    type Case = (&'static str, &'static str);
    let cases: &[Case] = &[("", ""), ("if TYPE_CHECKING:\n", "    ")];
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_alias_statement_order").unwrap();
    for &(prefix, indent) in cases {
        let source = format!(
            "{prefix}{indent}type Value = int\n{indent}def before(value: Value) -> Value: ...\n{indent}type Value = str\n{indent}def after(value: Value) -> Value: ...\n"
        );
        fs::write(temp.path().join("host.pyi"), source).unwrap();
        let output = produce_stubs(
            StubOptions::new(profile(3, 12, "linux"))
                .with_source_root(temp.path())
                .with_module_name("host")
                .allow_partial(true),
        )
        .unwrap();
        assert!(!output.complete());
        let codes: Vec<_> = output
            .diagnostics()
            .iter()
            .map(pyo3_bindgen_engine::StubDiagnostic::code)
            .collect();
        assert_eq!(codes, ["ambiguous_alias"]);
        let functions = &module(output.schema(), "host").functions;
        assert_eq!(functions.len(), 2);
        for (function, name, annotation) in [
            (&functions[0], "host.before", "int"),
            (&functions[1], "host.after", "str"),
        ] {
            assert_eq!(function.name, name);
            assert_eq!(function.params.len(), 1);
            assert_eq!(function.params[0].annotation, annotation);
            assert_eq!(function.return_type, annotation);
        }
    }
}
