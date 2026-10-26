#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{
    ClassIr, Codegen, Config, FunctionIr, FunctionKindIr, ModuleIr, ParameterIr, ParameterKindIr,
    SchemaIr,
};
use std::fs;
use std::path::Path;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const LIVE_SOURCE: &str = "
import builtins
import typing

class Vec: pass
class str: pass
class bool: pass
class u8: pass
class i64: pass
class f64: pass
class usize: pass

def builtin_values(items: typing.List[builtins.int], text: builtins.str,
                   flag: builtins.bool, raw: builtins.bytes,
                   count: builtins.int, ratio: builtins.float) -> typing.List[builtins.int]:
    return items

def local_vec(value: Vec) -> Vec: return value
def local_str(value: str) -> str: return value
def local_bool(value: bool) -> bool: return value
def local_u8(value: u8) -> u8: return value
def local_i64(value: i64) -> i64: return value
def local_f64(value: f64) -> f64: return value
def local_usize(value: usize) -> usize: return value

def fixed_varargs(head: builtins.int, *tail: builtins.int) -> typing.List[builtins.int]:
    return [head, *tail]

def keyword_only(value: builtins.int, *, flag: builtins.bool) -> builtins.int:
    return value

def Some(value: builtins.int) -> builtins.int: return value
";

fn ir_function(name: &str, params: &[(&str, &str)], result: &str) -> FunctionIr {
    FunctionIr {
        name: format!("hygiene.{name}"),
        kind: FunctionKindIr::Function,
        params: params
            .iter()
            .map(|(name, annotation)| ParameterIr {
                name: (*name).to_owned(),
                kind: ParameterKindIr::PositionalOrKeyword,
                annotation: (*annotation).to_owned(),
                has_default: false,
            })
            .collect(),
        return_type: result.to_owned(),
        docstring: None,
    }
}

fn ir_parameter(name: &str, kind: ParameterKindIr, annotation: &str) -> ParameterIr {
    ParameterIr {
        name: name.to_owned(),
        kind,
        annotation: annotation.to_owned(),
        has_default: false,
    }
}

fn generated_live() -> String {
    pretty_rust(
        Codegen::new(Config {
            generate_dependencies: false,
            traverse_submodules: false,
            ..Config::default()
        })
        .module_from_str(LIVE_SOURCE, "hygiene")
        .expect("trusted namespace fixture should load")
        .generate()
        .expect("live namespace fixture should generate")
        .to_string(),
    )
}

fn pretty_rust(source: String) -> String {
    prettyplease::unparse(&syn::parse_str(&source).expect("generated tokens should parse as Rust"))
}

fn generated_ir() -> String {
    let mut module = ModuleIr {
        name: "hygiene".to_owned(),
        docstring: None,
        is_package: false,
        classes: ["Vec", "str", "bool", "u8", "i64", "f64", "usize"]
            .into_iter()
            .map(|name| ClassIr {
                name: format!("hygiene.{name}"),
                base_classes: vec![],
                docstring: None,
                methods: vec![],
                properties: vec![],
            })
            .collect(),
        enums: vec![],
        functions: vec![],
        properties: vec![],
        submodules: vec![],
        prelude: vec![],
        imports: vec![],
        type_vars: vec![],
    };
    // Qualified Python builtins remain distinct from local classes with the same names.
    module.functions = vec![
        ir_function(
            "builtin_values",
            &[
                ("items", "builtins.list[builtins.int]"),
                ("text", "builtins.str"),
                ("flag", "builtins.bool"),
                ("raw", "builtins.bytes"),
                ("count", "builtins.int"),
                ("ratio", "builtins.float"),
            ],
            "builtins.list[builtins.int]",
        ),
        FunctionIr {
            name: "hygiene.fixed_varargs".to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![
                ir_parameter("head", ParameterKindIr::PositionalOrKeyword, "builtins.int"),
                ir_parameter("tail", ParameterKindIr::VarPositional, "builtins.int"),
            ],
            return_type: "builtins.list[builtins.int]".to_owned(),
            docstring: None,
        },
        FunctionIr {
            name: "hygiene.keyword_only".to_owned(),
            kind: FunctionKindIr::Function,
            params: vec![
                ir_parameter(
                    "value",
                    ParameterKindIr::PositionalOrKeyword,
                    "builtins.int",
                ),
                ir_parameter("flag", ParameterKindIr::KeywordOnly, "builtins.bool"),
            ],
            return_type: "builtins.int".to_owned(),
            docstring: None,
        },
        ir_function("Some", &[("value", "builtins.int")], "builtins.int"),
        ir_function("local_vec", &[("value", "Vec")], "Vec"),
        ir_function("local_str", &[("value", "hygiene.str")], "hygiene.str"),
        ir_function("local_bool", &[("value", "hygiene.bool")], "hygiene.bool"),
        ir_function("local_u8", &[("value", "hygiene.u8")], "hygiene.u8"),
        ir_function("local_i64", &[("value", "hygiene.i64")], "hygiene.i64"),
        ir_function("local_f64", &[("value", "hygiene.f64")], "hygiene.f64"),
        ir_function(
            "local_usize",
            &[("value", "hygiene.usize")],
            "hygiene.usize",
        ),
    ];
    pretty_rust(
        Codegen::new(Config::default())
            .modules_from_ir(SchemaIr {
                modules: vec![module],
            })
            .expect("namespace IR should register")
            .generate()
            .expect("namespace IR should generate")
            .to_string(),
    )
}

fn write_consumer(directory: &Path, edition: &str, live: &str, ir: &str) {
    let source_dir = directory.join("src");
    fs::create_dir(&source_dir)
        .unwrap_or_else(|error| panic!("failed to create {}: {error}", source_dir.display()));
    let live_path = source_dir.join("live.rs");
    fs::write(&live_path, live)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", live_path.display()));
    let ir_path = source_dir.join("ir.rs");
    fs::write(&ir_path, ir)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", ir_path.display()));
    fs::write(
        directory.join("src/lib.rs"),
        r#"
mod live { include!("live.rs"); }
mod ir { include!("ir.rs"); }
use pyo3::Python;

pub fn builtin_live(
    py: Python<'_>, items: &[::core::primitive::i64], text: &::core::primitive::str,
    flag: ::core::primitive::bool, raw: &[::core::primitive::u8],
    count: ::core::primitive::i64, ratio: ::core::primitive::f64,
) -> pyo3::PyResult<::std::vec::Vec<::core::primitive::i64>> {
    live::hygiene::builtin_values(py, items, text, flag, raw, count, ratio)
}

pub fn builtin_ir(
    py: Python<'_>, items: &[::core::primitive::i64], text: &::core::primitive::str,
    flag: ::core::primitive::bool, raw: &[::core::primitive::u8],
    count: ::core::primitive::i64, ratio: ::core::primitive::f64,
) -> pyo3::PyResult<::std::vec::Vec<::core::primitive::i64>> {
    ir::hygiene::builtin_values(py, items, text, flag, raw, count, ratio)
}

pub fn generated_body_calls_live(
    py: Python<'_>, tail: &pyo3::Bound<'_, pyo3::types::PyTuple>,
) -> pyo3::PyResult<()> {
    let _ = live::hygiene::fixed_varargs(py, 1, tail)?;
    let _ = live::hygiene::keyword_only(py, 1, true)?;
    let _ = live::hygiene::Some(py, 1)?;
    Ok(())
}

pub fn generated_body_calls_ir(
    py: Python<'_>, tail: &pyo3::Bound<'_, pyo3::types::PyTuple>,
) -> pyo3::PyResult<()> {
    let _ = ir::hygiene::fixed_varargs(py, 1, tail)?;
    let _ = ir::hygiene::keyword_only(py, 1, true)?;
    let _ = ir::hygiene::Some(py, 1)?;
    Ok(())
}

pub fn local_live(
    py: Python<'_>, vec: &live::hygiene::Vec, text: &live::hygiene::str,
    flag: &live::hygiene::bool, byte: &live::hygiene::u8, integer: &live::hygiene::i64,
    float: &live::hygiene::f64, size: &live::hygiene::usize,
) -> pyo3::PyResult<()> {
    let _ = live::hygiene::local_vec(py, vec)?;
    let _ = live::hygiene::local_str(py, text)?;
    let _ = live::hygiene::local_bool(py, flag)?;
    let _ = live::hygiene::local_u8(py, byte)?;
    let _ = live::hygiene::local_i64(py, integer)?;
    let _ = live::hygiene::local_f64(py, float)?;
    let _ = live::hygiene::local_usize(py, size)?;
    Ok(())
}

pub fn local_ir(
    py: Python<'_>, vec: &ir::hygiene::Vec, text: &ir::hygiene::str,
    flag: &ir::hygiene::bool, byte: &ir::hygiene::u8, integer: &ir::hygiene::i64,
    float: &ir::hygiene::f64, size: &ir::hygiene::usize,
) -> pyo3::PyResult<()> {
    let _ = ir::hygiene::local_vec(py, vec)?;
    let _ = ir::hygiene::local_str(py, text)?;
    let _ = ir::hygiene::local_bool(py, flag)?;
    let _ = ir::hygiene::local_u8(py, byte)?;
    let _ = ir::hygiene::local_i64(py, integer)?;
    let _ = ir::hygiene::local_f64(py, float)?;
    let _ = ir::hygiene::local_usize(py, size)?;
    Ok(())
}
"#,
    )
    .unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        directory.join("Cargo.toml"),
        format!(
            "[package]\nname = \"generated_namespace_hygiene_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
}

#[test]
fn generated_builtin_types_survive_local_name_collisions_in_both_editions() {
    let live = generated_live();
    let ir = generated_ir();

    for (source_name, source) in [("live", live.as_str()), ("ir", ir.as_str())] {
        for required in [
            "pub struct Vec",
            "pub struct str",
            "pub struct bool",
            "pub struct u8",
            "pub struct i64",
            "pub struct f64",
            "pub struct usize",
        ] {
            assert!(
                source.contains(required),
                "{source_name} generation lost Python class identity `{required}`:\n{source}"
            );
        }
        for required in [
            "items: &[::core::primitive::i64]",
            "text: &::core::primitive::str",
            "flag: ::core::primitive::bool",
            "raw: &[::core::primitive::u8]",
            "count: ::core::primitive::i64",
            "ratio: ::core::primitive::f64",
            "-> ::pyo3::PyResult<::std::vec::Vec<::core::primitive::i64>>",
        ] {
            assert!(
                source.contains(required),
                "{source_name} builtin annotation lost its precise Rust type `{required}`:\n{source}"
            );
        }
        assert!(
            source.contains("pub fn local_str") && source.contains("value: &str"),
            "{source_name} local `str` annotation lost its user class reference:\n{source}"
        );
    }

    for edition in ["2021", "2024"] {
        let mut consumer = bounded_consumer::OwnedTempDir::allocate(&format!(
            "generated_namespace_hygiene_{edition}"
        ))
        .unwrap();
        write_consumer(consumer.path(), edition, &live, &ir);
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["check", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"))
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_INCREMENTAL", "0");
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.status.success(),
            "generated namespace consumer failed in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
}
