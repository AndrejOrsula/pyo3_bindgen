#![allow(clippy::unwrap_used)]
#![cfg(feature = "stubs")]

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use pyo3_bindgen_engine::{StubFailure, StubLimits, StubOptions, StubTargetProfile};
use serde_json::Value;
use std::io::ErrorKind;
use std::{env, process};

static TEMP_ID: AtomicUsize = AtomicUsize::new(0);

struct OwnedTempDir(PathBuf);

impl OwnedTempDir {
    fn new() -> Self {
        for _ in 0..1000 {
            let id = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                env::temp_dir().join(format!("pyo3-bindgen-stub-metadata-{}-{id}", process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create test directory: {error}"),
            }
        }
        panic!("could not allocate a unique test directory")
    }
}

impl Drop for OwnedTempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove test directory");
    }
}

fn options(root: &OwnedTempDir, module: &str, allow_partial: bool) -> StubOptions {
    StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").unwrap())
        .with_source_root(&root.0)
        .with_module_name(module)
        .allow_partial(allow_partial)
}

fn overload(name: &str, signatures: usize) -> String {
    let mut source = String::new();
    for index in 0..signatures {
        let annotation = if index % 2 == 0 { "int" } else { "str" };
        writeln!(
            source,
            "@overload\ndef {name}(value: {annotation}) -> {annotation}: ..."
        )
        .unwrap();
    }
    source
}

fn produce(root: &OwnedTempDir, module: &str, partial: bool) -> pyo3_bindgen_engine::StubOutput {
    pyo3_bindgen_engine::produce_stubs(options(root, module, partial)).unwrap()
}

fn assert_replayable(output: &pyo3_bindgen_engine::StubOutput) -> Value {
    let json = output.to_json().unwrap();
    let wire: Value = serde_json::from_str(&json).unwrap();
    let extension = serde_json::to_vec(&wire["extensions"]["pyo3_bindgen.stub"]).unwrap();
    pyo3_bindgen_engine::read_stub_manifest(&extension, output.schema())
        .expect("producer output must satisfy the reader");
    wire
}

#[test]
fn signature_and_group_boundaries_replay_and_overflow_is_diagnosed() {
    let root = OwnedTempDir::new();
    let source = format!(
        "from typing import overload\n{}",
        overload("too_many_signatures", 65)
    );
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "too many overload signatures should make metadata incomplete"
    );
    assert_eq!(output.overloads(), []);
    assert_replayable(&output);

    let root = OwnedTempDir::new();
    let mut source = "from typing import overload\n".to_owned();
    for index in 0..1_023 {
        source.push_str(&overload(&format!("f{index:04}"), 2));
    }
    source.push_str(&overload("maximum", 64));
    fs::write(root.0.join("limits.pyi"), source).unwrap();

    let output = produce(&root, "limits", true);
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(output.overloads().len(), 1_024);
    assert_replayable(&output);

    let root = OwnedTempDir::new();
    let mut source = "from typing import overload\n".to_owned();
    for index in 0..1_025 {
        source.push_str(&overload(&format!("f{index:04}"), 2));
    }
    fs::write(root.0.join("limits.pyi"), source).unwrap();

    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "the aggregate overload count should be capped at the configured limit"
    );
    assert_eq!(output.overloads().len(), 1_024);
    assert!(
        output
            .diagnostics()
            .iter()
            .any(|item| item.code() == "overload_limit")
    );
    assert_replayable(&output);
    assert!(matches!(
        pyo3_bindgen_engine::produce_stubs(options(&root, "limits", false)),
        Err(StubFailure::Incomplete(_))
    ));
}

#[test]
fn aggregate_signature_limit_is_shared_across_imported_modules() {
    let root = OwnedTempDir::new();
    let package = root.0.join("pkg");
    fs::create_dir(&package).unwrap();
    fs::write(
        package.join("__init__.pyi"),
        "from typing import overload\nfrom . import a, b\n",
    )
    .unwrap();
    for module in ["a", "b"] {
        let mut source = "from typing import overload\n".to_owned();
        for index in 0..32 {
            source.push_str(&overload(&format!("f{index:02}"), 64));
        }
        fs::write(package.join(format!("{module}.pyi")), source).unwrap();
    }

    let output = produce(&root, "pkg", false);
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_eq!(output.overloads().len(), 64);
    assert_eq!(
        output
            .overloads()
            .iter()
            .map(|group| group.signatures().len())
            .sum::<usize>(),
        4_096
    );
    assert_replayable(&output);

    let root = OwnedTempDir::new();
    let mut source = "from typing import overload\n".to_owned();
    for index in 0..65 {
        source.push_str(&overload(&format!("f{index:02}"), 64));
    }
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "aggregate signatures beyond the limit should make metadata incomplete"
    );
    assert_eq!(
        output
            .overloads()
            .iter()
            .map(|group| group.signatures().len())
            .sum::<usize>(),
        4_096
    );
    assert_eq!(output.overloads().len(), 64);
    assert_replayable(&output);
}

#[test]
fn parameter_name_and_annotation_limits_count_utf8_bytes() {
    let root = OwnedTempDir::new();
    let max_name = "é".repeat(128);
    let max_annotation = "T".repeat(4_096);
    let source = format!(
        "from typing import overload\n@overload\ndef maximum_name({max_name}: {max_annotation}) -> int: ...\n@overload\ndef maximum_name({max_name}: int) -> int: ...\n"
    );
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(output.complete(), "{:?}", output.diagnostics());
    assert_replayable(&output);

    let root = OwnedTempDir::new();
    let long_name = "n".repeat(257);
    let source = format!(
        "from typing import overload\n@overload\ndef name({long_name}: int) -> int: ...\n@overload\ndef name({long_name}: str) -> str: ...\n"
    );
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "an overlong parameter name should make overload metadata incomplete"
    );
    assert_eq!(output.overloads(), []);
    assert_replayable(&output);

    let root = OwnedTempDir::new();
    let annotation = "T".repeat(4_097);
    let source = format!(
        "from typing import overload\n@overload\ndef annotation(value: {annotation}) -> int: ...\n@overload\ndef annotation(value: int) -> int: ...\n"
    );
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "an overlong annotation should make overload metadata incomplete"
    );
    assert_eq!(output.overloads(), []);
    assert_replayable(&output);
}

#[test]
fn parameter_count_over_limit_is_omitted_before_metadata_is_complete() {
    let root = OwnedTempDir::new();
    let parameters = (0..257)
        .map(|index| format!("p{index}: int"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = format!(
        "from typing import overload\n@overload\ndef many({parameters}) -> int: ...\n@overload\ndef many({parameters}) -> int: ...\n"
    );
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = produce(&root, "limits", true);
    assert!(
        !output.complete(),
        "too many parameters should make overload metadata incomplete"
    );
    assert_eq!(output.overloads(), []);
    assert_replayable(&output);
}

#[test]
fn raised_programmatic_source_limit_is_accepted_but_wire_serialization_is_bounded() {
    let root = OwnedTempDir::new();
    let source_limit = 8 * 1024 * 1024;
    let source = format!("#{}\ndef value() -> int: ...\n", "x".repeat(source_limit));
    fs::write(root.0.join("limits.pyi"), source).unwrap();
    let output = pyo3_bindgen_engine::produce_stubs(
        StubOptions::new(StubTargetProfile::try_new(3, 12, "linux").unwrap())
            .with_source_root(&root.0)
            .with_module_name("limits")
            .with_limits(
                StubLimits::default()
                    .with_max_file_bytes(source_limit + 128)
                    .with_max_total_bytes(source_limit + 128),
            ),
    )
    .unwrap();
    assert!(output.complete());
    assert!(matches!(output.to_json(), Err(StubFailure::Limit(_))));
}

#[test]
fn overlong_callable_path_is_omitted_with_replayable_bounded_diagnostic() {
    let root = OwnedTempDir::new();
    let segments = (0..18)
        .map(|index| format!("m{index:03}{}", "a".repeat(190)))
        .collect::<Vec<_>>();
    let module = segments.join(".");
    let mut directory = root.0.clone();
    for segment in &segments {
        directory.push(segment);
        fs::create_dir(&directory).unwrap();
    }
    let method = "f".repeat(700);
    let near_limit_method = "g".repeat(4_090 - module.len() - 3);
    let source = format!(
        "from typing import overload\nclass C:\n    @overload\n    def {method}(self, value: int) -> int: ...\n    @overload\n    def {method}(self, value: str) -> str: ...\n    @overload\n    def {near_limit_method}(self, value: int, value: str) -> int: ...\n    @overload\n    def {near_limit_method}(self, value: int, value: str) -> str: ...\n"
    );
    fs::write(directory.join("__init__.pyi"), source).unwrap();

    let output = produce(&root, &module, true);
    assert!(
        !output.complete(),
        "an overlong callable path should make overload metadata incomplete"
    );
    assert_eq!(output.overloads(), []);
    let diagnostic = output
        .diagnostics()
        .iter()
        .find(|item| item.code() == "overload_limit")
        .expect("overlong callable path is diagnosed");
    assert!(diagnostic.message().len() <= 4_096);
    assert!(
        output
            .diagnostics()
            .iter()
            .filter(|item| item.code() == "overload_limit")
            .all(|item| item.message().len() <= 4_096)
    );
    assert_replayable(&output);
}
