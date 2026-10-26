#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
    RustArtifact, SchemaIr,
};
use quote::ToTokens;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

fn parameter(name: &str, kind: &str, annotation: &str, has_default: bool) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "annotation": annotation,
        "has_default": has_default
    })
}

fn signature(parameters: Vec<Value>, return_type: &str) -> Value {
    json!({ "parameters": parameters, "return_type": return_type })
}

fn overload_group(path: &str, kind: Value, signatures: Vec<Value>) -> Value {
    json!({ "path": path, "kind": kind, "signatures": signatures })
}

fn method_kind(kind: &str) -> Value {
    json!({ "Method": { "method_type": kind } })
}

fn ordinary_callable(name: &str, kind: Value, params: Vec<Value>, return_type: &str) -> Value {
    json!({
        "name": name,
        "kind": kind,
        "params": params,
        "return_type": return_type,
        "docstring": null
    })
}

fn fixture() -> (SchemaIr, Vec<Value>) {
    let module = json!({
        "name": "overload_consumer_runtime",
        "is_package": false,
        "functions": [
            ordinary_callable(
                "overload_consumer_runtime.choose",
                json!("Function"),
                vec![
                    parameter("value", "PositionalOrKeyword", "", false),
                    parameter("factor", "PositionalOrKeyword", "", true),
                    parameter("suffix", "KeywordOnly", "", true),
                    parameter("tag", "KeywordOnly", "", true),
                ],
                ""
            ),
            ordinary_callable(
                "overload_consumer_runtime.choose_overload_1",
                json!("Function"),
                vec![parameter("value", "PositionalOrKeyword", "", false)],
                ""
            ),
            ordinary_callable(
                "overload_consumer_runtime.dishonest",
                json!("Function"),
                vec![parameter("value", "PositionalOrKeyword", "", false)],
                ""
            ),
        ],
        "classes": [{
            "name": "overload_consumer_runtime.Widget",
            "base_classes": [],
            "methods": [
                ordinary_callable(
                    "overload_consumer_runtime.Widget.__init__",
                    method_kind("Constructor"),
                    vec![
                        parameter("self", "PositionalOrKeyword", "", false),
                        parameter("value", "PositionalOrKeyword", "", false),
                    ],
                    "None"
                ),
                ordinary_callable(
                    "overload_consumer_runtime.Widget.mix",
                    method_kind("Instance"),
                    vec![
                        parameter("self", "PositionalOrKeyword", "", false),
                        parameter("value", "PositionalOrKeyword", "", false),
                        parameter("suffix", "PositionalOrKeyword", "", true),
                    ],
                    ""
                ),
                ordinary_callable(
                    "overload_consumer_runtime.Widget.build",
                    method_kind("Class"),
                    vec![parameter("self", "PositionalOrKeyword", "", false)],
                    ""
                ),
                ordinary_callable(
                    "overload_consumer_runtime.Widget.scale",
                    method_kind("Static"),
                    vec![parameter("cls", "PositionalOrKeyword", "", false)],
                    ""
                ),
            ],
            "properties": []
        }, {
            "name": "overload_consumer_runtime.A",
            "base_classes": [],
            "methods": [],
            "properties": []
        }, {
            "name": "overload_consumer_runtime.B",
            "base_classes": [],
            "methods": [],
            "properties": []
        }, {
            "name": "overload_consumer_runtime.C",
            "base_classes": [
                "overload_consumer_runtime.A",
                "overload_consumer_runtime.B"
            ],
            "methods": [],
            "properties": []
        }],
        "properties": [],
        "submodules": [],
        "prelude": [],
        "imports": [],
        "type_vars": []
    });
    let schema: SchemaIr = serde_json::from_value(json!({ "modules": [module] }))
        .expect("external IR fixture must deserialize");

    let method_instance = method_kind("Instance");
    let method_constructor = method_kind("Constructor");
    let method_class = method_kind("Class");
    let method_static = method_kind("Static");
    let mut groups = vec![
        overload_group(
            "overload_consumer_runtime.choose",
            json!("Function"),
            vec![
                signature(
                    vec![parameter("value", "positional_or_keyword", "int", false)],
                    "int",
                ),
                signature(
                    vec![
                        parameter("value", "positional_or_keyword", "str", false),
                        parameter("suffix", "keyword_only", "str", true),
                        parameter("tag", "keyword_only", "str", false),
                    ],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.dishonest",
            json!("Function"),
            vec![
                signature(
                    vec![parameter("value", "positional_or_keyword", "int", false)],
                    "int",
                ),
                signature(
                    vec![parameter("value", "positional_or_keyword", "str", false)],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.Widget.__init__",
            method_constructor,
            vec![
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "int", false),
                    ],
                    "None",
                ),
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "str", false),
                    ],
                    "None",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.Widget.build",
            method_class,
            vec![
                signature(
                    vec![parameter("self", "positional_or_keyword", "int", false)],
                    "int",
                ),
                signature(
                    vec![parameter("self", "positional_or_keyword", "str", false)],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.Widget.mix",
            method_instance.clone(),
            vec![
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "int", false),
                    ],
                    "int",
                ),
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "str", false),
                        parameter("suffix", "positional_or_keyword", "str", true),
                    ],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.Widget.scale",
            method_static,
            vec![
                signature(
                    vec![parameter("cls", "positional_or_keyword", "int", false)],
                    "int",
                ),
                signature(
                    vec![parameter("cls", "positional_or_keyword", "str", false)],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.A.f",
            method_instance.clone(),
            vec![
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "int", false),
                    ],
                    "int",
                ),
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "str", false),
                        parameter("suffix", "positional_or_keyword", "str", true),
                    ],
                    "str",
                ),
            ],
        ),
        overload_group(
            "overload_consumer_runtime.B.f",
            method_instance,
            vec![
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "int", false),
                    ],
                    "str",
                ),
                signature(
                    vec![
                        parameter("self", "positional_or_keyword", "", false),
                        parameter("value", "positional_or_keyword", "str", false),
                        parameter("suffix", "positional_or_keyword", "str", true),
                    ],
                    "int",
                ),
            ],
        ),
    ];
    groups.sort_by_key(|group| group["path"].as_str().unwrap().to_owned());
    (schema, groups)
}

fn collect_public_functions(items: &[syn::Item], functions: &mut Vec<(String, String)>) {
    for item in items {
        match item {
            syn::Item::Fn(function) if matches!(function.vis, syn::Visibility::Public(_)) => {
                functions.push((
                    function.sig.ident.to_string(),
                    function.to_token_stream().to_string(),
                ));
            }
            syn::Item::Mod(module) => {
                if let Some((_, children)) = &module.content {
                    collect_public_functions(children, functions);
                }
            }
            syn::Item::Impl(implementation) => {
                for item in &implementation.items {
                    if let syn::ImplItem::Fn(function) = item {
                        if matches!(function.vis, syn::Visibility::Public(_)) {
                            functions.push((
                                function.sig.ident.to_string(),
                                function.to_token_stream().to_string(),
                            ));
                        }
                    }
                }
            }
            syn::Item::Trait(trait_item) => {
                for item in &trait_item.items {
                    if let syn::TraitItem::Fn(function) = item {
                        functions.push((
                            function.sig.ident.to_string(),
                            function.to_token_stream().to_string(),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
}

fn overload_names(
    source: &str,
    prefix: &str,
    python_target: Option<&str>,
    expected: usize,
) -> Vec<String> {
    let file = syn::parse_file(source).expect("generated bindings must parse");
    let mut functions = Vec::new();
    collect_public_functions(&file.items, &mut functions);
    let mut overloads = functions
        .into_iter()
        .filter(|(name, _)| name.starts_with(prefix) && name.contains("_overload_"))
        .filter(|(name, _)| !name.ends_with("_builder"))
        .filter(|(_, emitted)| {
            python_target.is_none_or(|target| emitted.contains(&format!("\"{target}\"")))
        })
        .map(|(name, _)| name)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    overloads.sort();
    assert_eq!(
        overloads.len(),
        expected,
        "unexpected generated overload entrypoints with prefix {prefix}: {overloads:?}\n{source}"
    );
    overloads
}

// Keep each generated entrypoint name explicit so the compiled consumer exercises
// the distinct overloads and builders directly without obscuring them in a helper type.
#[expect(
    clippy::too_many_arguments,
    reason = "the consumer template has independent generated entrypoint names"
)]
fn consumer_main(
    choose_int: &str,
    choose_text: &str,
    dishonest_int: &str,
    dishonest_text: &str,
    constructor_int: &str,
    constructor_text: &str,
    mix_int: &str,
    mix_text: &str,
    build_int: &str,
    build_text: &str,
    scale_int: &str,
    scale_text: &str,
    inherited_int: &str,
    inherited_text: &str,
) -> String {
    format!(
        r##"
mod unrelated_outer {{ include!("bindings.rs"); }}
use pyo3::prelude::*;

fn main() -> PyResult<()> {{
    Python::attach(|py| {{
        let source = std::ffi::CString::new(r#"def choose(value, factor=2, *, suffix="!", tag=""):
    if isinstance(value, int): return value * factor
    return value + suffix + ":" + tag
def choose_overload_1(value): return value
def dishonest(value): return "wrong return" if value == -1 else value
class Widget:
    def __init__(self, value): self.value = value
    def mix(self, value, suffix="!"):
        if isinstance(value, int): return value + self.value
        return value + suffix + ":" + str(self.value)
    @classmethod
    def build(cls, self): return self
    @staticmethod
    def scale(cls): return cls
class A:
    def f(self, value, suffix="!"):
        if isinstance(value, int): return value + 10
        return "A:" + value + suffix
class B:
    def f(self, value, suffix="!"):
        if isinstance(value, int): return "B:" + str(value)
        return len(value)
class C(A, B): pass
"#).unwrap();
        let module = pyo3::types::PyModule::from_code(
            py,
            source.as_c_str(),
            pyo3::ffi::c_str!("overload_consumer_runtime.py"),
            pyo3::ffi::c_str!("overload_consumer_runtime"),
        )?;
        py.import("sys")?.getattr("modules")?.set_item("overload_consumer_runtime", &module)?;

        use unrelated_outer::overload_consumer_runtime as bindings;
        use unrelated_outer::overload_consumer_runtime::{{AMethods as _, BMethods as _}};
        assert_eq!(bindings::{choose_int}(py, 4)?, 8);
        assert_eq!(bindings::{choose_text}(py, "hi", "!", "tag")?, "hi!:tag");
        assert_eq!(bindings::{choose_text}_builder(py, "hi", "tag")?.call()?, "hi!:tag");
        assert_eq!(bindings::{choose_text}_builder(py, "hi", "tag")?.with_suffix("?")?.call()?, "hi?:tag");

        let from_int = bindings::Widget::{constructor_int}(py, 10)?;
        let from_text = bindings::Widget::{constructor_text}(py, "seed")?;
        assert_eq!(from_int.{mix_int}(py, 5)?, 15);
        assert_eq!(from_text.{mix_text}(py, "word", "!")?, "word!:seed");
        assert_eq!(from_text.{mix_text}_builder(py, "word")?.call()?, "word!:seed");

        assert_eq!(bindings::Widget::{build_int}(py, 9)?, 9);
        assert_eq!(bindings::Widget::{build_text}(py, "class")?, "class");
        assert_eq!(bindings::Widget::{scale_int}(py, 7)?, 7);
        assert_eq!(bindings::Widget::{scale_text}(py, "static")?, "static");

        let a = bindings::A::from_py_any(py.import("overload_consumer_runtime")?.getattr("A")?.call0()?)?;
        let b = bindings::B::from_py_any(py.import("overload_consumer_runtime")?.getattr("B")?.call0()?)?;
        let c = bindings::C::from_py_any(py.import("overload_consumer_runtime")?.getattr("C")?.call0()?)?;
        assert_eq!(<bindings::A as bindings::AMethods>::{inherited_int}(&a, py, 3)?, 13);
        assert_eq!(<bindings::A as bindings::AMethods>::{inherited_text}(&a, py, "a", "?")?, "A:a?");
        assert_eq!(<bindings::B as bindings::BMethods>::{inherited_int}(&b, py, 3)?, "B:3");
        assert_eq!(<bindings::B as bindings::BMethods>::{inherited_text}(&b, py, "bb", "!")?, 2);
        // Both base traits are in scope. C's generated inherent forwarders select A
        // by Python MRO and call C.f, whose actual bound implementation is A.f.
        assert_eq!(c.{inherited_int}(py, 3)?, 13);
        assert_eq!(c.{inherited_text}(py, "child", "!")?, "A:child!");
        assert_eq!(c.{inherited_text}_builder(py, "child")?.call()?, "A:child!");

        let wrong_return = bindings::{dishonest_int}(py, -1).unwrap_err();
        assert!(wrong_return.is_instance_of::<pyo3::exceptions::PyTypeError>(py));
        assert_eq!(bindings::{dishonest_text}(py, "ok")?, "ok");
        println!("PASS: correlated external overload dispatch, builders, defaults, and method binding");
        Ok(())
    }})
}}
"##
    )
}

#[test]
fn external_overloads_compile_and_execute_through_generated_bindings() {
    let (schema, groups) = fixture();
    let schema_bytes = serde_json::to_vec(&schema).expect("serialize fixture schema");
    let digest = format!("{:x}", Sha256::digest(&schema_bytes));
    let envelope = json!({
        "schema": schema,
        "extensions": {
            "pyo3_bindgen.overloads": {
                "schema_identity": {
                    "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                    "sha256": digest,
                    "bytes": schema_bytes.len()
                },
                "groups": groups
            }
        }
    });
    let metadata = ExternalIrMetadata::from_envelope_json(
        &schema,
        &serde_json::to_vec(&envelope).expect("serialize accepted envelope"),
    )
    .expect("parse overload metadata from envelope");
    assert_eq!(
        metadata.status(MetadataFamily::Overloads),
        MetadataStatus::Recognized
    );

    let tokens = Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(
        GenerationOptions::new()
            .with_overloads(true)
            .with_call_builders(true),
    )
    .with_external_ir_metadata(metadata)
    .expect("attach metadata before external IR registration")
    .modules_from_ir(schema)
    .expect("register external IR")
    .generate()
    .expect("generate overload bindings");
    let artifact = RustArtifact::from_tokens(tokens).expect("generated artifact");
    let generated = artifact.contents().to_owned();

    let choose = overload_names(&generated, "choose", Some("choose"), 2);
    let dishonest = overload_names(&generated, "dishonest", Some("dishonest"), 2);
    let constructor = overload_names(&generated, "__init__", None, 2);
    let mix = overload_names(&generated, "mix", Some("mix"), 2);
    let build = overload_names(&generated, "build", Some("build"), 2);
    let scale = overload_names(&generated, "scale", Some("scale"), 2);
    let inherited = overload_names(&generated, "f", Some("f"), 2);
    assert!(
        generated.contains("pub fn choose_overload_1"),
        "ordinary collision name remains reserved before overload allocation:\n{generated}"
    );
    assert!(
        generated.contains("pub fn choose_overload_11")
            && generated.contains("pub fn choose_overload_2"),
        "entrypoints use allocated suffixes after the reserved ordinary name:\n{generated}"
    );
    assert!(
        generated.contains("PyResult<::core::primitive::i64>")
            && generated.contains("PyResult<::std::string::String>"),
        "overload signatures keep their correlated Rust return types:\n{generated}"
    );

    let mut consumer = bounded_consumer::OwnedTempDir::allocate("external_overloads")
        .expect("allocate the external-overloads consumer directory");
    fs::create_dir(consumer.path().join("src"))
        .expect("create the external-overloads consumer source directory");
    fs::write(consumer.path().join("src/bindings.rs"), artifact.bytes())
        .expect("write generated bindings to the external-overloads consumer");
    fs::write(
        consumer.path().join("src/main.rs"),
        consumer_main(
            &choose[0],
            &choose[1],
            &dishonest[0],
            &dishonest[1],
            &constructor[0],
            &constructor[1],
            &mix[0],
            &mix[1],
            &build[0],
            &build[1],
            &scale[0],
            &scale[1],
            &inherited[0],
            &inherited[1],
        ),
    )
    .expect("write the external-overloads consumer runtime");

    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"overloads_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\nrust-version = \"1.85\"\npublish = false\n[workspace]\n[dependencies]\npyo3 = {{ version = \"={}\", default-features = false, features = [\"auto-initialize\"] }}\n",
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .expect("write the external-overloads consumer manifest");
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("overload consumer failed before exit: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} overload consumer failed:\n{}\n{}\n\n--- generated bindings ---\n{generated}",
            output.stdout,
            output.stderr
        );
        assert!(
            output
                .stdout
                .contains("PASS: correlated external overload dispatch"),
            "edition-{edition} consumer exited without runtime assertions:\n{}\n{}",
            output.stdout,
            output.stderr
        );
    }
}
