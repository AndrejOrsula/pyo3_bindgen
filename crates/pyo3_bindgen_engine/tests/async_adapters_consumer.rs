use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
    RustArtifact, SchemaIr,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const MODULE_NAME: &str = "async_consumer_runtime";
const SOURCE: &str = r#"
import asyncio
async def fetch(value: int) -> int: return value
# Reserve the preferred generated helper name. The adapter must receive a suffix.
def fetch_task(value): return value
async def nothing() -> None: return None
async def dishonest_none() -> None: return 42
async def label() -> str: return "ready"
async def dishonest() -> int: return "not an int"
async def fail() -> int: raise ValueError("async failure")
async def wait_forever() -> int:
    await asyncio.Future()
    return 9
async def catch_cancel() -> int:
    try:
        await asyncio.Future()
    except asyncio.CancelledError:
        return 23
class Base:
    async def inherited(self) -> int: return 19
    @classmethod
    async def base_class(cls) -> str: return cls.__name__
    @staticmethod
    async def base_static(value: int) -> int: return value + 3
class Owner(Base):
    async def load(self, value: int) -> int: return value + 1
    @classmethod
    async def build(cls, value: str) -> str: return value
    @staticmethod
    async def scale(value: int) -> int: return value * 2
    @property
    async def value(self) -> None: return None
"#;

fn parameter(name: &str, kind: &str, annotation: &str) -> Value {
    json!({"name": name, "kind": kind, "annotation": annotation, "has_default": false})
}

fn callable(name: &str, kind: Value, params: Vec<Value>, return_type: &str) -> Value {
    json!({"name": name, "kind": kind, "params": params, "return_type": return_type, "docstring": null})
}

fn method(kind: &str) -> Value {
    json!({"Method":{"method_type":kind}})
}

fn schema() -> SchemaIr {
    serde_json::from_value(json!({"modules":[{
        "name":MODULE_NAME,"is_package":false,
        "functions":[
            callable("async_consumer_runtime.fetch",json!("Function"),vec![parameter("value","PositionalOrKeyword","int")],"Any"),
            callable("async_consumer_runtime.fetch_task",json!("Function"),vec![parameter("value","PositionalOrKeyword","int")],"int"),
            callable("async_consumer_runtime.nothing",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.dishonest_none",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.label",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.dishonest",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.fail",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.wait_forever",json!("Function"),vec![],"Any"),
            callable("async_consumer_runtime.catch_cancel",json!("Function"),vec![],"Any")
        ],
        "classes":[
            {"name":"async_consumer_runtime.Base","base_classes":[],"methods":[
                callable("async_consumer_runtime.Base.inherited",method("Instance"),vec![parameter("self","PositionalOrKeyword","")],"Any"),
                callable("async_consumer_runtime.Base.base_class",method("Class"),vec![],"Any"),
                callable("async_consumer_runtime.Base.base_static",method("Static"),vec![parameter("value","PositionalOrKeyword","int")],"Any")
            ],"properties":[]},
            {"name":"async_consumer_runtime.EmptyDerived","base_classes":["async_consumer_runtime.Base"],"methods":[],"properties":[]},
            {"name":"async_consumer_runtime.Owner","base_classes":["async_consumer_runtime.Base"],"methods":[
                callable("async_consumer_runtime.Owner.load",method("Instance"),vec![parameter("self","PositionalOrKeyword",""),parameter("value","PositionalOrKeyword","int")],"Any"),
                callable("async_consumer_runtime.Owner.build",method("Class"),vec![parameter("value","PositionalOrKeyword","str")],"Any"),
                callable("async_consumer_runtime.Owner.scale",method("Static"),vec![parameter("value","PositionalOrKeyword","int")],"Any")
            ],"properties":[{"name":"async_consumer_runtime.Owner.value","py_type":"Any","readonly":true}]}
        ],"properties":[],"submodules":[],"prelude":[],"imports":[],"type_vars":[]
    }]})).expect("valid async consumer SchemaIr")
}

fn external_metadata(schema: &SchemaIr) -> ExternalIrMetadata {
    let schema_bytes = serde_json::to_vec(schema).expect("serialize compact SchemaIr");
    let mut records = vec![
        ("async_consumer_runtime.fetch", "callable", "int"),
        ("async_consumer_runtime.nothing", "callable", "None"),
        ("async_consumer_runtime.dishonest_none", "callable", "None"),
        ("async_consumer_runtime.label", "callable", "str"),
        ("async_consumer_runtime.dishonest", "callable", "int"),
        ("async_consumer_runtime.fail", "callable", "int"),
        ("async_consumer_runtime.wait_forever", "callable", "int"),
        ("async_consumer_runtime.catch_cancel", "callable", "int"),
        ("async_consumer_runtime.Base.inherited", "callable", "int"),
        ("async_consumer_runtime.Base.base_class", "callable", "str"),
        ("async_consumer_runtime.Base.base_static", "callable", "int"),
        ("async_consumer_runtime.Owner.load", "callable", "int"),
        ("async_consumer_runtime.Owner.build", "callable", "str"),
        ("async_consumer_runtime.Owner.scale", "callable", "int"),
        ("async_consumer_runtime.Owner.value", "getter", "None"),
    ];
    records.sort_unstable_by_key(|record| record.0);
    let callables = records
        .into_iter()
        .map(|(path, role, awaited_return)| {
            json!({"path":path,"role":role,"kind":"coroutine","awaited_return":awaited_return})
        })
        .collect::<Vec<_>>();
    let extensions = json!({"pyo3_bindgen.async":{
        "schema":{"algorithm":"pyo3_bindgen.schema_ir.serde_json",
            "sha256":format!("{:x}",Sha256::digest(&schema_bytes)),"bytes":schema_bytes.len()},
        "callables":callables
    }});
    let bytes = serde_json::to_vec(&extensions).expect("serialize async metadata extension");
    let metadata = ExternalIrMetadata::from_extensions_json(schema, &bytes)
        .expect("parse associated async metadata");
    assert_eq!(
        metadata.status(MetadataFamily::Async),
        MetadataStatus::Recognized
    );
    metadata
}

fn options() -> GenerationOptions {
    GenerationOptions::new()
        .with_async_adapters(true)
        .with_explicit_none(true)
}

fn external_artifact() -> RustArtifact {
    let schema = schema();
    let metadata = external_metadata(&schema);
    let tokens = Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(options())
    .with_external_ir_metadata(metadata)
    .expect("attach external metadata before IR")
    .modules_from_ir(schema)
    .expect("register IR")
    .generate()
    .expect("generate external async adapters");
    RustArtifact::from_tokens(tokens).expect("valid Rust artifact")
}

fn live_artifact() -> RustArtifact {
    Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(options())
    .module_from_str(SOURCE, MODULE_NAME)
    .expect("register live async source")
    .generate_artifact_with_report()
    .expect("generate live async adapters")
    .artifact
}

fn is_task_helper(name: &str) -> bool {
    if name.ends_with("_task") {
        return true;
    }
    name.strip_prefix("fetch_task").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|character| character.is_ascii_digit())
    })
}

fn public_task_functions(source: &str) -> BTreeSet<String> {
    fn visit(items: &[syn::Item], output: &mut BTreeSet<String>) {
        for item in items {
            match item {
                syn::Item::Fn(function)
                    if matches!(function.vis, syn::Visibility::Public(_))
                        && is_task_helper(&function.sig.ident.to_string()) =>
                {
                    output.insert(function.sig.ident.to_string());
                }
                syn::Item::Mod(module) => {
                    if let Some((_, nested)) = &module.content {
                        visit(nested, output);
                    }
                }
                syn::Item::Impl(implementation) => {
                    for item in &implementation.items {
                        let syn::ImplItem::Fn(function) = item else {
                            continue;
                        };
                        if matches!(function.vis, syn::Visibility::Public(_))
                            && is_task_helper(&function.sig.ident.to_string())
                        {
                            output.insert(function.sig.ident.to_string());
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

fn function_helper(source: &str, raw_name: &str) -> String {
    let names = public_task_functions(source);
    let prefix = format!("{raw_name}_task");
    let candidates = names
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .filter(|name| name != &prefix || raw_name != "fetch")
        .collect::<Vec<_>>();
    assert_eq!(
        candidates.len(),
        1,
        "unexpected `{prefix}` helper set in:\n{source}"
    );
    candidates[0].clone()
}

fn consumer_source(_bindings_source: &str, fetch_task: &str) -> String {
    format!(
        r##"
mod arbitrary_outer {{ include!("bindings.rs"); }}
use pyo3::prelude::*;

#[pyfunction]
fn probe_async_adapters(py: Python<'_>, loop_: Bound<'_, PyAny>) -> PyResult<()> {{
    use pyo3::exceptions::{{PyRuntimeError, PyTypeError, PyValueError}};
    use pyo3::types::PyAnyMethods as _;
    use arbitrary_outer::async_consumer_runtime as bindings;
    use arbitrary_outer::async_consumer_runtime::{{BaseMethods as _, OwnerMethods as _}};

    macro_rules! progress {{
        ($task:expr, $setup:expr) => {{{{
            // Product adapters never drive the loop. This finite private-step runner exists
            // only in the test consumer, inside a loop callback with no active asyncio Task.
            for _ in 0..8 {{
                if $task.is_done()? {{ break; }}
                loop_.call_method1("call_soon", ($setup.getattr("noop")?,))?;
                loop_.call_method0("_run_once")?;
            }}
            assert!($task.is_done()?);
        }}}};
    }}

    let setup_namespace = py.import("async_consumer_setup")?;
    let module = py.import("async_consumer_runtime")?;
    let calls = setup_namespace.getattr("fetch_calls")?;
    let before: usize = calls.get_item("count")?.extract()?;
    let stopped = py.import("asyncio")?.call_method0("new_event_loop")?;
    let stopped_error = match bindings::{fetch_task}(py, &stopped, 5) {{
        Err(error) => error,
        Ok(_) => panic!("stopped loop unexpectedly scheduled a task"),
    }};
    assert!(stopped_error.is_instance_of::<PyRuntimeError>(py));
    let closed = py.import("asyncio")?.call_method0("new_event_loop")?;
    closed.call_method0("close")?;
    let closed_error = match bindings::{fetch_task}(py, &closed, 5) {{
        Err(error) => error,
        Ok(_) => panic!("closed loop unexpectedly scheduled a task"),
    }};
    assert!(closed_error.is_instance_of::<PyRuntimeError>(py));
    let other_loop = setup_namespace.getattr("other_loop")?;
    assert!(other_loop.call_method0("is_running")?.extract::<bool>()?);
    let different_error = match bindings::{fetch_task}(py, &other_loop, 5) {{
        Err(error) => error,
        Ok(_) => panic!("different loop unexpectedly scheduled a task"),
    }};
    assert!(different_error.is_instance_of::<PyRuntimeError>(py));
    let after: usize = calls.get_item("count")?.extract()?;
    assert_eq!(before, after, "loop preflight called raw coroutine entry");

    // Each original generated Task wrapper stays local while the caller-owned loop advances.
    let number = bindings::{fetch_task}(py, &loop_, 41)?;
    assert_eq!(number.result()?, None);
    progress!(number, setup_namespace);
    assert_eq!(number.result()?, Some(41));
    assert!(number.as_task().call_method0("get_loop")?.is(&loop_));

    let text = bindings::label_task(py, &loop_)?;
    assert_eq!(text.result()?, None);
    progress!(text, setup_namespace);
    assert_eq!(text.result()?, Some("ready".to_owned()));

    let none = bindings::nothing_task(py, &loop_)?;
    assert_eq!(none.result()?, None, "pending Task result");
    progress!(none, setup_namespace);
    assert_eq!(none.result()?, Some(()), "successful None result");
    let wrong_none = bindings::dishonest_none_task(py, &loop_)?;
    progress!(wrong_none, setup_namespace);
    assert!(wrong_none.result().expect_err("dishonest None task must fail").is_instance_of::<PyTypeError>(py));

    let wrong = bindings::dishonest_task(py, &loop_)?;
    progress!(wrong, setup_namespace);
    assert!(wrong.result().expect_err("dishonest task result must fail").is_instance_of::<PyTypeError>(py));
    let failed = bindings::fail_task(py, &loop_)?;
    progress!(failed, setup_namespace);
    assert!(failed.result().expect_err("failed task must expose its exception").is_instance_of::<PyValueError>(py));

    let cancelled_task = bindings::wait_forever_task(py, &loop_)?;
    loop_.call_method1("call_soon", (setup_namespace.getattr("noop")?,))?;
    loop_.call_method1("call_soon", (setup_namespace.getattr("noop")?,))?;
    loop_.call_method0("_run_once")?; // coroutine begins awaiting its Future
    assert!(!cancelled_task.is_done()?);
    assert!(cancelled_task.cancel()?);
    assert!(!cancelled_task.is_done()?, "cancel requests; caller advances loop");
    progress!(cancelled_task, setup_namespace);
    let cancelled = cancelled_task
        .result()
        .expect_err("cancelled task must expose its cancellation error");
    let cancelled_type = py.import("asyncio")?.getattr("CancelledError")?;
    assert!(cancelled.value(py).is_instance(&cancelled_type)?);

    let caught = bindings::catch_cancel_task(py, &loop_)?;
    loop_.call_method1("call_soon", (setup_namespace.getattr("noop")?,))?;
    loop_.call_method0("_run_once")?;
    assert!(caught.cancel()?);
    progress!(caught, setup_namespace);
    assert_eq!(caught.result()?, Some(23));

    let owner = bindings::Owner::from_py_any(module.getattr("Owner")?.call0()?)?;
    let instance = owner.load_task(py, &loop_, 8)?;
    progress!(instance, setup_namespace);
    assert_eq!(instance.result()?, Some(9));
    let class_task = bindings::Owner::build_task(py, &loop_, "class")?;
    progress!(class_task, setup_namespace);
    assert_eq!(class_task.result()?, Some("class".to_owned()));
    let static_task = bindings::Owner::scale_task(py, &loop_, 6)?;
    progress!(static_task, setup_namespace);
    assert_eq!(static_task.result()?, Some(12));
    let getter_task = owner.value_task(py, &loop_)?;
    progress!(getter_task, setup_namespace);
    assert_eq!(getter_task.result()?, Some(()));
    let inherited = owner.inherited_task(py, &loop_)?;
    progress!(inherited, setup_namespace);
    assert_eq!(inherited.result()?, Some(19));

    // Keep the scheduling exception primary; attach the failed coroutine close as cause.
    module.setattr("fetch", setup_namespace.getattr("broken_fetch")?)?;
    loop_.setattr("create_task", setup_namespace.getattr("reject_schedule")?)?;
    let scheduling_error = match bindings::{fetch_task}(py, &loop_, 5) {{
        Err(error) => error,
        Ok(_) => panic!("forced scheduling failure unexpectedly succeeded"),
    }};
    assert!(scheduling_error.is_instance_of::<PyRuntimeError>(py));
    let cause = scheduling_error.value(py).getattr("__cause__")?;
    assert!(cause.is_instance(&setup_namespace.getattr("CloseFailure")?)?);
    assert_eq!(setup_namespace.getattr("close_calls")?.extract::<usize>()?, 1);

    loop_.delattr("create_task")?;
    stopped.call_method0("close")?;
    other_loop.call_method1("call_soon_threadsafe", (other_loop.getattr("stop")?,))?;
    setup_namespace.getattr("other_thread")?.call_method0("join")?;
    other_loop.call_method0("close")?;
    loop_.call_method1("call_soon", (loop_.getattr("stop")?,))?;
    println!("PASS: generated async adapters, conversions, cancellation, and loop preflight");
    Ok(())
}}

fn main() -> PyResult<()> {{
    Python::attach(|py| {{
        let code = std::ffi::CString::new(r#"{SOURCE}"#).expect("source CString");
        let module = pyo3::types::PyModule::from_code(
            py, code.as_c_str(), pyo3::ffi::c_str!("async_consumer_runtime.py"),
            pyo3::ffi::c_str!("async_consumer_runtime"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("async_consumer_runtime", &module)?;
        let setup = std::ffi::CString::new(LOOP_SETUP).expect("setup CString");
        let setup_module = pyo3::types::PyModule::from_code(
            py, setup.as_c_str(), pyo3::ffi::c_str!("async_consumer_setup.py"),
            pyo3::ffi::c_str!("async_consumer_setup"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("async_consumer_setup", &setup_module)?;
        let callback = wrap_pyfunction!(crate::probe_async_adapters, &setup_module)?;
        let asyncio = py.import("asyncio")?;
        let loop_ = asyncio.call_method0("new_event_loop")?;
        asyncio.call_method1("set_event_loop", (&loop_,))?;
        loop_.call_method1("call_soon", (&callback, &loop_))?;
        loop_.call_method0("run_forever")?;
        loop_.call_method0("close")?;
        Ok(())
    }})
}}

const LOOP_SETUP: &str = r#"
import asyncio, threading
def noop(): pass
import async_consumer_runtime as bindings
fetch_calls = {{"count": 0}}
_original_fetch = bindings.fetch
class FetchSpy:
    def __call__(self, *args):
        fetch_calls["count"] += 1
        return _original_fetch(*args)
bindings.fetch = FetchSpy()
class CloseFailure(Exception): pass
close_calls = 0
class BadCoroutine:
    def close(self):
        global close_calls
        close_calls += 1
        raise CloseFailure("close failed")
def broken_fetch(*args): return BadCoroutine()
def reject_schedule(coro): raise RuntimeError("schedule failed")
other_loop = asyncio.new_event_loop()
other_ready = threading.Event()
def run_other_loop():
    asyncio.set_event_loop(other_loop)
    other_loop.call_soon(other_ready.set)
    other_loop.run_forever()
other_thread = threading.Thread(target=run_other_loop, daemon=True)
other_thread.start()
assert other_ready.wait(5)
"#;
"##
    )
}

fn run_consumer(
    consumer: &mut bounded_consumer::OwnedTempDir,
    artifact: &RustArtifact,
    source: &str,
    edition: &str,
    variant: &str,
) {
    fs::write(consumer.path().join("src/bindings.rs"), artifact.bytes())
        .expect("write generated bindings");
    fs::write(consumer.path().join("src/main.rs"), source).expect("write consumer main");
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    let output = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| {
            panic!("{variant} edition-{edition} consumer failed before exit: {error}")
        });
    assert!(
        output.status.success(),
        "{variant} edition-{edition} consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{}",
        output.stdout,
        output.stderr,
        artifact.contents()
    );
    assert!(
        output.stdout.contains("PASS: generated async adapters"),
        "{variant} edition-{edition} exited without runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
}

#[test]
fn generated_async_adapters_run_from_live_and_external_ir_in_both_editions() {
    let external = external_artifact();
    let live = live_artifact();
    let external_code = external.contents();
    let live_code = live.contents();
    let external_helpers = public_task_functions(external_code);
    let live_helpers = public_task_functions(live_code);
    assert_eq!(
        external_helpers, live_helpers,
        "live/external helper interfaces differ\nexternal: {external_helpers:?}\nlive: {live_helpers:?}"
    );
    for name in [
        "nothing_task",
        "label_task",
        "dishonest_task",
        "fail_task",
        "wait_forever_task",
        "catch_cancel_task",
        "load_task",
        "build_task",
        "scale_task",
        "value_task",
        "inherited_task",
        "base_class_task",
        "base_static_task",
    ] {
        assert!(
            external_helpers.contains(name),
            "external helper {name} missing:\n{external_code}"
        );
        assert!(
            live_helpers.contains(name),
            "live helper {name} missing:\n{live_code}"
        );
    }
    let external_fetch = function_helper(external_code, "fetch");
    let live_fetch = function_helper(live_code, "fetch");
    assert_ne!(
        external_fetch, "fetch_task",
        "collision helper must preserve raw name"
    );
    assert_eq!(
        external_fetch, live_fetch,
        "live/external allocated interface differs"
    );
    assert!(
        external_code.contains("pub fn fetch_task"),
        "raw collision symbol must remain:\n{external_code}"
    );

    let mut consumer = bounded_consumer::OwnedTempDir::allocate("async_adapters")
        .expect("allocate isolated generated consumer");
    fs::create_dir(consumer.path().join("src")).expect("create consumer src");
    for edition in ["2021", "2024"] {
        fs::write(consumer.path().join("Cargo.toml"), format!(
            "[package]\nname=\"async_adapters_consumer\"\nversion=\"0.0.0\"\nedition=\"{edition}\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\",\"macros\"]}}\n",
            env!("PYO3_BINDGEN_PYO3_VERSION")
        )).expect("write consumer manifest");
        let external_main = consumer_source(external_code, &external_fetch);
        run_consumer(
            &mut consumer,
            &external,
            &external_main,
            edition,
            "external",
        );
        let live_main = consumer_source(live_code, &live_fetch);
        run_consumer(&mut consumer, &live, &live_main, edition, "live");
    }
}
