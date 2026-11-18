//! Cross-family runtime consumer regression covering nested async methods, awaited Literal and
//! dynamic results, enum conversions, call-builder collisions, and selected portable replay.

use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::capture::CaptureOptions;
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
    SchemaIr,
};
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

const OWNER_MODULE: &str = "mixed_family_owner";
const RUNTIME_MODULE: &str = "mixed_family_runtime";
const ROOTS: [&str; 9] = [
    "mixed_family_runtime.fetch",
    "mixed_family_runtime.fetch_task",
    "mixed_family_runtime.echo_set",
    "mixed_family_runtime.echo_map",
    "mixed_family_runtime.adjust",
    "mixed_family_runtime.adjust_builder",
    "mixed_family_runtime.Outer.Inner",
    "mixed_family_runtime.Outer.Inner.finish",
    "mixed_family_runtime.literal_only",
];

const OWNER: &str = "
import enum as _enum

class Mode(_enum.IntFlag):
    READ = 1
    READ_ALIAS = 1
    WRITE = 2
    BOTH = 3

class Signed(_enum.Enum):
    LOW = -2
    ZERO = 0
    @classmethod
    def _missing_(cls, value):
        if type(value) is int:
            item = object.__new__(cls)
            item._name_ = None
            item._value_ = value
            return item
";

const RUNTIME: &str = r#"
from typing import Dict, Literal, Set
from mixed_family_owner import Mode as PublicMode
from mixed_family_owner import Signed as PublicSigned

def echo_set(values: Set[PublicMode]) -> Set[PublicMode]:
    return values

def echo_map(values: Dict[PublicMode, PublicSigned]) -> Dict[PublicMode, PublicSigned]:
    return values

def adjust(level: int = 2) -> int:
    return level * 3

# Reserve the ordinary Rust name used by adjust's generated call builder.
def adjust_builder() -> int:
    return 91

async def fetch() -> None:
    return None

# This plan occurs only in an awaited result, so synchronous lowering cannot register it first.
async def literal_only() -> Literal["ready", "waiting"]:
    return "ready"

async def dynamic() -> object:
    return 7

# Reserve the preferred async adapter helper name.
def fetch_task() -> int:
    return 17

class Outer:
    class Inner:
        def __init__(self, value: int):
            self._value = value

        @property
        def value(self) -> int:
            return self._value

        @value.setter
        def value(self, value: int):
            self._value = value

        def add(self, amount: int = 1) -> int:
            self._value += amount
            return self._value

        async def finish(self, mode: PublicMode) -> PublicMode:
            return mode
"#;

fn config() -> Config {
    Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn options(enabled: bool) -> GenerationOptions {
    GenerationOptions::new()
        .with_explicit_none(enabled)
        .with_literal_unions(enabled)
        .with_async_adapters(enabled)
        .with_flag_enum_values(enabled)
        .with_open_enum_values(enabled)
        .with_enum_alias_identity(enabled)
        .with_nested_classes(enabled)
        .with_call_builders(enabled)
}

fn clear_python_modules() {
    use pyo3::types::PyAnyMethods as _;

    pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
        let modules = py.import("sys")?.getattr("modules")?;
        for name in [OWNER_MODULE, RUNTIME_MODULE] {
            modules.call_method1("pop", (name, py.None()))?;
        }
        Ok(())
    })
    .expect("clear cached live fixture modules");
}

fn public_function_names(source: &str) -> BTreeSet<String> {
    fn visit(items: &[syn::Item], output: &mut BTreeSet<String>) {
        for item in items {
            match item {
                syn::Item::Fn(function) => {
                    if matches!(function.vis, syn::Visibility::Public(_)) {
                        output.insert(function.sig.ident.to_string());
                    }
                }
                syn::Item::Mod(module) => {
                    if let Some((_, nested)) = &module.content {
                        visit(nested, output);
                    }
                }
                syn::Item::Impl(implementation) => {
                    for item in &implementation.items {
                        if let syn::ImplItem::Fn(function) = item {
                            if matches!(function.vis, syn::Visibility::Public(_)) {
                                output.insert(function.sig.ident.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let parsed = syn::parse_file(source).expect("generated source parses");
    let mut names = BTreeSet::new();
    visit(&parsed.items, &mut names);
    names
}

fn fetch_task_helper(source: &str) -> String {
    let prefix = "fetch_task";
    let candidates = public_function_names(source)
        .into_iter()
        .filter(|name| name.starts_with(prefix))
        .filter(|name| name != prefix)
        .filter(|name| !name.ends_with("_builder"))
        .collect::<Vec<_>>();
    assert_eq!(
        candidates.len(),
        1,
        "unexpected helper names: {candidates:?}"
    );
    candidates[0].clone()
}

fn register_live(codegen: Codegen) -> Codegen {
    codegen
        .module_from_str(OWNER, OWNER_MODULE)
        .expect("register enum owner fixture")
        .module_from_str(RUNTIME, RUNTIME_MODULE)
        .expect("register runtime fixture")
}

fn selected_artifact(schema: Option<SchemaIr>, metadata: Option<ExternalIrMetadata>) -> String {
    let mut codegen = Codegen::new(config()).with_generation_options(options(true));
    if let Some(metadata) = metadata {
        codegen = codegen
            .with_external_ir_metadata(metadata)
            .expect("attach family metadata before external IR registration");
    }
    codegen = codegen
        .with_selection(SelectionOptions::new(ROOTS))
        .expect("configure selected roots");

    let selected = match schema {
        Some(schema) => codegen
            .modules_from_ir(schema)
            .expect("register captured schema for replay"),
        None => register_live(codegen),
    }
    .generate_artifact_with_selection()
    .expect("generate selected cross-family bindings");

    let rust = selected.generated().artifact.contents();
    for expected in [
        "pub fn echo_set",
        "pub fn echo_map",
        "pub struct Mode",
        "pub struct Signed",
        "pub fn adjust_builder",
        "pub fn adjust_builder1",
        "pub fn fetch_task",
        "pub mod __nested_classes",
        "pub struct InnerClass",
        "fn new",
        "fn value",
        "fn set_value",
        "fn add",
        "finish_task",
        "literal_only_task",
        "Pyo3BindgenLiteralUnion",
    ] {
        assert!(
            rust.contains(expected),
            "selected output missing {expected:?}:
{rust}"
        );
    }
    let names = public_function_names(rust);
    for name in [
        "adjust_builder",
        "adjust_builder1",
        "fetch_task",
        "echo_set",
        "echo_map",
    ] {
        assert!(
            names.contains(name),
            "selected output omitted exact public name {name}:\n{rust}"
        );
    }
    let helper = fetch_task_helper(rust);
    assert_ne!(
        helper, "fetch_task",
        "raw callable name must remain reserved"
    );
    assert!(
        rust.contains(&format!("pub fn {helper}")),
        "selected output omitted async helper {helper}:
{rust}"
    );
    for root in ROOTS {
        assert!(
            selected.manifest().roots().contains(&root.to_owned()),
            "selection omitted requested root {root}"
        );
    }
    selected.generated().artifact.contents().to_owned()
}

#[test]
fn combined_families_replay_and_run_with_selected_roots() {
    let _fixture = python_fixture::isolate();

    let baseline = register_live(Codegen::new(config()))
        .generate_artifact_with_report()
        .expect("generate default baseline");
    clear_python_modules();
    let disabled = register_live(Codegen::new(config()).with_generation_options(options(false)))
        .generate_artifact_with_report()
        .expect("generate explicitly disabled baseline");
    assert_eq!(
        baseline.artifact.bytes(),
        disabled.artifact.bytes(),
        "default and explicitly disabled options must emit identical bindings"
    );
    assert_eq!(
        baseline.report.operation_id, disabled.report.operation_id,
        "default and explicitly disabled options must have the same operation identity"
    );
    clear_python_modules();

    let live = selected_artifact(None, None);
    clear_python_modules();

    let capture = register_live(
        Codegen::new(config())
            .with_generation_options(options(true))
            .with_capture(CaptureOptions::default().with_allow_partial(true))
            .expect("enable family capture"),
    )
    .capture()
    .expect("capture combined enum, async, and nested metadata");
    assert!(
        capture.manifest().assessment().discovery().complete(),
        "combined family metadata discovery must be complete"
    );
    let metadata =
        ExternalIrMetadata::from_envelope_json(capture.schema(), capture.artifact().bytes())
            .expect("read combined portable metadata");
    for family in [
        MetadataFamily::Async,
        MetadataFamily::EnumValues,
        MetadataFamily::NestedClasses,
    ] {
        assert_eq!(
            metadata.status(family),
            MetadataStatus::Recognized,
            "captured {family:?} metadata must be recognized during replay"
        );
    }
    clear_python_modules();

    let replay = selected_artifact(Some(capture.schema().clone()), Some(metadata));
    for edition in ["2021", "2024"] {
        run_consumer(&live, edition, "live");
        run_consumer(&replay, edition, "portable replay");
    }
}

#[test]
fn combined_unselected_live_generated_consumer_runs() {
    let _fixture = python_fixture::isolate();
    let full = register_live(Codegen::new(config()).with_generation_options(options(true)))
        .generate_artifact_with_report()
        .expect("generate unselected combined artifact");
    let artifact = full.artifact.contents().to_owned();
    clear_python_modules();

    run_consumer(&artifact, "2021", "unselected full-live");
}

#[test]
fn nested_async_awaited_analysis_maps_to_companion_helper() {
    let _fixture = python_fixture::isolate();
    let full = register_live(Codegen::new(config()).with_generation_options(options(true)))
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("generate nested async analysis");
    let sidecar: Value = serde_json::from_slice(full.sidecar().bytes())
        .expect("parse async nested analysis sidecar");
    assert!(
        sidecar["positions"]
            .as_array()
            .expect("analysis sidecar positions should be an array")
            .iter()
            .any(|position| {
                position["identity"]["symbol"] == "mixed_family_runtime.Outer.Inner.finish"
                    && position["identity"]["position"]["kind"] == "awaited_return"
                    && position["mappings"]
                        .as_array()
                        .expect("analysis position mappings should be an array")
                        .iter()
                        .any(|mapping| {
                            mapping["rust_module"]
                                == "mixed_family_runtime::__nested_classes::Outer::Inner"
                                && mapping["locations"]
                                    .as_array()
                                    .expect("analysis mapping locations should be an array")
                                    .iter()
                                    .any(|location| {
                                        location["member"] == "finish_task"
                                            && location["scope"]["class"] == "InnerClass"
                                    })
                        })
            }),
        "nested awaited result analysis must locate the emitted companion helper: {sidecar}"
    );
    clear_python_modules();
}

fn run_consumer(artifact: &str, edition: &str, variant: &str) {
    let mut directory = bounded_consumer::OwnedTempDir::allocate("mixed_family")
        .expect("allocate bounded mixed-family consumer");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create consumer src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            r#"[package]
name = "mixed_family_consumer"
version = "0.0.0"
edition = "{edition}"
rust-version = "1.85"
publish = false
[workspace]
[dependencies]
pyo3 = {{ version = "=0.30.1", default-features = false, features = ["auto-initialize", "macros"] }}
"#
        ),
    )
    .expect("write pinned consumer manifest");
    fs::write(root.join("owner.py"), OWNER).expect("write owner fixture");
    fs::write(root.join("runtime.py"), RUNTIME).expect("write runtime fixture");
    fs::write(root.join("src/bindings.rs"), artifact).expect("write actual generated bindings");

    let fetch_helper = fetch_task_helper(artifact);
    let main_source = r#"
mod arbitrary_outer { include!("bindings.rs"); }
use pyo3::prelude::*;
use pyo3::types::PyAnyMethods as _;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;

macro_rules! progress {
    ($task:expr, $py:expr, $loop_:expr) => {{
        for _ in 0..8 {
            if ($task).is_done()? {
                break;
            }
            $loop_.call_method1("call_soon", ($py.eval(c"lambda: None", None, None)?,))?;
            $loop_.call_method0("_run_once")?;
        }
         assert!(($task).is_done()?, "task did not complete within eight event-loop turns");
    }};
}

fn exercise_body(py: Python<'_>, loop_: &Bound<'_, PyAny>) -> PyResult<()> {
    use arbitrary_outer::mixed_family_owner::{Mode, Signed};
    use arbitrary_outer::mixed_family_runtime as bindings;
    use arbitrary_outer::mixed_family_runtime::__nested_classes::Outer::Inner::{
        InnerClass, InnerClassMethods,
    };

    let instance = InnerClass::new(py, 4)?;
    assert_eq!(instance.value(py)?, 4);
    instance.set_value(py, 6)?;
    assert_eq!(instance.add(py, 3)?, 9);

    let flags = HashSet::from([Mode::Read, Mode::Write]);
    assert_eq!(bindings::echo_set(py, &flags)?, flags);

    let values = HashMap::from([(Mode::Both, Signed::from_value(-17))]);
    assert_eq!(bindings::echo_map(py, &values)?, values);

    assert_eq!(bindings::adjust_builder1(py)?.with_level(5)?.call()?, 15);
    assert_eq!(bindings::adjust_builder(py)?, 91);

    let none_task = bindings::__FETCH_TASK_HELPER__(py, loop_)?;
    assert_eq!(none_task.result()?, None);
    progress!(&none_task, py, loop_);
    assert_eq!(none_task.result()?, Some(()));
    assert_eq!(bindings::fetch_task(py)?, 17);

    let enum_task = instance.finish_task(py, loop_, &Mode::Read)?;
    assert_eq!(enum_task.result()?, None);
    progress!(&enum_task, py, loop_);
    assert_eq!(enum_task.result()?, Some(Mode::Read));

    let literal_task = bindings::literal_only_task(py, loop_)?;
    progress!(&literal_task, py, loop_);
    assert!(matches!(
        literal_task.result()?,
        Some(bindings::Pyo3BindgenLiteralUnion::Literal0)
    ));

    __DYNAMIC_TASK__

    println!("PASS: combined nested, async, flag, open-integer, and builder bindings");
    Ok(())
}



#[pyfunction]
fn exercise(py: Python<'_>, loop_: Bound<'_, PyAny>) -> PyResult<()> {
    let result = exercise_body(py, &loop_);
    let module = py.import("mixed_family_runtime")?;
    let record_result = module.setattr(
        "_consumer_error",
        result.as_ref().err().map(|error| error.to_string()),
    );
    let stop_result = loop_.call_method0("stop");
    record_result?;
    stop_result?;
    Ok(())
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        let sys_modules = py.import("sys")?.getattr("modules")?;

        let owner_source = CString::new(include_str!("../owner.py")).expect("owner source CString");
        let owner = pyo3::types::PyModule::from_code(
            py,
            owner_source.as_c_str(),
            pyo3::ffi::c_str!("mixed_family_owner.py"),
            pyo3::ffi::c_str!("mixed_family_owner"),
        )?;
        sys_modules.set_item("mixed_family_owner", &owner)?;

        let runtime_source =
            CString::new(include_str!("../runtime.py")).expect("runtime source CString");
        let runtime = pyo3::types::PyModule::from_code(
            py,
            runtime_source.as_c_str(),
            pyo3::ffi::c_str!("mixed_family_runtime.py"),
            pyo3::ffi::c_str!("mixed_family_runtime"),
        )?;
        sys_modules.set_item("mixed_family_runtime", &runtime)?;
        runtime.setattr("_consumer_error", py.None())?;

        let callback = wrap_pyfunction!(exercise, &runtime)?;
        let asyncio = py.import("asyncio")?;
        let loop_ = asyncio.call_method0("new_event_loop")?;
        asyncio.call_method1("set_event_loop", (&loop_,))?;
        loop_.call_method1("call_soon", (&callback, &loop_))?;
        loop_.call_method0("run_forever")?;
        loop_.call_method0("close")?;

        let error = runtime.getattr("_consumer_error")?;
        if !error.is_none() {
            return Err(pyo3::exceptions::PyRuntimeError::new_err(
                error.extract::<String>()?,
            ));
        }
        Ok(())
    })
}
"#
    .replace("__FETCH_TASK_HELPER__", &fetch_helper)
    .replace(
        "__DYNAMIC_TASK__",
        if variant == "unselected full-live" {
            r#"
    let dynamic_task = bindings::dynamic_task(py, loop_)?;
    progress!(&dynamic_task, py, loop_);
    assert_eq!(
        dynamic_task
            .result()?
            .expect("dynamic result present")
            .extract::<i64>()?,
        7
    );
"#
        } else {
            ""
        },
    );
    fs::write(root.join("src/main.rs"), main_source).expect("write bounded cross-family consumer");

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded consumer failed: {error}"));
    assert!(
        output.status.success(),
        "{variant} edition {edition} consumer failed
stdout:
{}
stderr:
{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output
            .stdout
            .contains("PASS: combined nested, async, flag, open-integer, and builder bindings"),
        "{variant} edition {edition} exited without runtime proof:
{}
{}",
        output.stdout,
        output.stderr
    );
}
