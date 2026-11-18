#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use pyo3_bindgen_engine::{Codegen, StubFailure, StubOptions, StubTargetProfile};
use std::fs;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn options(root: &bounded_consumer::OwnedTempDir, module: &str) -> StubOptions {
    StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").unwrap())
        .with_source_root(root.path())
        .with_module_name(module)
}

#[test]
fn dotted_static_import_acquires_existing_parent_package_stubs() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_parent_imports").unwrap();
    fs::create_dir_all(root.path().join("pkg/sub/deep")).unwrap();
    fs::write(root.path().join("pkg/__init__.pyi"), "class Base: ...\n").unwrap();
    fs::write(root.path().join("pkg/sub/__init__.pyi"), "class Mid: ...\n").unwrap();
    fs::write(
        root.path().join("pkg/sub/deep/__init__.pyi"),
        "class Leaf: ...\n",
    )
    .unwrap();
    fs::write(
        root.path().join("host.pyi"),
        "import pkg.sub\nimport pkg.sub.deep as deep\nfrom pkg.sub import Mid as ParentMid\ndef accept(value: pkg.Base, middle: ParentMid) -> deep.Leaf: ...\n",
    )
    .unwrap();

    let output = pyo3_bindgen_engine::produce_stubs(options(&root, "host")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let paths = output
        .sources()
        .iter()
        .map(pyo3_bindgen_engine::StubSource::path)
        .collect::<Vec<_>>();
    assert_eq!(
        paths,
        [
            "host.pyi",
            "pkg/__init__.pyi",
            "pkg/sub/__init__.pyi",
            "pkg/sub/deep/__init__.pyi"
        ]
    );
    let host = output
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "host")
        .unwrap();
    assert_eq!(host.functions[0].params[0].annotation, "pkg.Base");
    assert_eq!(host.functions[0].params[1].annotation, "pkg.sub.Mid");
    assert_eq!(host.functions[0].return_type, "pkg.sub.deep.Leaf");

    let generated = Codegen::default()
        .modules_from_stub(output)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();
    let consumer = format!(
        "{generated}\npub fn typed_accept<'py>(py: ::pyo3::Python<'py>, value: &pkg::Base, middle: &pkg::sub::Mid) -> ::pyo3::PyResult<pkg::sub::deep::Leaf> {{ host::accept(py, value, middle) }}"
    );
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    let manifest = format!(
        "[package]\nname = \"stub_parent_import_consumer\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", default-features = false, features = [\"py-clone\"] }}\n"
    );
    bounded_consumer::assert_consumer_compiles(
        &consumer,
        "stub_parent_import_consumer",
        bounded_consumer::ConsumerManifest::Inline(&manifest),
        &["--offline", "--quiet"],
    );
}

#[test]
fn dotted_import_alias_does_not_rewrite_attribute_segments() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_dotted_alias").unwrap();
    fs::create_dir_all(root.path().join("torch")).unwrap();
    fs::write(
        root.path().join("torch/__init__.pyi"),
        "class Tensor: ...\n",
    )
    .unwrap();
    fs::write(
        root.path().join("host.pyi"),
        "import torch\nfrom torch import Tensor\ndef accept(value: torch.Tensor) -> Tensor: ...\n",
    )
    .unwrap();

    let output = pyo3_bindgen_engine::produce_stubs(options(&root, "host")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    let host = output
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "host")
        .unwrap();
    assert_eq!(host.functions[0].params[0].annotation, "torch.Tensor");
    assert_eq!(host.functions[0].return_type, "torch.Tensor");

    let generated = Codegen::default()
        .modules_from_stub(output)
        .unwrap()
        .generate()
        .unwrap()
        .to_string();
    assert!(
        generated.contains("p_value : & super :: torch :: Tensor"),
        "{generated}"
    );
    assert!(
        generated.contains(":: pyo3 :: PyResult < super :: torch :: Tensor >"),
        "{generated}"
    );
    assert!(!generated.contains("torch :: torch"), "{generated}");
}

#[test]
fn missing_parent_initializer_is_allowed_for_namespace_packages() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_namespace_parent").unwrap();
    fs::create_dir_all(root.path().join("ns")).unwrap();
    fs::write(root.path().join("ns/sub.pyi"), "class Item: ...\n").unwrap();
    fs::write(
        root.path().join("host.pyi"),
        "from ns import sub as imported_sub\n",
    )
    .unwrap();

    let output = pyo3_bindgen_engine::produce_stubs(options(&root, "host")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(
        output
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["host.pyi", "ns/sub.pyi"]
    );

    fs::write(root.path().join("host.pyi"), "from ns import missing\n").unwrap();
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root, "host")),
        Err(StubFailure::Incomplete(_))
    ));
    let partial =
        pyo3_bindgen_engine::produce_stubs(options(&root, "host").allow_partial(true)).unwrap();
    assert!(partial.diagnostics().iter().any(|diagnostic| {
        diagnostic.code() == "unresolved_import" && diagnostic.path() == Some("host.pyi")
    }));
}

#[test]
fn unresolved_named_import_is_diagnosed_alongside_namespace_submodules() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_namespace_missing_name").unwrap();
    fs::create_dir_all(root.path().join("ns")).unwrap();
    fs::write(root.path().join("ns/sub.pyi"), "class Item: ...\n").unwrap();
    fs::write(
        root.path().join("host.pyi"),
        "from ns import sub, missing\n",
    )
    .unwrap();

    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root, "host")),
        Err(StubFailure::Incomplete(_))
    ));
    let partial =
        pyo3_bindgen_engine::produce_stubs(options(&root, "host").allow_partial(true)).unwrap();
    assert!(partial.diagnostics().iter().any(|diagnostic| {
        diagnostic.code() == "unresolved_import" && diagnostic.path() == Some("host.pyi")
    }));
    assert!(
        partial
            .sources()
            .iter()
            .any(|source| source.path() == "ns/sub.pyi")
    );
}

#[test]
fn relative_import_resolves_from_a_namespace_package() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_relative_namespace").unwrap();
    fs::create_dir_all(root.path().join("ns")).unwrap();
    fs::write(root.path().join("ns/host.pyi"), "from . import sub\n").unwrap();
    fs::write(root.path().join("ns/sub.pyi"), "class Item: ...\n").unwrap();

    let output = pyo3_bindgen_engine::produce_stubs(options(&root, "ns.host")).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(
        output
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["ns/host.pyi", "ns/sub.pyi"]
    );
}

#[cfg(unix)]
#[test]
fn symlinked_parent_initializer_is_an_error() {
    use std::os::unix::fs::symlink;

    let root = bounded_consumer::OwnedTempDir::allocate("stub_symlink_parent").unwrap();
    fs::create_dir_all(root.path().join("pkg/sub")).unwrap();
    fs::write(root.path().join("pkg/sub.pyi"), "class Item: ...\n").unwrap();
    fs::write(root.path().join("outside.pyi"), "class Base: ...\n").unwrap();
    symlink(
        root.path().join("outside.pyi"),
        root.path().join("pkg/__init__.pyi"),
    )
    .unwrap();
    fs::write(root.path().join("host.pyi"), "import pkg.sub\n").unwrap();

    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root, "host")),
        Err(StubFailure::Symlink(path)) if path == "pkg/__init__.pyi"
    ));
}

#[test]
fn duplicate_parent_initializers_are_ambiguous() {
    let first = bounded_consumer::OwnedTempDir::allocate("stub_duplicate_parent_first").unwrap();
    let second = bounded_consumer::OwnedTempDir::allocate("stub_duplicate_parent_second").unwrap();
    fs::create_dir_all(first.path().join("pkg/sub")).unwrap();
    fs::create_dir_all(second.path().join("pkg")).unwrap();
    fs::write(first.path().join("pkg/sub.pyi"), "class Item: ...\n").unwrap();
    fs::write(first.path().join("pkg/__init__.pyi"), "class Base: ...\n").unwrap();
    fs::write(second.path().join("pkg/__init__.pyi"), "class Other: ...\n").unwrap();
    fs::write(first.path().join("host.pyi"), "import pkg.sub\n").unwrap();

    let options = options(&first, "host").with_source_root(second.path());
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options),
        Err(StubFailure::DuplicateModule(module)) if module == "pkg"
    ));
}

#[test]
fn non_ascii_imported_module_names_are_diagnosed_instead_of_dropped() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_non_ascii_import").unwrap();
    fs::create_dir_all(root.path().join("pkg")).unwrap();
    fs::write(root.path().join("café.pyi"), "class Thing: ...\n").unwrap();
    fs::write(root.path().join("pkg/__init__.pyi"), "class Base: ...\n").unwrap();
    fs::write(root.path().join("pkg/modé.pyi"), "class Item: ...\n").unwrap();
    // Both aliases are ASCII, so lowering accepts the bindings; only acquisition sees
    // the PEP 3131 module names outside the producer's identifier subset.
    fs::write(
        root.path().join("host.pyi"),
        "import café as cafe\nfrom pkg import modé as mode\ndef value() -> int: ...\n",
    )
    .unwrap();

    let strict = pyo3_bindgen_engine::produce_stubs(options(&root, "host"))
        .map(|output| (output.complete(), output.diagnostics().len()));
    assert!(
        matches!(strict, Err(StubFailure::Incomplete(2))),
        "{strict:?}"
    );
    let partial =
        pyo3_bindgen_engine::produce_stubs(options(&root, "host").allow_partial(true)).unwrap();
    assert!(!partial.complete());
    let diagnostics = partial
        .diagnostics()
        .iter()
        .map(|diagnostic| (diagnostic.code(), diagnostic.path(), diagnostic.message()))
        .collect::<Vec<_>>();
    assert_eq!(
        diagnostics,
        [
            (
                "unsupported_import_name",
                Some("host.pyi"),
                "imported module 'café' is outside the supported ASCII identifier subset and was not acquired"
            ),
            (
                "unsupported_import_name",
                Some("host.pyi"),
                "imported module 'pkg.modé' is outside the supported ASCII identifier subset and was not acquired"
            ),
        ]
    );
    assert_eq!(
        partial
            .sources()
            .iter()
            .map(pyo3_bindgen_engine::StubSource::path)
            .collect::<Vec<_>>(),
        ["host.pyi", "pkg/__init__.pyi"]
    );
}

#[test]
fn requests_without_roots_or_names_or_with_invalid_names_are_rejected() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_request_checks").unwrap();
    fs::write(root.path().join("host.pyi"), "def value() -> int: ...\n").unwrap();
    let profile = || StubTargetProfile::try_new(3, 12, "linux").unwrap();

    let no_roots = StubOptions::new(profile()).with_module_name("host");
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(no_roots),
        Err(StubFailure::MissingSourceRoots)
    ));
    let no_names = StubOptions::new(profile()).with_source_root(root.path());
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(no_names),
        Err(StubFailure::MissingModuleNames)
    ));
    for name in ["café", "host.", "1host", "", ".host", "host..x", "a.1b"] {
        assert!(
            matches!(
                pyo3_bindgen_engine::produce_stubs(options(&root, name)),
                Err(StubFailure::InvalidModuleName(rejected)) if rejected == name
            ),
            "{name}"
        );
    }
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root, "host").with_module_name("host")),
        Err(StubFailure::DuplicateModule(module)) if module == "host"
    ));
}

#[test]
fn sources_exactly_at_the_byte_limits_are_accepted() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_byte_boundaries").unwrap();
    let host = "import other\ndef value() -> int: ...\n";
    let other = "def other() -> int: ...\n";
    fs::write(root.path().join("host.pyi"), host).unwrap();
    fs::write(root.path().join("other.pyi"), other).unwrap();
    let limited = |file: usize, total: usize| {
        pyo3_bindgen_engine::produce_stubs(
            options(&root, "host").with_limits(
                pyo3_bindgen_engine::StubLimits::default()
                    .with_max_file_bytes(file)
                    .with_max_total_bytes(total),
            ),
        )
    };
    let total = host.len() + other.len();

    let output = limited(host.len(), total).unwrap();
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert!(matches!(
        limited(host.len() - 1, total),
        Err(StubFailure::Limit(message)) if message == format!("'host.pyi' exceeds {} bytes", host.len() - 1)
    ));
    assert!(matches!(
        limited(host.len(), total - 1),
        Err(StubFailure::Limit(message)) if message == format!("combined .pyi sources exceed {} bytes", total - 1)
    ));
}

#[test]
fn class_import_bindings_use_local_names_for_overload_collisions() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_class_import_bindings").unwrap();
    fs::create_dir(root.path().join("pkg")).unwrap();
    fs::write(root.path().join("pkg/__init__.pyi"), "class Item: ...\n").unwrap();
    fs::write(root.path().join("pkg/sub.pyi"), "class Item: ...\n").unwrap();
    let cases = [
        ("import pkg.sub", "pkg", true),
        ("import pkg.sub", "sub", false),
        ("import pkg.sub as Local", "Local", true),
        ("from pkg import Item as Local", "Local", true),
        ("from pkg import Item", "Item", true),
        ("from pkg import Item", "pkg", false),
        ("from .pkg import Item", "Item", true),
    ];
    for (import, name, collides) in cases {
        fs::write(root.path().join("host.pyi"), format!("from typing import overload\nclass Host:\n    {import}\n    @overload\n    def {name}(self, value: int) -> int: ...\n    @overload\n    def {name}(self, value: str) -> str: ...\n")).unwrap();
        let output =
            pyo3_bindgen_engine::produce_stubs(options(&root, "host").allow_partial(true)).unwrap();
        assert_eq!(
            output
                .diagnostics()
                .iter()
                .filter(|diagnostic| diagnostic.code() == "overload_noncallable_collision")
                .count(),
            usize::from(collides),
            "{import}, {name}: {:?}",
            output.diagnostics()
        );
        assert_eq!(
            output.overloads().len(),
            usize::from(!collides),
            "{import}, {name}"
        );
        if !collides {
            assert_eq!(output.overloads()[0].path(), format!("host.Host.{name}"));
        }
    }
}

#[test]
fn import_annotations_preserve_relative_dotted_and_special_module_origins() {
    let root = bounded_consumer::OwnedTempDir::allocate("stub_import_origins").unwrap();
    fs::create_dir(root.path().join("pkg")).unwrap();
    fs::write(root.path().join("pkg/__init__.pyi"), "class Item: ...\n").unwrap();
    fs::write(root.path().join("pkg/sub.pyi"), "class Item: ...\n").unwrap();
    let cases = [
        ("from .sub import Item", "Item", "pkg.sub.Item"),
        ("import pkg.sub", "pkg.sub.Item", "pkg.sub.Item"),
        ("import pkg.sub\ntype pkg = int", "pkg", "int"),
        (
            "from collections import Counter as Count",
            "Count",
            "Counter",
        ),
        ("from typing import Any as Any", "Any", "Any"),
        (
            "from typing import Any.Inner as Dynamic",
            "Dynamic",
            "Dynamic",
        ),
    ];
    for (import, annotation, expected) in cases {
        fs::write(
            root.path().join("pkg/host.pyi"),
            format!("{import}\ndef accept(value: {annotation}) -> {annotation}: ...\n"),
        )
        .unwrap();
        let output =
            pyo3_bindgen_engine::produce_stubs(options(&root, "pkg.host").allow_partial(true))
                .unwrap();
        if import.contains("type pkg") {
            assert!(
                output.diagnostics().iter().any(|diagnostic| {
                    diagnostic.code() == "ambiguous_alias"
                        && diagnostic.message().contains("neither binding was applied")
                }),
                "{import}: {:?}",
                output.diagnostics()
            );
        }
        let host = output
            .schema()
            .modules
            .iter()
            .find(|module| module.name == "pkg.host")
            .unwrap();
        assert_eq!(
            host.functions[0].params[0].annotation,
            expected,
            "{import}: {:?}",
            output.diagnostics()
        );
        assert_eq!(host.functions[0].return_type, expected, "{import}");
    }
}
