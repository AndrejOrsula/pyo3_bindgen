#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{
    Codegen, FunctionKindIr, MethodKindIr, StubFailure, StubOptions, StubOutput, StubTargetProfile,
    produce_stubs,
};
#[cfg(not(any(PyPy, GraalPy)))]
use std::ffi::CString;
use std::fs;
use std::path::Path;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn options(root: &Path, module: &str) -> StubOptions {
    options_for(root, module, 3, 12, "linux")
}

fn options_for(
    root: &Path,
    module: &str,
    python_major: u8,
    python_minor: u8,
    platform: &str,
) -> StubOptions {
    StubOptions::new(StubTargetProfile::try_new(python_major, python_minor, platform).unwrap())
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

/// Case label, root module, source files, owning class, method, parameter annotations and
/// return annotation.
type ScopeCase = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
);

#[test]
fn inherited_annotations_qualify_names_in_the_declaring_scope() {
    let cases: [ScopeCase; 3] = [
        (
            "child names collide with unresolved and builtin names",
            "pkg.child",
            &[
                (
                    "pkg/base.pyi",
                    "from typing import Any, Optional\nclass Base:\n    @staticmethod\n    def value(unknown: Unknown, primitive: int, dynamic: Any, optional: Optional[str], nested: list['Unknown']) -> Unknown: ...\n",
                ),
                (
                    "pkg/child.pyi",
                    "from pkg.base import Base\nclass Unknown: ...\nclass int: ...\nclass Any: ...\nclass Child(Base): ...\n",
                ),
            ],
            "pkg.child.Child",
            "pkg.child.Child.value",
            &[
                "pkg.base.Unknown",
                "builtins.int",
                "typing.Any",
                "typing.Optional[builtins.str]",
                "builtins.list['pkg.base.Unknown']",
            ],
            "pkg.base.Unknown",
        ),
        (
            "declaring-module classes override builtin and typing fallbacks",
            "pkg.child",
            &[
                (
                    "pkg/base.pyi",
                    "from typing import Any as Dynamic\nclass int: ...\nclass Any: ...\nclass Base:\n    @staticmethod\n    def value(number: int, dynamic: Dynamic, local: Any) -> Any: ...\n",
                ),
                (
                    "pkg/child.pyi",
                    "from pkg.base import Base\nclass int: ...\nclass Any: ...\nclass Child(Base): ...\n",
                ),
            ],
            "pkg.child.Child",
            "pkg.child.Child.value",
            &["pkg.base.int", "typing.Any", "pkg.base.Any"],
            "pkg.base.Any",
        ),
        (
            "dotted references keep module roots and attribute segments",
            "dotted",
            &[
                ("dep.pyi", "class Item: ...\n"),
                (
                    "dotted.pyi",
                    "import dep\nimport typing\nclass Base:\n    @staticmethod\n    def refer(item: dep.Item, spaced: typing .Any, dotted: typing.Any, missing: absent.Thing) -> dep.Item: ...\nclass Child(Base): ...\n",
                ),
            ],
            "dotted.Child",
            "dotted.Child.refer",
            &[
                "dep.Item",
                "typing .Any",
                "typing.Any",
                "dotted.absent.Thing",
            ],
            "dep.Item",
        ),
    ];
    for (case, module, files, owner, name, params, returns) in cases {
        let output = complete_stubs("stub_inherited_scope", module, files);
        assert_eq!(
            signature(&output, owner, name),
            (params.to_vec(), returns),
            "{case}"
        );
    }
}

#[test]
fn inherited_builtin_class_annotations_keep_builtin_identity() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_builtin_types").unwrap();
    fs::create_dir(temp.path().join("pkg")).unwrap();
    fs::write(
        temp.path().join("pkg/base.pyi"),
        "class Base:\n    @staticmethod\n    def inspect(value: range, view: memoryview, section: slice, error: Exception) -> ValueError: ...\n    @staticmethod\n    def quoted(value: 'range') -> 'ValueError': ...\n    @staticmethod\n    def os_errors(blocking: BlockingIOError, broken_pipe: BrokenPipeError, child: ChildProcessError, aborted: ConnectionAbortedError, connection: ConnectionError, refused: ConnectionRefusedError, reset: ConnectionResetError, exists: FileExistsError, missing: FileNotFoundError, interrupted: InterruptedError, is_dir: IsADirectoryError, not_dir: NotADirectoryError, denied: PermissionError, process: ProcessLookupError, timeout: TimeoutError) -> TimeoutError: ...\n    @staticmethod\n    def versioned(encoding: EncodingWarning, group: ExceptionGroup, base_group: BaseExceptionGroup, finalizing: PythonFinalizationError, windows: WindowsError) -> ExceptionGroup: ...\n    @staticmethod\n    def py3_builtins(recursion: RecursionError, missing: ModuleNotFoundError) -> ModuleNotFoundError: ...\n",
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
    let py3_builtins = method(
        class(output.schema(), "pkg.child.Child"),
        "pkg.child.Child.py3_builtins",
    );
    assert_eq!(py3_builtins.params[0].annotation, "builtins.RecursionError");
    assert_eq!(
        py3_builtins.params[1].annotation,
        "builtins.ModuleNotFoundError"
    );
    assert_eq!(py3_builtins.return_type, "builtins.ModuleNotFoundError");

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
            let source = CString::new(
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

fn limited(root: &Path, module: &str, limit: usize) -> StubOptions {
    options(root, module).with_limits(
        pyo3_bindgen_engine::StubLimits::default()
            .with_max_file_bytes(limit)
            .with_max_total_bytes(limit),
    )
}

fn limit_message(result: Result<StubOutput, StubFailure>) -> String {
    match result {
        Err(StubFailure::Limit(message)) => message,
        other => panic!("expected a resource limit failure, got {other:?}"),
    }
}

fn complete_stubs(label: &str, module: &str, files: &[(&str, &str)]) -> StubOutput {
    let temp = bounded_consumer::OwnedTempDir::allocate(label).unwrap();
    for (path, text) in files {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let output = produce_stubs(options(temp.path(), module)).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    output
}

fn signature<'a>(output: &'a StubOutput, owner: &str, name: &str) -> (Vec<&'a str>, &'a str) {
    let inherited = method(class(output.schema(), owner), name);
    let params = inherited
        .params
        .iter()
        .map(|parameter| parameter.annotation.as_str())
        .collect();
    (params, inherited.return_type.as_str())
}

fn has_method(class: &pyo3_bindgen_engine::ClassIr, name: &str) -> bool {
    class.methods.iter().any(|method| method.name == name)
}

fn has_overload(output: &StubOutput, path: &str) -> bool {
    output.overloads().iter().any(|group| group.path() == path)
}

#[test]
fn inherited_members_skip_instance_methods_and_names_declared_by_nearer_classes() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_decided").unwrap();
    fs::write(
        temp.path().join("decided.pyi"),
        "from typing import overload\nclass Root:\n    @staticmethod\n    def hidden(value: int) -> int: ...\n    @overload\n    @classmethod\n    def make(cls, value: int) -> int: ...\n    @overload\n    @classmethod\n    def make(cls, value: str) -> str: ...\n    def instance(self) -> int: ...\n    @overload\n    def instance_overload(self, value: int) -> int: ...\n    @overload\n    def instance_overload(self, value: str) -> str: ...\nclass Mid(Root):\n    hidden: int\nclass Child(Mid):\n    @staticmethod\n    def make(value: bytes) -> bytes: ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "decided")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert!(has_overload(&output, "decided.Mid.make"));
    let child = class(output.schema(), "decided.Child");
    assert!(!has_method(child, "decided.Child.hidden"));
    assert_eq!(
        method(child, "decided.Child.make").kind,
        FunctionKindIr::Method {
            method_type: MethodKindIr::Static
        }
    );
    assert!(!has_overload(&output, "decided.Child.make"));
    for owner in ["Mid", "Child"] {
        let owner_class = class(output.schema(), &format!("decided.{owner}"));
        assert!(!has_method(
            owner_class,
            &format!("decided.{owner}.instance")
        ));
        assert!(!has_overload(
            &output,
            &format!("decided.{owner}.instance_overload")
        ));
    }
}

#[test]
fn inherited_literal_metadata_is_refused_but_similarly_named_generics_are_copied() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_literal").unwrap();
    fs::write(
        temp.path().join("lit.pyi"),
        "from typing import Literal, overload\nclass MyLiteral: ...\nclass Base:\n    @staticmethod\n    def literal_param(value: Literal[1]) -> int: ...\n    @staticmethod\n    def literal_return() -> Literal[1]: ...\n    @overload\n    @staticmethod\n    def overload_return(value: int) -> Literal[1]: ...\n    @overload\n    @staticmethod\n    def overload_return(value: str) -> str: ...\n    @overload\n    @staticmethod\n    def overload_param(value: Literal[1]) -> int: ...\n    @overload\n    @staticmethod\n    def overload_param(value: str) -> str: ...\n    @staticmethod\n    def similar(value: MyLiteral[int]) -> MyLiteral[int]: ...\nclass Child(Base): ...\n",
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "lit").allow_partial(true)).unwrap();
    let child = class(output.schema(), "lit.Child");
    assert!(!has_method(child, "lit.Child.literal_param"));
    assert!(!has_method(child, "lit.Child.literal_return"));
    assert!(!has_overload(&output, "lit.Child.overload_return"));
    assert!(!has_overload(&output, "lit.Child.overload_param"));
    for member in [
        "literal_param",
        "literal_return",
        "overload_return",
        "overload_param",
    ] {
        let expected = format!("inherited callable 'lit.Child.{member}' has annotation");
        assert!(
            output.diagnostics().iter().any(|diagnostic| {
                diagnostic.code() == "inherited_annotation_unsupported"
                    && diagnostic.message().contains(&expected)
            }),
            "{member}: {:?}",
            output.diagnostics()
        );
    }
    let similar = method(child, "lit.Child.similar");
    assert_eq!(similar.params[0].annotation, "lit.MyLiteral[builtins.int]");
    assert_eq!(similar.return_type, "lit.MyLiteral[builtins.int]");
}

#[test]
fn inherited_quoted_annotation_segments_keep_escapes_verbatim() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_quoted").unwrap();
    fs::write(
        temp.path().join("quoted.pyi"),
        r#"class Base:
    @staticmethod
    def quoted(escaped_quote: tuple['a\'b', Unknown], later_escape: tuple['Unknown', 'x\\y'], escaped_backslash: tuple['a\\', Unknown], unterminated: "Foo['bar") -> int: ...
class Child(Base): ...
"#,
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "quoted")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let inherited = method(
        class(output.schema(), "quoted.Child"),
        "quoted.Child.quoted",
    );
    let annotations = inherited
        .params
        .iter()
        .map(|parameter| parameter.annotation.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        annotations,
        [
            r"builtins.tuple['a\'b', quoted.Unknown]",
            r"builtins.tuple['quoted.Unknown', 'x\\y']",
            r"builtins.tuple['a\\', quoted.Unknown]",
            "quoted.Foo['quoted.bar",
        ]
    );
}

#[test]
fn inherited_annotation_scanning_work_is_bounded_when_imports_amplify_it() {
    use std::fmt::Write as _;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_work").unwrap();
    let names = (0..40).map(|index| format!("X{index}")).collect::<Vec<_>>();
    let mut dependency = String::new();
    for name in &names {
        writeln!(dependency, "class {name}: ...").unwrap();
    }
    fs::write(temp.path().join("dep.pyi"), dependency).unwrap();
    let fields = vec!["int"; 80].join(", ");
    fs::write(
        temp.path().join("amplify.pyi"),
        format!(
            "from dep import {}\nclass Base:\n    @staticmethod\n    def wide(value: tuple[{fields}]) -> int: ...\nclass Child(Base): ...\n",
            names.join(", ")
        ),
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "amplify")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert!(has_method(
        class(output.schema(), "amplify.Child"),
        "amplify.Child.wide"
    ));
    let message = limit_message(produce_stubs(limited(temp.path(), "amplify", 8_192)));
    assert!(
        message.contains("inherited callable expansion work exceeded"),
        "{message}"
    );
}

#[test]
fn inherited_docstring_copies_count_against_the_expansion_byte_budget() {
    use std::fmt::Write as _;

    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_docstring").unwrap();
    let mut source = format!(
        "class Base:\n    @staticmethod\n    def documented(value: str) -> str:\n        \"\"\"{}\"\"\"\n",
        "x".repeat(1_500)
    );
    for index in 0..4 {
        writeln!(source, "class Child{index}(Base): ...").unwrap();
    }
    fs::write(temp.path().join("docs.pyi"), &source).unwrap();

    let output = produce_stubs(options(temp.path(), "docs")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let copied = method(
        class(output.schema(), "docs.Child3"),
        "docs.Child3.documented",
    );
    assert_eq!(copied.docstring.as_deref().map(str::len), Some(1_500));
    let message = limit_message(produce_stubs(limited(
        temp.path(),
        "docs",
        source.len() + 256,
    )));
    assert!(
        message.contains("inherited callable expansion exceeded"),
        "{message}"
    );
}

#[test]
fn class_hierarchy_bound_counts_copied_base_names_before_callable_expansion() {
    let temp = bounded_consumer::OwnedTempDir::allocate("stub_inherited_graph_bound").unwrap();
    let names = (0..40).map(|index| format!("B{index}")).collect::<Vec<_>>();
    let bases = names
        .iter()
        .map(|name| ["class ", name, ": ...\n"].concat())
        .collect::<String>();
    fs::write(temp.path().join("z_base.pyi"), bases).unwrap();
    let list = names.join(", ");
    fs::write(
        temp.path().join("a_child.pyi"),
        format!("from z_base import {list}\nclass C({list}): ...\n"),
    )
    .unwrap();

    let output = produce_stubs(options(temp.path(), "a_child")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let copied_base_bytes = class(output.schema(), "a_child.C")
        .base_classes
        .iter()
        .map(|base| base.len() + 24)
        .sum::<usize>();

    let below = limit_message(produce_stubs(limited(
        temp.path(),
        "a_child",
        copied_base_bytes - 1,
    )));
    assert!(
        below.contains("inherited class hierarchy exceeded"),
        "{below}"
    );
    let at = limit_message(produce_stubs(limited(
        temp.path(),
        "a_child",
        copied_base_bytes,
    )));
    assert!(at.contains("inherited callable expansion exceeded"), "{at}");
}
