#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::capture::CaptureOptions;
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{Codegen, Config, ExternalIrMetadata, GenerationOptions};
use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

const BASE: &str = "
from __future__ import annotations
class TokenA: pass
class_seen = []
class Base:
    async def fetch(self) -> TokenA: return TokenA()
    @staticmethod
    async def static_fetch() -> TokenA: return TokenA()
    @classmethod
    async def class_fetch(cls) -> TokenA:
        class_seen.append(cls.__name__)
        return TokenA()
";
const DERIVED: &str = "
from __future__ import annotations
from async_alias_base_7e21 import Base
class TokenA: pass
class Derived(Base): pass
";
const BASE_NAME: &str = "async_alias_base_7e21";
const DERIVED_NAME: &str = "async_alias_derived_7e21";

fn config() -> Config {
    Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn task_implementation(source: &str) -> (Vec<String>, String) {
    use quote::ToTokens as _;

    fn find(items: &[syn::Item], modules: &mut Vec<String>) -> Option<(Vec<String>, String)> {
        for item in items {
            match item {
                syn::Item::Mod(module) => {
                    modules.push(module.ident.to_string());
                    let found = module
                        .content
                        .as_ref()
                        .and_then(|(_, items)| find(items, modules));
                    modules.pop();
                    if found.is_some() {
                        return found;
                    }
                }
                syn::Item::Impl(implementation) => {
                    let is_derived = match implementation.self_ty.as_ref() {
                        syn::Type::Path(ty) => ty
                            .path
                            .segments
                            .last()
                            .is_some_and(|segment| segment.ident == "Derived"),
                        _ => false,
                    };
                    if is_derived {
                        if let Some(function) =
                            implementation.items.iter().find_map(|item| match item {
                                syn::ImplItem::Fn(function)
                                    if function.sig.ident == "fetch_task" =>
                                {
                                    Some(function)
                                }
                                _ => None,
                            })
                        {
                            let signature = function
                                .sig
                                .to_token_stream()
                                .to_string()
                                .chars()
                                .filter(|character| !character.is_whitespace())
                                .collect();
                            return Some((modules.clone(), signature));
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }

    let file = syn::parse_file(source).expect("generated bindings parse as Rust");
    find(&file.items, &mut Vec::new()).expect("Derived fetch_task implementation is emitted")
}

fn assert_declaring_module_type(source: &str) {
    let (module, signature) = task_implementation(source);
    match module.last().map(String::as_str) {
        Some(BASE_NAME) => assert!(
            signature.contains("Task<'py,TokenA>"),
            "Base-scoped inherited forwarder must resolve TokenA locally: {signature}"
        ),
        Some(DERIVED_NAME) => assert!(
            signature.contains("super::async_alias_base_7e21::TokenA"),
            "Derived-scoped helper must resolve TokenA from Base: {signature}"
        ),
        _ => panic!("unexpected module for Derived fetch_task: {module:?}"),
    }
    assert!(
        !signature.contains("async_alias_derived_7e21::TokenA"),
        "Derived shadow alias captured the base annotation: {signature}"
    );
}

fn assert_replay_task_type(source: &str) {
    let (module, signature) = task_implementation(source);
    assert_eq!(
        module.last().map(String::as_str),
        Some(BASE_NAME),
        "replayed inherited adapter must remain in Base's lexical module"
    );
    assert!(signature.contains("Task<'py,TokenA>"), "{signature}");
    assert!(
        !signature.contains("async_alias_derived_7e21"),
        "{signature}"
    );
}

fn live_source(selected: bool) -> String {
    let mut codegen = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true));
    if selected {
        codegen = codegen
            .with_selection(SelectionOptions::new([
                "async_alias_derived_7e21.Derived.fetch",
                "async_alias_derived_7e21.Derived.static_fetch",
                "async_alias_derived_7e21.Derived.class_fetch",
            ]))
            .expect("select inherited method");
    }
    codegen
        .module_from_str(BASE, BASE_NAME)
        .expect("register base module")
        .module_from_str(DERIVED, DERIVED_NAME)
        .expect("register derived module")
        .generate_artifact_with_report()
        .expect("generate inherited async helper")
        .artifact
        .contents()
        .to_owned()
}

fn captured_replay_source() -> String {
    let captured = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable partial capture")
        .module_from_str(BASE, BASE_NAME)
        .expect("register base module")
        .module_from_str(DERIVED, DERIVED_NAME)
        .expect("register derived module")
        .capture()
        .expect("capture live modules");
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes())
        .expect("captured async artifact is a JSON envelope");
    let records = envelope["extensions"]["pyo3_bindgen.async"]["callables"]
        .as_array()
        .expect("async metadata records");
    assert_eq!(records.len(), 5, "one record per emitted callable site");
    let paths = records
        .iter()
        .map(|record| {
            record["path"]
                .as_str()
                .expect("captured async callable has a string path")
                .to_owned()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        paths,
        BTreeSet::from([
            format!("{BASE_NAME}.Base.class_fetch"),
            format!("{BASE_NAME}.Base.fetch"),
            format!("{BASE_NAME}.Base.static_fetch"),
            format!("{DERIVED_NAME}.Derived.class_fetch"),
            format!("{DERIVED_NAME}.Derived.static_fetch"),
        ])
    );
    assert!(
        records
            .iter()
            .all(|record| record["awaited_return"] == format!("{BASE_NAME}.TokenA"))
    );

    let metadata = ExternalIrMetadata::from_extensions_json(
        captured.schema(),
        &serde_json::to_vec(&envelope["extensions"])
            .expect("captured async extensions serialize as JSON"),
    )
    .expect("validate captured async metadata");
    let replay = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_external_ir_metadata(metadata)
        .expect("fresh codegen accepts captured async metadata before source registration")
        .modules_from_ir(captured.schema().clone())
        .expect("captured external IR schema registers")
        .generate()
        .expect("captured external IR generates Rust bindings")
        .to_string();
    assert!(
        replay.contains("static_fetch_task"),
        "external replay must emit the inherited static adapter"
    );
    assert!(
        replay.contains("class_fetch_task"),
        "external replay must emit the inherited class adapter"
    );
    replay
}

fn live_analysis_sidecar() -> Value {
    let analyzed = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .module_from_str(BASE, BASE_NAME)
        .expect("register base module")
        .module_from_str(DERIVED, DERIVED_NAME)
        .expect("register derived module")
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("generate async analysis");
    serde_json::from_slice(analyzed.sidecar().bytes()).expect("parse async analysis sidecar")
}

#[test]
fn inherited_async_alias_uses_declaring_module_scope_selected_and_unselected() {
    let _fixture = python_fixture::isolate();
    for selected in [false, true] {
        let source = live_source(selected);
        assert_declaring_module_type(&source);
    }
    let sidecar = live_analysis_sidecar();
    let derived = sidecar["positions"]
        .as_array()
        .expect("analysis positions")
        .iter()
        .filter(|position| position["identity"]["position"]["kind"] == "awaited_return")
        .flat_map(|position| position["mappings"].as_array().expect("awaited mappings"))
        .find(|mapping| mapping["bound_symbol"] == format!("{DERIVED_NAME}.Derived.fetch"))
        .expect("Derived helper mapping");
    assert_eq!(
        derived["rust_module"], DERIVED_NAME,
        "analysis must map the inherited helper into the derived module"
    );
    assert_eq!(
        derived["locations"][0]["member"], "fetch_task",
        "analysis must locate the generated task helper"
    );
}

#[test]
fn inherited_async_capture_and_external_ir_replay_keep_declaring_scope() {
    let _fixture = python_fixture::isolate();
    let replay = captured_replay_source();
    assert_replay_task_type(&replay);
}

#[test]
fn inherited_async_declaring_type_runs_selected_unselected_and_replay_consumers() {
    let _fixture = python_fixture::isolate();
    let unselected = live_source(false);
    let selected = live_source(true);
    let replay = captured_replay_source();
    assert_declaring_module_type(&unselected);
    assert_declaring_module_type(&selected);
    assert_replay_task_type(&replay);
    assert_runtime_consumer(&[
        ("live_unselected", &unselected),
        ("live_selected", &selected),
        ("external_replay", &replay),
    ]);
}

fn assert_runtime_consumer(generated_sources: &[(&str, &str)]) {
    use std::fmt::Write as _;

    let mut generated = String::new();
    for (namespace, source) in generated_sources {
        writeln!(
            generated,
            "pub mod {namespace} {{ pub mod arbitrary_outer {{\n{source}\n}} }}"
        )
        .expect("writing generated modules into a String cannot fail");
    }
    let source = RUNTIME_CONSUMER_SOURCE.replace("/* GENERATED MODULES */", &generated);
    let mut directory = bounded_consumer::OwnedTempDir::allocate("async_declaring_scope")
        .expect("allocate bounded async declaring-scope consumer");
    let root = directory.path().to_path_buf();
    fs::create_dir(root.join("src")).expect("create consumer source directory");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"async_declaring_scope_consumer\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[dependencies]\npyo3 = { version = \"=0.30.1\", features = [\"auto-initialize\"] }\n",
    )
    .expect("write consumer manifest");
    fs::write(root.join("src/lib.rs"), source).expect("write generated consumer source");

    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["test", "--offline", "--quiet"])
        .current_dir(&root)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_BUILD_JOBS", "2")
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_TARGET_DIR", root.join("target"));
    let output = directory
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| panic!("bounded async declaring-scope consumer failed: {error}"));
    if !output.status.success() {
        directory.retain();
        panic!(
            "async declaring-scope consumer failed; retained {}\nstdout:\n{}\nstderr:\n{}",
            root.display(),
            output.stdout,
            output.stderr,
        );
    }
    assert!(
        output.stdout.contains("1 passed"),
        "runtime assertion did not execute:\n{}",
        output.stdout
    );
}

const RUNTIME_CONSUMER_SOURCE: &str = r##"
use pyo3::prelude::*;
use pyo3::types::PyAnyMethods as _;
use std::ffi::CString;

pub mod generated {
/* GENERATED MODULES */
}

const BASE_SOURCE: &str = r#"
from __future__ import annotations
class TokenA: pass
class_seen = []
class Base:
    async def fetch(self) -> TokenA: return TokenA()
    @staticmethod
    async def static_fetch() -> TokenA: return TokenA()
    @classmethod
    async def class_fetch(cls) -> TokenA:
        class_seen.append(cls.__name__)
        return TokenA()
"#;
const DERIVED_SOURCE: &str = r#"
from __future__ import annotations
from async_alias_base_7e21 import Base
class TokenA: pass
class Derived(Base): pass
"#;

fn install_python_modules(py: Python<'_>) -> PyResult<()> {
    let base_source = CString::new(BASE_SOURCE).expect("base source CString");
    let base = PyModule::from_code(
        py,
        base_source.as_c_str(),
        pyo3::ffi::c_str!("async_alias_base_7e21.py"),
        pyo3::ffi::c_str!("async_alias_base_7e21"),
    )?;
    py.import("sys")?.getattr("modules")?.set_item("async_alias_base_7e21", &base)?;

    let derived_source = CString::new(DERIVED_SOURCE).expect("derived source CString");
    let derived = PyModule::from_code(
        py,
        derived_source.as_c_str(),
        pyo3::ffi::c_str!("async_alias_derived_7e21.py"),
        pyo3::ffi::c_str!("async_alias_derived_7e21"),
    )?;
    py.import("sys")?.getattr("modules")?.set_item("async_alias_derived_7e21", &derived)?;
    Ok(())
}

macro_rules! inherited_async_probe {
    ($callback:ident, $runner:ident, $namespace:ident, $owner:path, $task_module:ident) => {
        #[pyfunction]
        fn $callback(
            py: Python<'_>,
            loop_: Bound<'_, PyAny>,
            state: Bound<'_, PyAny>,
        ) -> PyResult<()> {
            py.import("async_alias_base_7e21")?
                .getattr("class_seen")?
                .call_method0("clear")?;
            let python_derived = py
                .import("async_alias_derived_7e21")?
                .getattr("Derived")?
                .call0()?;
            let instance = <$owner>::from_py_any(python_derived)?;
            let task = instance.fetch_task(py, &loop_)?;
            let static_task = <$owner>::static_fetch_task(py, &loop_)?;
            let class_task = <$owner>::class_fetch_task(py, &loop_)?;
            state.setattr("task", task.as_task())?;
            state.setattr("static_task", static_task.as_task())?;
            state.setattr("class_task", class_task.as_task())?;
            loop_.call_method1("call_soon", (loop_.getattr("stop")?,))?;
            Ok(())
        }

        fn $runner(py: Python<'_>) -> PyResult<()> {
            use crate::generated::$namespace::arbitrary_outer::{
                async_alias_base_7e21 as base,
            };
            use crate::generated::$namespace::arbitrary_outer::$task_module as task_module;
            let state = PyModule::new(py, stringify!($runner))?;
            let callback = wrap_pyfunction!($callback, &state)?;
            let asyncio = py.import("asyncio")?;
            let loop_ = asyncio.call_method0("new_event_loop")?;
            asyncio.call_method1("set_event_loop", (&loop_,))?;
            loop_.call_method1("call_soon", (&callback, &loop_, &state))?;
            loop_.call_method0("run_forever")?;

            let raw_task = state.getattr("task")?;
            let completed: task_module::__pyo3_bindgen_async::Task<'_, base::TokenA> =
                task_module::__pyo3_bindgen_async::Task::from_task(
                    raw_task,
                    |_, value| base::TokenA::from_py_any(value),
                );
            let result = completed.result()?.expect("coroutine completed");
            let static_completed: task_module::__pyo3_bindgen_async::Task<'_, base::TokenA> =
                task_module::__pyo3_bindgen_async::Task::from_task(
                    state.getattr("static_task")?,
                    |_, value| base::TokenA::from_py_any(value),
                );
            let static_result = static_completed.result()?.expect("static coroutine completed");
            let class_completed: task_module::__pyo3_bindgen_async::Task<'_, base::TokenA> =
                task_module::__pyo3_bindgen_async::Task::from_task(
                    state.getattr("class_task")?,
                    |_, value| base::TokenA::from_py_any(value),
                );
            let class_result = class_completed.result()?.expect("class coroutine completed");
            let base_type = py.import("async_alias_base_7e21")?.getattr("TokenA")?;
            let shadow_type = py.import("async_alias_derived_7e21")?.getattr("TokenA")?;
            for value in [result, static_result, class_result] {
                let result_owned = value.into_py_any();
                let result_any = result_owned.bind(py);
                assert!(result_any.is_instance(&base_type)?);
                assert!(!result_any.is_instance(&shadow_type)?);
            }
            assert_eq!(
                py.import("async_alias_base_7e21")?
                    .getattr("class_seen")?
                    .extract::<Vec<String>>()?,
                ["Derived"]
            );
            Ok(())
        }
    };
}

inherited_async_probe!(
    probe_unselected,
    run_unselected,
    live_unselected,
    crate::generated::live_unselected::arbitrary_outer::async_alias_derived_7e21::Derived,
    async_alias_derived_7e21
);
inherited_async_probe!(
    probe_selected,
    run_selected,
    live_selected,
    crate::generated::live_selected::arbitrary_outer::async_alias_derived_7e21::Derived,
    async_alias_derived_7e21
);
inherited_async_probe!(
    probe_replay,
    run_replay,
    external_replay,
    crate::generated::external_replay::arbitrary_outer::async_alias_derived_7e21::Derived,
    async_alias_base_7e21
);

#[test]
fn inherited_async_result_uses_declaring_python_type() -> PyResult<()> {
    Python::attach(|py| {
        install_python_modules(py)?;
        run_unselected(py)?;
        run_selected(py)?;
        run_replay(py)?;
        Ok(())
    })
}
"##;
