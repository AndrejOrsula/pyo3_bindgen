#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use std::fs;
use std::path::Path;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;

const SOURCE: &str = r#"
import builtins
import enum
import typing

class bool: pass
class str: pass
class i64: pass
class u64: pass

class Mode(enum.Enum):
    FIRST = "first"

class OpenMode(enum.Enum):
    FIRST = 1
    @classmethod
    def _missing_(cls, value):
        if type(value) is builtins.int:
            member = object.__new__(cls)
            member._name_ = None
            member._value_ = value
            return member

class OpenUnsigned(enum.Enum):
    HIGH = 9223372036854775808
    @classmethod
    def _missing_(cls, value):
        if type(value) is builtins.int and value >= 0:
            member = object.__new__(cls)
            member._name_ = None
            member._value_ = value
            return member

def Ok(): return None
def Err(): return None
def Some(): return None

async def async_flag(value: builtins.bool) -> builtins.bool:
    return value

def literal_flag(value: typing.Literal[True, 1]) -> typing.Literal[True, 1]:
    return value
"#;

fn generated() -> String {
    let options = GenerationOptions::new()
        .with_async_adapters(true)
        .with_literal_unions(true)
        .with_open_enum_values(true);
    let tokens = Codegen::new(Config {
        generate_dependencies: false,
        generate_provenance: false,
        traverse_submodules: false,
        ..Config::default()
    })
    .with_generation_options(options)
    .module_from_str(SOURCE, "support_hygiene")
    .expect("trusted support namespace fixture should load")
    .generate()
    .expect("support namespace fixture should generate");
    prettyplease::unparse(&syn::parse2(tokens).expect("generated tokens should parse"))
}

fn write_consumer(directory: &Path, edition: &str, bindings: &str) {
    fs::create_dir(directory.join("src")).unwrap();
    fs::write(directory.join("src/bindings.rs"), bindings).unwrap();
    fs::write(
        directory.join("src/lib.rs"),
        r#"
mod nested { include!("bindings.rs"); }
"#,
    )
    .unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        directory.join("Cargo.toml"),
        format!(
            "[package]\nname = \"generated_support_hygiene_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
}

const CLOSED_FLAG_COLLISION_SOURCE: &str = "
import enum

class bool: pass
class u64: pass

class Permissions(enum.Flag):
    R = 1
    W = 2
    X = 4

class Mode(enum.IntFlag):
    A = 1
    B = 2
";

fn generate_closed_flag_collision() -> String {
    let tokens = Codegen::new(Config {
        generate_dependencies: false,
        generate_provenance: false,
        traverse_submodules: false,
        ..Config::default()
    })
    .module_from_str(CLOSED_FLAG_COLLISION_SOURCE, "flag_collision")
    .expect("closed flag collision fixture should load")
    .generate()
    .expect("closed flag collision fixture should generate");
    prettyplease::unparse(&syn::parse2(tokens).expect("generated flag tokens should parse"))
}

fn write_flag_collision_consumer(directory: &Path, edition: &str, bindings: &str) {
    fs::create_dir(directory.join("src")).unwrap();
    fs::write(directory.join("src/bindings.rs"), bindings).unwrap();
    let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
    fs::write(
        directory.join("Cargo.toml"),
        format!(
            "[package]\nname = \"generated_flag_collision_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\n"
        ),
    )
    .unwrap();
    fs::write(
        directory.join("src/lib.rs"),
        r#"
mod nested { include!("bindings.rs"); }

#[cfg(test)]
mod tests {
    use pyo3::IntoPyObject;
    use pyo3::types::PyAnyMethods;

    #[test]
    fn closed_flags_survive_local_bool_and_u64_collisions() -> pyo3::PyResult<()> {
        use crate::nested::flag_collision::{Mode, Permissions};

        pyo3::Python::attach(|py| {
            crate::nested::flag_collision::pyo3_embed_python_source_code(py)?;

            let combined = Permissions::R | Permissions::W;
            assert_eq!(combined.value(), 3);
            let mut assigned = Permissions::R;
            assigned |= Permissions::W;
            assert_eq!(assigned, combined);
            assigned &= Permissions::R;
            assert_eq!(assigned, Permissions::R);
            assigned ^= Permissions::W;
            assert_eq!(assigned, combined);
            assert!(combined.contains(Permissions::R));
            assert!(!combined.contains(Permissions::X));
            assert!(!combined.is_empty());
            assert!((Permissions::R & Permissions::W).is_empty());
            assert_eq!(Permissions::R ^ (Permissions::R | Permissions::W), Permissions::W);
            let py_combined = combined.into_pyobject(py)?.into_any();
            assert_eq!(py_combined.extract::<Permissions>()?, combined);

            let mode = Mode::A | Mode::B;
            assert_eq!(mode.value(), 3);
            let mut assigned_mode = Mode::A;
            assigned_mode |= Mode::B;
            assert_eq!(assigned_mode, mode);
            assigned_mode &= Mode::A;
            assert_eq!(assigned_mode, Mode::A);
            assigned_mode ^= Mode::B;
            assert_eq!(assigned_mode, mode);
            assert!(mode.contains(Mode::A));
            assert!(!mode.is_empty());
            let py_mode = mode.into_pyobject(py)?.into_any();
            assert_eq!(py_mode.extract::<Mode>()?, mode);
            println!("closed flag runtime assertions passed");
            Ok(())
        })
    }
}
"#,
    )
    .unwrap();
}

#[test]
fn closed_flag_mirrors_survive_local_primitive_collisions_in_both_editions() {
    let bindings = generate_closed_flag_collision();
    for edition in ["2021", "2024"] {
        let mut consumer = bounded_consumer::OwnedTempDir::allocate(&format!(
            "generated_flag_collision_{edition}"
        ))
        .unwrap();
        write_flag_collision_consumer(consumer.path(), edition, &bindings);
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["test", "--offline", "--message-format=json"])
            .args(["--", "--nocapture"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"))
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_PROFILE_TEST_DEBUG", "0")
            .env("CARGO_INCREMENTAL", "0");
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.stdout.contains("generated_flag_collision_consumer")
                && result.stdout.contains("\"reason\":\"compiler-artifact\""),
            "Cargo did not report compiling the generated flag consumer in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(
            result.status.success(),
            "generated flag consumer failed in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(
            result
                .stdout
                .contains("closed flag runtime assertions passed")
                || result
                    .stderr
                    .contains("closed flag runtime assertions passed"),
            "generated flag consumer did not execute the runtime assertions in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
}

#[cfg(feature = "numpy")]
#[test]
fn typed_numpy_scalar_survives_local_primitive_collision() {
    let schema = serde_json::from_str(r#"{"modules":[{"name":"numpy_hygiene",
        "is_package":false,
        "classes":[{"name":"numpy_hygiene.i64","base_classes":[],"methods":[],"properties":[]}],
        "functions":[{"name":"numpy_hygiene.echo","kind":"Function","params":[
            {"name":"value","kind":"PositionalOrKeyword",
             "annotation":"numpy.ndarray[tuple[int], numpy.dtype[numpy.int64]]","has_default":false}],
            "return_type":"numpy.ndarray[tuple[int], numpy.dtype[numpy.int64]]"}],
        "properties":[],"submodules":[],"prelude":[],"imports":[],"type_vars":[]}]}"#)
    .expect("typed NumPy external IR fixture should parse");
    let tokens = Codegen::new(Config {
        generate_provenance: false,
        ..Config::default()
    })
    .with_generation_options(GenerationOptions::new().with_typed_numpy(true))
    .modules_from_ir(schema)
    .expect("register typed NumPy fixture")
    .generate()
    .expect("generate typed NumPy fixture");
    let bindings = prettyplease::unparse(
        &syn::parse2(tokens).expect("typed NumPy generated tokens should parse as Rust"),
    );
    for edition in ["2021", "2024"] {
        let mut consumer = bounded_consumer::OwnedTempDir::allocate(&format!(
            "generated_numpy_support_hygiene_{edition}"
        ))
        .unwrap();
        fs::create_dir(consumer.path().join("src")).unwrap();
        fs::write(consumer.path().join("src/bindings.rs"), &bindings).unwrap();
        fs::write(
            consumer.path().join("src/lib.rs"),
            "mod nested { include!(\"bindings.rs\"); }\n",
        )
        .unwrap();
        let pyo3_version = env!("PYO3_BINDGEN_PYO3_VERSION");
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"generated_numpy_support_hygiene\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"={pyo3_version}\", features = [\"auto-initialize\"] }}\nnumpy = \"0.30\"\n"
            ),
        )
        .unwrap();
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["check", "--offline", "--message-format=json"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"))
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_INCREMENTAL", "0");
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.stdout.contains("generated_numpy_support_hygiene")
                && result.stdout.contains("\"reason\":\"compiler-artifact\""),
            "Cargo did not report compiling the generated NumPy consumer:\n{}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(
            result.status.success(),
            "generated NumPy consumer failed in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }
    assert!(bindings.contains("pub struct i64"), "{bindings}");
    assert!(
        bindings.contains("::numpy::PyArray1<::core::primitive::i64>"),
        "{bindings}"
    );
}

#[test]
fn optional_support_helpers_survive_user_item_collisions_in_both_editions() {
    let bindings = generated();
    for edition in ["2021", "2024"] {
        let mut consumer = bounded_consumer::OwnedTempDir::allocate(&format!(
            "generated_support_hygiene_{edition}"
        ))
        .unwrap();
        write_consumer(consumer.path(), edition, &bindings);
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["check", "--offline", "--message-format=json"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"))
            .env("CARGO_BUILD_JOBS", "2")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_INCREMENTAL", "0");
        let result = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap();
        assert!(
            result.stdout.contains("generated_support_hygiene_consumer")
                && result.stdout.contains("\"reason\":\"compiler-artifact\""),
            "Cargo did not report compiling the generated support consumer:\n{}\n{}",
            result.stdout,
            result.stderr
        );
        assert!(
            result.status.success(),
            "generated support consumer failed in edition {edition}:\n{}\n{}",
            result.stdout,
            result.stderr
        );
    }

    for expected in [
        "pub struct bool",
        "pub struct str",
        "pub struct i64",
        "pub struct u64",
        "pub fn Ok",
        "pub fn Err",
        "pub fn Some",
        "::core::primitive::bool",
        "::core::primitive::i64",
        "::core::primitive::u64",
        "::core::primitive::str",
        "::core::result::Result::Ok",
        "::core::result::Result::Err",
        "::core::option::Option::Some",
    ] {
        assert!(
            bindings.contains(expected),
            "generated support helper omitted `{expected}`:\n{bindings}"
        );
    }
}
