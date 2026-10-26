#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    Codegen, FunctionKindIr, MethodKindIr, StubFailure, StubOptions, StubTargetProfile,
    produce_stubs,
};
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn options(root: &std::path::Path, module: &str) -> StubOptions {
    options_for(root, module, 3, 12, "linux")
}

fn options_for(
    root: &std::path::Path,
    module: &str,
    python_major: u8,
    python_minor: u8,
    platform: &str,
) -> StubOptions {
    StubOptions::new(StubTargetProfile::new(python_major, python_minor, platform).unwrap())
        .with_source_root(root)
        .with_module_name(module)
}

fn class<'a>(
    schema: &'a pyo3_bindgen_engine::SchemaIr,
    name: &str,
) -> &'a pyo3_bindgen_engine::ClassIr {
    schema
        .modules
        .iter()
        .flat_map(|module| &module.classes)
        .find(|class| class.name == name)
        .unwrap_or_else(|| panic!("missing class {name}"))
}

fn method<'a>(
    class: &'a pyo3_bindgen_engine::ClassIr,
    name: &str,
) -> &'a pyo3_bindgen_engine::FunctionIr {
    class
        .methods
        .iter()
        .find(|method| method.name == name)
        .unwrap_or_else(|| panic!("missing method {name}"))
}

#[test]
fn inherited_special_methods_keep_declaring_annotation_scope_and_child_paths() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_scope").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    fs::write(temp.path().join("dep.pyi"), "class Item: ...\n").unwrap();
    fs::write(
        temp.path().join("pkg/base.pyi"),
        "from dep import Item as LocalItem\nfrom typing import List\nclass dep: ...\nclass Base:\n    def __init__(self, value: 'LocalItem') -> None: ...\n    @staticmethod\n    def build(value: 'list[LocalItem]') -> 'LocalItem': ...\n    @staticmethod\n    def build_typing_list(value: 'List[LocalItem]') -> 'List[LocalItem]': ...\n    @classmethod\n    def from_item(cls, value: 'LocalItem') -> 'Base': ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("pkg/child.pyi"),
        "from pkg.base import Base\nclass LocalItem: ...\nclass dep: ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "pkg.child")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let child = class(output.schema(), "pkg.child.Child");
    assert_eq!(child.base_classes, ["pkg.base.Base"]);

    let constructor = method(child, "pkg.child.Child.__init__");
    assert_eq!(
        constructor.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Constructor
        }
    );
    assert_eq!(constructor.params[1].annotation, "dep.Item");

    let build = method(child, "pkg.child.Child.build");
    assert_eq!(
        build.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static
        }
    );
    assert_eq!(build.params[0].annotation, "builtins.list[dep.Item]");
    assert_eq!(build.return_type, "dep.Item");

    let build_typing_list = method(child, "pkg.child.Child.build_typing_list");
    assert_eq!(
        build_typing_list.params[0].annotation,
        "typing.List[dep.Item]"
    );
    assert_eq!(build_typing_list.return_type, "typing.List[dep.Item]");

    let from_item = method(child, "pkg.child.Child.from_item");
    assert_eq!(
        from_item.kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Class
        }
    );
    assert_eq!(from_item.params[0].name, "value");
    assert_eq!(from_item.params[0].annotation, "dep.Item");
    assert_eq!(from_item.return_type, "pkg.base.Base");
}

#[test]
fn inherited_annotations_stay_in_the_declaring_scope_when_child_names_collide() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_name_scope").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    fs::write(
        temp.path().join("pkg/base.pyi"),
        "from typing import Any, Optional\nclass Base:\n    @staticmethod\n    def value(unknown: Unknown, primitive: int, dynamic: Any, optional: Optional[str], nested: list['Unknown']) -> Unknown: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("pkg/child.pyi"),
        "from pkg.base import Base\nclass Unknown: ...\nclass int: ...\nclass Any: ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "pkg.child")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let child = class(output.schema(), "pkg.child.Child");
    let inherited = method(child, "pkg.child.Child.value");
    assert_eq!(inherited.params[0].annotation, "pkg.base.Unknown");
    assert_eq!(inherited.params[1].annotation, "builtins.int");
    assert_eq!(inherited.params[2].annotation, "typing.Any");
    assert_eq!(
        inherited.params[3].annotation,
        "typing.Optional[builtins.str]"
    );
    assert_eq!(
        inherited.params[4].annotation,
        "builtins.list['pkg.base.Unknown']"
    );
    assert_eq!(inherited.return_type, "pkg.base.Unknown");
}

#[test]
fn declaring_module_names_override_builtin_and_typing_fallbacks() {
    let temp =
        bounded_consumer::OwnedTempDir::allocate("stub_inherited_local_type_shadow").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    fs::write(
        temp.path().join("pkg/base.pyi"),
        "from typing import Any as Dynamic\nclass int: ...\nclass Any: ...\nclass Base:\n    @staticmethod\n    def value(number: int, dynamic: Dynamic, local: Any) -> Any: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("pkg/child.pyi"),
        "from pkg.base import Base\nclass int: ...\nclass Any: ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "pkg.child")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let inherited = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.value",
    );
    assert_eq!(inherited.params[0].annotation, "pkg.base.int");
    assert_eq!(inherited.params[1].annotation, "typing.Any");
    assert_eq!(inherited.params[2].annotation, "pkg.base.Any");
    assert_eq!(inherited.return_type, "pkg.base.Any");
}

#[test]
fn inherited_builtin_class_annotations_keep_builtin_identity() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_builtin_types").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    fs::write(
        temp.path().join("pkg/base.pyi"),
        "class Base:\n    @staticmethod\n    def inspect(value: range, view: memoryview, section: slice, error: Exception) -> ValueError: ...\n    @staticmethod\n    def quoted(value: 'range') -> 'ValueError': ...\n    @staticmethod\n    def os_errors(blocking: BlockingIOError, broken_pipe: BrokenPipeError, child: ChildProcessError, aborted: ConnectionAbortedError, connection: ConnectionError, refused: ConnectionRefusedError, reset: ConnectionResetError, exists: FileExistsError, missing: FileNotFoundError, interrupted: InterruptedError, is_dir: IsADirectoryError, not_dir: NotADirectoryError, denied: PermissionError, process: ProcessLookupError, timeout: TimeoutError) -> TimeoutError: ...\n    @staticmethod\n    def versioned(encoding: EncodingWarning, group: ExceptionGroup, base_group: BaseExceptionGroup, finalizing: PythonFinalizationError, windows: WindowsError) -> ExceptionGroup: ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("pkg/child.pyi"),
        "from pkg.base import Base\nclass Child(Base): ...\n",
    )
    .unwrap();
    fs::write(
        temp.path().join("pkg/shadow.pyi"),
        "class range: ...\nclass ExceptionGroup: ...\nclass Base:\n    @staticmethod\n    def inspect(value: range) -> range: ...\n    @staticmethod\n    def group(value: ExceptionGroup) -> ExceptionGroup: ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "pkg.child")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let inherited = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.inspect",
    );
    assert_eq!(inherited.params[0].annotation, "builtins.range");
    assert_eq!(inherited.params[1].annotation, "builtins.memoryview");
    assert_eq!(inherited.params[2].annotation, "builtins.slice");
    assert_eq!(inherited.params[3].annotation, "builtins.Exception");
    assert_eq!(inherited.return_type, "builtins.ValueError");
    let quoted = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.quoted",
    );
    assert_eq!(quoted.params[0].annotation, "builtins.range");
    assert_eq!(quoted.return_type, "builtins.ValueError");
    let os_errors = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.os_errors",
    );
    assert!(
        os_errors
            .params
            .iter()
            .all(|parameter| parameter.annotation.starts_with("builtins."))
    );
    assert_eq!(os_errors.return_type, "builtins.TimeoutError");
    let versioned = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.versioned",
    );
    assert_eq!(versioned.params[0].annotation, "builtins.EncodingWarning");
    assert_eq!(versioned.params[1].annotation, "builtins.ExceptionGroup");
    assert_eq!(
        versioned.params[2].annotation,
        "builtins.BaseExceptionGroup"
    );
    assert_eq!(
        versioned.params[3].annotation,
        "pkg.base.PythonFinalizationError"
    );
    assert_eq!(versioned.params[4].annotation, "pkg.base.WindowsError");
    assert_eq!(versioned.return_type, "builtins.ExceptionGroup");

    let older = produce_stubs(options_for(temp.path(), "pkg.child", 3, 9, "linux")).unwrap();
    assert!(older.complete(), "{:?}", older.diagnostics());
    let older_versioned = method(
        class(older.schema(), "pkg.child.Child"),
        "pkg.child.Child.versioned",
    );
    assert_eq!(
        older_versioned.params[0].annotation,
        "pkg.base.EncodingWarning"
    );
    assert_eq!(
        older_versioned.params[1].annotation,
        "pkg.base.ExceptionGroup"
    );
    assert_eq!(
        older_versioned.params[2].annotation,
        "pkg.base.BaseExceptionGroup"
    );
    assert_eq!(
        older_versioned.params[3].annotation,
        "pkg.base.PythonFinalizationError"
    );
    assert_eq!(
        older_versioned.params[4].annotation,
        "pkg.base.WindowsError"
    );
    assert_eq!(older_versioned.return_type, "pkg.base.ExceptionGroup");

    let newer = produce_stubs(options_for(temp.path(), "pkg.child", 3, 14, "linux")).unwrap();
    assert!(newer.complete(), "{:?}", newer.diagnostics());
    let newer_versioned = method(
        class(newer.schema(), "pkg.child.Child"),
        "pkg.child.Child.versioned",
    );
    assert_eq!(
        newer_versioned.params[3].annotation,
        "builtins.PythonFinalizationError"
    );

    let windows = produce_stubs(options_for(temp.path(), "pkg.child", 3, 12, "win32")).unwrap();
    assert!(windows.complete(), "{:?}", windows.diagnostics());
    let windows_versioned = method(
        class(windows.schema(), "pkg.child.Child"),
        "pkg.child.Child.versioned",
    );
    assert_eq!(
        windows_versioned.params[4].annotation,
        "builtins.WindowsError"
    );

    let shadowed = produce_stubs(options(temp.path(), "pkg.shadow")).unwrap();
    assert!(shadowed.complete(), "{:?}", shadowed.diagnostics());
    let inherited = method(
        class(shadowed.schema(), "pkg.shadow.Child"),
        "pkg.shadow.Child.inspect",
    );
    assert_eq!(inherited.params[0].annotation, "pkg.shadow.range");
    assert_eq!(inherited.return_type, "pkg.shadow.range");
    let local_exception_group = method(
        class(shadowed.schema(), "pkg.shadow.Child"),
        "pkg.shadow.Child.group",
    );
    assert_eq!(
        local_exception_group.params[0].annotation,
        "pkg.shadow.ExceptionGroup"
    );
    assert_eq!(
        local_exception_group.return_type,
        "pkg.shadow.ExceptionGroup"
    );
}

#[test]
fn inherited_overload_groups_replay_at_the_child_path_with_correlated_signatures() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_overloads").unwrap();
    fs::write(
        temp.path().join("overloaded.pyi"),
        "from typing import overload\nclass Base:\n    @overload\n    @classmethod\n    def make(cls, value: int) -> 'Base': ...\n    @overload\n    @classmethod\n    def make(cls, value: str) -> 'Base': ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "overloaded")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let group = output
        .overloads()
        .iter()
        .find(|group| group.path() == "overloaded.Child.make")
        .expect("inherited overload group at the child path");
    assert_eq!(
        group.kind(),
        &FunctionKindIr::Method {
            method_type: MethodKindIr::Class
        }
    );
    assert_eq!(group.signatures().len(), 2);
    assert_eq!(
        group.signatures()[0].parameters()[0].annotation(),
        "builtins.int"
    );
    assert_eq!(
        group.signatures()[1].parameters()[0].annotation(),
        "builtins.str"
    );
    assert_eq!(group.signatures()[0].return_type(), "overloaded.Base");
    assert_eq!(group.signatures()[1].return_type(), "overloaded.Base");
}

#[test]
fn static_method_resolution_uses_c3_order_and_every_child_declaration_blocks_ancestors() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_c3").unwrap();
    fs::write(
        temp.path().join("mro.pyi"),
        "class Root:\n    @staticmethod\n    def choose(value: int) -> int: ...\nclass Left(Root):\n    @staticmethod\n    def choose(value: int) -> str: ...\nclass Right(Root): ...\nclass Diamond(Left, Right): ...\nclass Reverse(Right, Left): ...\nclass AttributeShadow(Left):\n    choose: int\nclass MethodShadow(Left):\n    def choose(self, value: int) -> bool: ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "mro")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());

    let diamond = class(output.schema(), "mro.Diamond");
    assert_eq!(
        method(diamond, "mro.Diamond.choose").return_type,
        "builtins.str"
    );
    let reverse = class(output.schema(), "mro.Reverse");
    assert_eq!(
        method(reverse, "mro.Reverse.choose").return_type,
        "builtins.str"
    );

    let attribute_shadow = class(output.schema(), "mro.AttributeShadow");
    assert!(
        !attribute_shadow
            .methods
            .iter()
            .any(|method| method.name == "mro.AttributeShadow.choose")
    );
    let method_shadow = class(output.schema(), "mro.MethodShadow");
    assert_eq!(
        method(method_shadow, "mro.MethodShadow.choose").kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Instance
        }
    );

    #[cfg(not(any(PyPy, GraalPy)))]
    {
        use pyo3::ffi;
        use pyo3::prelude::*;
        use pyo3::types::PyModule;

        Python::initialize();
        Python::attach(|py| -> PyResult<()> {
            let source = std::ffi::CString::new(
                "class Root:\n    @staticmethod\n    def choose(value): return 'root'\nclass Left(Root):\n    @staticmethod\n    def choose(value): return 'left'\nclass Right(Root): ...\nclass Reverse(Right, Left): ...\n",
            )
            .unwrap();
            let runtime = PyModule::from_code(
                py,
                &source,
                ffi::c_str!("mro.py"),
                ffi::c_str!("mro"),
            )?;
            let reverse = runtime.getattr("Reverse")?;
            let mro = reverse.getattr("__mro__")?;
            let names = mro
                .try_iter()?
                .map(|item| item?.getattr("__name__")?.extract::<String>())
                .collect::<PyResult<Vec<_>>>()?;
            assert_eq!(names, ["Reverse", "Right", "Left", "Root", "object"]);
            assert_eq!(
                reverse
                    .getattr("choose")?
                    .call1((1,))?
                    .extract::<String>()?,
                "left"
            );
            Ok(())
        })
        .expect("runtime C3 MRO oracle should execute successfully");
    }
}

#[test]
fn opaque_class_suites_suppress_unprovable_inherited_winners() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_opaque").unwrap();
    fs::write(
        temp.path().join("opaque.pyi"),
        "class Base:\n    @staticmethod\n    def choose(value: int) -> int: ...\nclass Child(Base):\n    if dynamic_guard:\n        ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "opaque").allow_partial(true)).unwrap();
    assert!(!output.complete());
    let child = class(output.schema(), "opaque.Child");
    assert!(
        !child
            .methods
            .iter()
            .any(|method| method.name == "opaque.Child.choose")
    );
    assert!(
        output
            .diagnostics()
            .iter()
            .any(|diagnostic| { diagnostic.code() == "conditional_class_member" })
    );
}

#[test]
fn inherited_signature_expansion_obeys_the_total_byte_limit() {
    use std::fmt::Write as _;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_limit").unwrap();
    let mut source =
        String::from("class Base:\n    @staticmethod\n    def large(value: str) -> str: ...\n");
    for index in 0..24 {
        writeln!(source, "class Child{index}(Base): ...").unwrap();
    }
    fs::write(temp.path().join("limited.pyi"), &source).unwrap();

    let limit = source.len() + 256;
    let result = produce_stubs(
        options(temp.path(), "limited").with_limits(
            pyo3_bindgen_engine::StubLimits::default()
                .with_max_file_bytes(limit)
                .with_max_total_bytes(limit),
        ),
    );
    assert!(
        matches!(result, Err(StubFailure::Limit(_))),
        "expansion must fail atomically at its independent byte bound: {result:?}"
    );
}

#[test]
fn invalid_mro_graphs_are_diagnosed_and_partial_ir_has_no_base_edges() {
    let cases = [
        ("missing", "class Child(Missing): ...\n"),
        (
            "duplicate",
            "class Base: ...\nclass Child(Base, Base): ...\n",
        ),
        (
            "cycle",
            "class First(Second): ...\nclass Second(First): ...\n",
        ),
        (
            "inconsistent",
            "class Root: ...\nclass X(Root): ...\nclass Y(Root): ...\nclass A(X, Y): ...\nclass B(Y, X): ...\nclass Z(A, B): ...\n",
        ),
    ];
    for (module, source) in cases {
        let temp = bounded_consumer::OwnedTempDir::allocate("stub_invalid_mro").unwrap();
        fs::write(temp.path().join(format!("{module}.pyi")), source).unwrap();
        let options = options(temp.path(), module);
        assert!(matches!(
            produce_stubs(options.clone()),
            Err(StubFailure::Incomplete(_))
        ));

        let partial = produce_stubs(options.allow_partial(true)).unwrap();
        assert!(!partial.complete(), "{module}");
        assert!(
            partial
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.code() == "inheritance_resolution")
        );
        assert!(
            partial
                .schema()
                .modules
                .iter()
                .flat_map(|module| &module.classes)
                .all(|class| class.base_classes.is_empty())
        );
        Codegen::default()
            .modules_from_stub(partial)
            .unwrap()
            .generate_artifact_with_report()
            .unwrap();
    }
}
