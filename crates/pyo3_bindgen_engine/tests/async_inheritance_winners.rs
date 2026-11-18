use pyo3_bindgen_engine::{Codegen, ExternalIrMetadata, GenerationOptions, SchemaIr};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::process::Command;
use std::{env, fs};

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn method(name: &str, return_type: &str) -> Value {
    json!({
        "name": name,
        "kind": {"Method": {"method_type": "Instance"}},
        "params": [{"name": "self", "kind": "PositionalOrKeyword", "annotation": ""}],
        "return_type": return_type
    })
}

fn schema() -> SchemaIr {
    serde_json::from_value(json!({"modules":[
        {"name":"a","is_package":false,"classes":[{
            "name":"a.Base","base_classes":[],"methods":[method("a.Base.f","Any")],"properties":[]
        }]},
        {"name":"b","is_package":false,"classes":[{
            "name":"b.Other","base_classes":[],"methods":[method("b.Other.f","Any")],"properties":[]
        }]},
        {"name":"c","is_package":false,"classes":[{
            "name":"c.Mid","base_classes":["a.Base","b.Other"],"methods":[],"properties":[]
        }]},
        {"name":"d","is_package":false,"classes":[{
            "name":"d.SyncMid","base_classes":["a.Base"],
            "methods":[method("d.SyncMid.f","Any")],"properties":[]
        }]},
        {"name":"e","is_package":false,"classes":[{
            "name":"e.SyncDerived","base_classes":["d.SyncMid"],"methods":[],"properties":[]
        }]}
    ]}))
    .expect("valid cross-module async inheritance SchemaIr")
}

fn artifact() -> pyo3_bindgen_engine::RustArtifact {
    let schema = schema();
    let bytes = serde_json::to_vec(&schema).expect("serialize schema");
    let extensions = json!({"pyo3_bindgen.async":{
        "schema":{"algorithm":"pyo3_bindgen.schema_ir.serde_json",
            "sha256":format!("{:x}",Sha256::digest(&bytes)),"bytes":bytes.len()},
        "callables":[
            {"path":"a.Base.f","role":"callable","kind":"coroutine","awaited_return":"int"},
            {"path":"b.Other.f","role":"callable","kind":"coroutine","awaited_return":"str"}
        ]
    }});
    let metadata = ExternalIrMetadata::from_extensions_json(
        &schema,
        &serde_json::to_vec(&extensions).expect("serialize async metadata"),
    )
    .expect("valid async metadata");
    let tokens = Codegen::default()
        .with_generation_options(GenerationOptions::new().with_async_adapters(true))
        .with_external_ir_metadata(metadata)
        .expect("attach async metadata")
        .modules_from_ir(schema)
        .expect("register external IR")
        .generate()
        .expect("generate async inheritance adapters");
    pyo3_bindgen_engine::RustArtifact::from_tokens(tokens).expect("valid generated Rust")
}

fn helpers_by_impl(source: &str) -> BTreeSet<(String, String, String)> {
    fn visit(
        items: &[syn::Item],
        modules: &mut Vec<String>,
        found: &mut BTreeSet<(String, String, String)>,
    ) {
        for item in items {
            match item {
                syn::Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        modules.push(module.ident.to_string());
                        visit(items, modules, found);
                        modules.pop();
                    }
                }
                syn::Item::Impl(implementation) => {
                    let syn::Type::Path(owner_path) = implementation.self_ty.as_ref() else {
                        continue;
                    };
                    let Some(owner) = owner_path
                        .path
                        .segments
                        .iter()
                        .map(|segment| segment.ident.to_string())
                        .reduce(|owner, segment| format!("{owner}::{segment}"))
                    else {
                        continue;
                    };
                    for item in &implementation.items {
                        let syn::ImplItem::Fn(function) = item else {
                            continue;
                        };
                        if function.sig.ident.to_string().ends_with("_task") {
                            found.insert((
                                modules.join("::"),
                                owner.clone(),
                                function.sig.ident.to_string(),
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let parsed = syn::parse_file(source).expect("generated source parses");
    let mut found = BTreeSet::new();
    visit(&parsed.items, &mut Vec::new(), &mut found);
    found
}

const CONSUMER: &str = r##"
mod generated { include!("bindings.rs"); }
use pyo3::prelude::*;

#[pyfunction]
fn check_inheritance(py: Python<'_>, loop_: Bound<'_, PyAny>) -> PyResult<()> {
    let mid = generated::c::Mid::from_py_any(py.import("c")?.getattr("Mid")?.call0()?)?;
    let task = mid.f_task(py, &loop_)?;
    for _ in 0..8 {
        if task.is_done()? { break; }
        loop_.call_method1("call_soon", (py.import("e")?.getattr("noop")?,))?;
        loop_.call_method0("_run_once")?;
    }
    assert!(task.is_done()?);
    assert_eq!(task.result()?, Some(41), "C3 must select a.Base.f");
    let sync = py.import("e")?.getattr("SyncDerived")?.call0()?.call_method0("f")?;
    assert_eq!(sync.extract::<String>()?, "sync shadow");
    loop_.call_method1("call_soon", (loop_.getattr("stop")?,))?;
    println!("PASS: cross-module C3 winner and sync shadow");
    Ok(())
}

fn main() -> PyResult<()> {
    Python::attach(|py| {
        let modules = py.import("sys")?.getattr("modules")?;
        let a_code = std::ffi::CString::new(r#"
class Base:
    async def f(self) -> int: return 41
"#).expect("Python fixture source must not contain NUL");
        let a = pyo3::types::PyModule::from_code(
            py, a_code.as_c_str(), pyo3::ffi::c_str!("a.py"), pyo3::ffi::c_str!("a"),
        )?;
        modules.set_item("a", &a)?;
        let b_code = std::ffi::CString::new(r#"
class Other:
    async def f(self) -> str: return "wrong C3 winner"
"#).expect("Python fixture source must not contain NUL");
        let b = pyo3::types::PyModule::from_code(
            py, b_code.as_c_str(), pyo3::ffi::c_str!("b.py"), pyo3::ffi::c_str!("b"),
        )?;
        modules.set_item("b", &b)?;
        let c_code = std::ffi::CString::new("from a import Base\nfrom b import Other\nclass Mid(Base, Other): pass\n").expect("C3 inheritance fixture source must not contain NUL");
        let c = pyo3::types::PyModule::from_code(
            py, c_code.as_c_str(), pyo3::ffi::c_str!("c.py"), pyo3::ffi::c_str!("c"),
        )?;
        modules.set_item("c", &c)?;
        let d_code = std::ffi::CString::new(r#"from a import Base
class SyncMid(Base):
    def f(self): return "sync shadow"
"#).expect("Python fixture source must not contain NUL");
        let d = pyo3::types::PyModule::from_code(
            py, d_code.as_c_str(), pyo3::ffi::c_str!("d.py"), pyo3::ffi::c_str!("d"),
        )?;
        modules.set_item("d", &d)?;
        let e_code = std::ffi::CString::new("from d import SyncMid\nclass SyncDerived(SyncMid): pass\ndef noop(): pass\n").expect("sync-derived fixture source must not contain NUL");
        let e = pyo3::types::PyModule::from_code(
            py, e_code.as_c_str(), pyo3::ffi::c_str!("e.py"), pyo3::ffi::c_str!("e"),
        )?;
        modules.set_item("e", &e)?;
        let loop_ = py.import("asyncio")?.call_method0("new_event_loop")?;
        py.import("asyncio")?.call_method1("set_event_loop", (&loop_,))?;
        let callback = wrap_pyfunction!(check_inheritance, &e)?;
        loop_.call_method1("call_soon", (&callback, &loop_))?;
        loop_.call_method0("run_forever")?;
        loop_.call_method0("close")?;
        Ok(())
    })
}
"##;

#[test]
fn cross_module_c3_and_sync_override_select_the_inherited_async_winner() {
    let artifact = artifact();
    let source = artifact.contents();
    let helpers = helpers_by_impl(source);
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("async_inheritance_winners")
        .expect("temporary async inheritance consumer directory should be created");
    fs::create_dir(consumer.path().join("src"))
        .expect("temporary consumer source directory should be created");
    fs::write(consumer.path().join("src/bindings.rs"), artifact.bytes())
        .expect("generated bindings should be written to the consumer");
    fs::write(consumer.path().join("src/main.rs"), CONSUMER)
        .expect("async inheritance consumer source should be written");
    fs::write(consumer.path().join("Cargo.toml"), format!(
        "[package]\nname=\"async_inheritance_winners_consumer\"\nversion=\"0.0.0\"\nedition=\"2024\"\nrust-version=\"1.85\"\npublish=false\n[workspace]\n[dependencies]\npyo3={{version=\"={}\",default-features=false,features=[\"auto-initialize\",\"macros\"]}}\n",
        env!("PYO3_BINDGEN_PYO3_VERSION")
    )).expect("temporary consumer manifest should be written");
    let mut command = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command
        .args(["run", "--offline", "--quiet"])
        .current_dir(consumer.path())
        .env("CARGO_TARGET_DIR", consumer.path().join("target"));
    let output = consumer
        .run(&mut command, bounded_consumer::cargo_command_timeout())
        .unwrap_or_else(|error| {
            panic!(
                "bounded consumer failed: {error}\n{}\n{}",
                error.stdout(),
                error.stderr()
            )
        });
    assert!(
        output.status.success(),
        "consumer compile/runtime failed:\n{}\n{}\n--- generated bindings ---\n{source}",
        output.stdout,
        output.stderr
    );
    assert!(
        output
            .stdout
            .contains("PASS: cross-module C3 winner and sync shadow"),
        "consumer had no runtime evidence:\n{}\n{}",
        output.stdout,
        output.stderr
    );
    let mid_helpers = helpers
        .iter()
        .filter(|(_, owner, method)| owner.ends_with("::Mid") && method == "f_task")
        .collect::<Vec<_>>();
    assert_eq!(
        mid_helpers.len(),
        1,
        "C3 must emit one helper for the actual inherited winner: {mid_helpers:?}\n{source}"
    );
    assert!(
        !helpers
            .iter()
            .any(|(_, owner, method)| owner.ends_with("::SyncDerived") && method == "f_task"),
        "sync override must shadow Base.f: {helpers:?}\n{source}"
    );
}
