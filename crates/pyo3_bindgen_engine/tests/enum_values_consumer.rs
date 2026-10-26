#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::capture::CaptureOptions;
use pyo3_bindgen_engine::selection::SelectionOptions;
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
};
use sha2::Digest;
use std::fs;
use std::process::Command;

#[path = "../test_support/bounded_consumer.rs"]
mod bounded_consumer;
#[path = "../test_support/python_fixture.rs"]
mod python_fixture;

const OWNER: &str = r#"import enum as _enum
if hasattr(_enum, "KEEP"):
    class Mode(_enum.IntFlag, boundary=_enum.KEEP):
        READ = 1
        READ_ALIAS = 1
        WRITE = 2
        BOTH = 3
else:
    class Mode(_enum.IntFlag):
        READ = 1
        READ_ALIAS = 1
        WRITE = 2
        BOTH = 3

class StrictMode(_enum.IntFlag):
    READ = 1
    WRITE = 2
    BOTH = 3
    @classmethod
    def _missing_(cls, value):
        raise ValueError("unknown flag bits are rejected")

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

class Unsigned(_enum.Enum):
    HIGH = 9223372036854775808
    @classmethod
    def _missing_(cls, value):
        if type(value) is int and value >= 0:
            item = object.__new__(cls)
            item._name_ = None
            item._value_ = value
            return item

class StaticMissing(_enum.Enum):
    KNOWN = 1
    @staticmethod
    def _missing_(value):
        return None

class Closed(_enum.Enum):
    ONLY = 0

if hasattr(_enum, "StrEnum"):
    class Label(_enum.StrEnum):
        START = "start"
        START_ALIAS = "start"
else:
    class Label(str, _enum.Enum):
        START = "start"
        START_ALIAS = "start"

if hasattr(_enum, "CONFORM"):
    class ConformMode(_enum.IntFlag, boundary=_enum.CONFORM):
        READ = 1
        WRITE = 2
    class EjectMode(_enum.IntFlag, boundary=_enum.EJECT):
        READ = 1
        WRITE = 2
"#;

const RUNTIME_BODY: &str = "
from typing import Dict, Set
from enum_values_owner import Mode as PublicMode
from enum_values_owner import StrictMode as PublicStrictMode
from enum_values_owner import Signed as PublicSigned
from enum_values_owner import Unsigned as PublicUnsigned
from enum_values_owner import StaticMissing as PublicStaticMissing
from enum_values_owner import Label as PublicLabel

def roundtrip_mode(value: PublicMode) -> PublicMode:
    return value

def roundtrip_strict(value: PublicStrictMode) -> PublicStrictMode:
    return value

def roundtrip_signed(value: PublicSigned) -> PublicSigned:
    return value

def roundtrip_unsigned(value: PublicUnsigned) -> PublicUnsigned:
    return value

def roundtrip_label(value: PublicLabel) -> PublicLabel:
    return value

def echo_set(values: Set[PublicMode]) -> Set[PublicMode]:
    return values

def echo_dict(values: Dict[PublicMode, int]) -> Dict[PublicMode, int]:
    return values

class Base:
    def inherited_set(self, values: Set[PublicMode]) -> Set[PublicMode]:
        return values

class Child(Base):
    pass
";

const CAPTURE_OWNER: &str = "import enum as _enum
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
class Unsigned(_enum.Enum):
    HIGH = 9223372036854775808
    @classmethod
    def _missing_(cls, value):
        if type(value) is int and value >= 0:
            item = object.__new__(cls)
            item._name_ = None
            item._value_ = value
            return item
";

fn runtime_source() -> String {
    format!(
        "import sys as _sys\nimport types as _types\n_owner = _types.ModuleType(\"enum_values_owner\")\nexec({OWNER:?}, _owner.__dict__)\n_sys.modules[\"enum_values_owner\"] = _owner\n{RUNTIME_BODY}"
    )
}

fn options() -> GenerationOptions {
    GenerationOptions::new()
        .with_flag_enum_values(true)
        .with_open_enum_values(true)
        .with_enum_alias_identity(true)
}

fn config() -> Config {
    Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn dependency_config() -> Config {
    Config::builder()
        .generate_dependencies(true)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn clear_python_modules(names: &[&str]) {
    use pyo3::types::PyAnyMethods;

    pyo3::Python::attach(|py| -> pyo3::PyResult<()> {
        let modules = py.import("sys")?.getattr("modules")?;
        for name in names {
            modules.call_method1("pop", (*name, py.None()))?;
        }
        Ok(())
    })
    .expect("clear cached Python fixture modules before source registration");
}

#[test]
fn static_missing_override_generates_open_integer_wrapper() {
    let generated = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_open_enum_values(true))
        .module_from_str(
            "import enum\nclass E(enum.Enum):\n    ONE = 1\n    @staticmethod\n    def _missing_(value):\n        return None\n",
            "static_missing_enum",
        )
        .expect("register static _missing_ enum")
        .generate_artifact_with_report()
        .expect("generate static _missing_ enum");
    assert!(
        generated.artifact.contents().contains("pub struct E"),
        "static _missing_ override must produce an open integer enum wrapper"
    );
}

fn generated_dependency_modes() -> (String, String, Vec<(String, String)>) {
    let runtime = runtime_source();
    let live = Codegen::new(dependency_config())
        .with_generation_options(options())
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register only imported enum API module")
        .generate_artifact_with_report()
        .expect("generate discovered enum dependencies");

    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let capture = Codegen::new(dependency_config())
        .with_generation_options(options())
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .expect("enable dependency enum capture")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register only captured enum API module")
        .capture()
        .expect("capture discovered enum dependencies");
    let envelope: serde_json::Value =
        serde_json::from_slice(capture.artifact().bytes()).expect("parse dependency capture");
    let records = envelope["extensions"]["pyo3_bindgen.enum_values"]["enums"]
        .as_array()
        .expect("captured discovered enum records");
    let enum_records = records
        .iter()
        .map(|record| {
            (
                record["path"]
                    .as_str()
                    .expect("enum metadata path")
                    .to_owned(),
                record["family"]
                    .as_str()
                    .expect("enum metadata family")
                    .to_owned(),
            )
        })
        .collect();
    let metadata =
        ExternalIrMetadata::from_envelope_json(capture.schema(), capture.artifact().bytes())
            .expect("read discovered enum capture metadata");
    let replay = Codegen::new(dependency_config())
        .with_generation_options(options())
        .with_external_ir_metadata(metadata)
        .expect("attach discovered enum metadata")
        .modules_from_ir(capture.schema().clone())
        .expect("register captured enum dependency IR")
        .generate_artifact_with_report()
        .expect("generate discovered enum replay");
    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    (
        live.artifact.contents().to_owned(),
        replay.artifact.contents().to_owned(),
        enum_records,
    )
}

fn generated_modes() -> (String, String, String) {
    let runtime = runtime_source();
    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let baseline = Codegen::new(config())
        .module_from_str(OWNER, "enum_values_owner")
        .expect("register baseline enum owner")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register baseline enum fixture")
        .generate_artifact_with_report()
        .expect("generate baseline enum bindings");
    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let disabled = Codegen::new(config())
        .with_generation_options(
            GenerationOptions::new()
                .with_flag_enum_values(false)
                .with_open_enum_values(false)
                .with_enum_alias_identity(false),
        )
        .module_from_str(OWNER, "enum_values_owner")
        .expect("register opt-out enum owner")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register opt-out enum fixture")
        .generate_artifact_with_report()
        .expect("generate opt-out enum bindings");
    assert_eq!(
        disabled.artifact.bytes(),
        baseline.artifact.bytes(),
        "disabling enum value options must preserve generated bindings"
    );
    assert_eq!(
        disabled.report.operation_id, baseline.report.operation_id,
        "disabling enum value options must preserve operation identity"
    );

    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let alias_identity = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_enum_alias_identity(true))
        .module_from_str(OWNER, "enum_values_owner")
        .expect("register alias-identity enum owner")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register alias-identity enum fixture")
        .generate_artifact_with_report()
        .expect("generate alias-identity enum bindings");

    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let live = Codegen::new(config())
        .with_generation_options(options())
        .module_from_str(OWNER, "enum_values_owner")
        .expect("register live enum owner")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register live enum fixture")
        .generate_artifact_with_report()
        .expect("generate live enum bindings");
    let baseline_source_hashes: Vec<_> = baseline
        .report
        .modules
        .iter()
        .map(|module| {
            (
                module.name.as_str(),
                module.input_hash.as_str(),
                module.source_hash.as_deref(),
            )
        })
        .collect();
    let alias_source_hashes: Vec<_> = alias_identity
        .report
        .modules
        .iter()
        .map(|module| {
            (
                module.name.as_str(),
                module.input_hash.as_str(),
                module.source_hash.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        alias_source_hashes, baseline_source_hashes,
        "enum alias identity options must not change source hashes"
    );
    assert_ne!(
        live.artifact.bytes(),
        baseline.artifact.bytes(),
        "enabled enum value options must change generated bindings"
    );
    // String annotations resolve imported aliases to their origin through the module
    // globals on every interpreter, so alias identity changes only the operation.
    assert_eq!(
        alias_identity.artifact.bytes(),
        baseline.artifact.bytes(),
        "alias identity tracking changes the report without changing Rust bindings"
    );
    assert_ne!(
        alias_identity.report.operation_id, baseline.report.operation_id,
        "alias identity tracking must change the operation identity"
    );
    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let capture = Codegen::new(config())
        .with_generation_options(options())
        .with_capture(CaptureOptions::default())
        .expect("enable enum metadata capture")
        .module_from_str(CAPTURE_OWNER, "enum_values_owner")
        .expect("register captured enum owner")
        .capture()
        .expect("capture enum fixture");
    assert!(
        capture.manifest().assessment().complete(),
        "the representative enum fixture must capture completely"
    );
    let metadata =
        ExternalIrMetadata::from_envelope_json(capture.schema(), capture.artifact().bytes())
            .expect("read captured enum metadata");
    assert_eq!(
        metadata.status(MetadataFamily::EnumValues),
        MetadataStatus::Recognized,
        "captured enum value metadata must be recognized for replay"
    );
    let replay = Codegen::new(config())
        .with_generation_options(options())
        .with_external_ir_metadata(metadata)
        .expect("attach captured enum facts before replay")
        .modules_from_ir(capture.schema().clone())
        .expect("register captured enum IR")
        .generate_artifact_with_report()
        .expect("generate captured enum replay");
    clear_python_modules(&["enum_values_owner", "enum_values_runtime"]);
    let selected = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new([
            "enum_values_runtime.echo_set",
            "enum_values_runtime.echo_dict",
            "enum_values_runtime.Child.inherited_set",
        ]))
        .expect("select alias-typed enum consumers")
        .module_from_str(OWNER, "enum_values_owner")
        .expect("register selected enum owner")
        .module_from_str(&runtime, "enum_values_runtime")
        .expect("register selected enum fixture")
        .generate_artifact_with_selection()
        .expect("generate selected enum bindings");
    (
        live.artifact.contents().to_owned(),
        replay.artifact.contents().to_owned(),
        selected.generated().artifact.contents().to_owned(),
    )
}

fn generated_open_string() -> String {
    let schema: pyo3_bindgen_engine::SchemaIr = serde_json::from_value(serde_json::json!({
        "modules": [{
            "name": "enum_values_external",
            "is_package": false,
            "enums": [{
                "name": "enum_values_external.Label",
                "kind": "Enum",
                "variants": [{"py_name": "START", "value_repr": "'start'"}],
                "aliases": [{"py_name": "START_ALIAS", "target_py_name": "START", "value_repr": "'start'"}],
                "is_open": true,
                "string_backed": true
            }]
        }]
    }))
    .expect("deserialize string-backed open enum schema");
    let schema_bytes = serde_json::to_vec(&schema).expect("serialize schema identity input");
    let envelope = serde_json::json!({
        "schema": schema,
        "extensions": {
            "pyo3_bindgen.enum_values": {
                "schema_identity": {
                    "algorithm": "pyo3_bindgen.schema_ir.serde_json",
                    "sha256": format!("{:x}", sha2::Sha256::digest(&schema_bytes)),
                    "bytes": schema_bytes.len()
                },
                "enums": [{
                    "path": "enum_values_external.Label",
                    "family": "open_string",
                    "storage": "string",
                    "members": [
                        {"name": "START", "value": "start", "alias_of": null},
                        {"name": "START_ALIAS", "value": "start", "alias_of": "START"}
                    ]
                }]
            }
        }
    });
    let metadata = ExternalIrMetadata::from_envelope_json(
        &schema,
        &serde_json::to_vec(&envelope).expect("serialize enum metadata envelope"),
    )
    .expect("validate string-backed open enum metadata");
    assert_eq!(
        metadata.status(MetadataFamily::EnumValues),
        MetadataStatus::Recognized
    );
    Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_open_enum_values(true))
        .with_external_ir_metadata(metadata)
        .expect("attach string enum metadata")
        .modules_from_ir(schema)
        .expect("register string enum IR")
        .generate_artifact_with_report()
        .expect("generate string enum transport")
        .artifact
        .contents()
        .to_owned()
}

#[test]
fn rich_enum_consumers_compile_and_execute_in_both_editions() {
    use pyo3::types::PyAnyMethods;

    let _fixture = python_fixture::isolate();
    let (dependency_live, dependency_replay, dependency_records) = generated_dependency_modes();
    for source in [&dependency_live, &dependency_replay] {
        assert!(source.contains("pub struct Mode"), "{source}");
        assert!(source.contains("pub struct Signed"), "{source}");
        assert!(source.contains("pub struct Unsigned"), "{source}");
        assert!(source.contains("pub struct StaticMissing"), "{source}");
        assert!(source.contains("pub enum Closed"), "{source}");
        assert!(source.contains("HashSet<"), "{source}");
    }
    for expected in [
        ("enum_values_owner.Mode", "flag_bits"),
        ("enum_values_owner.Signed", "open_integer"),
        ("enum_values_owner.Unsigned", "open_integer"),
        ("enum_values_owner.StaticMissing", "open_integer"),
    ] {
        assert!(
            dependency_records
                .iter()
                .any(|(path, family)| (path.as_str(), family.as_str()) == expected),
            "missing discovered enum record {expected:?}: {dependency_records:?}"
        );
    }
    let (live, replay, selected) = generated_modes();
    let open_string = generated_open_string();
    let boundary_policies = pyo3::Python::attach(|py| {
        py.import("enum")
            .expect("enum module")
            .hasattr("CONFORM")
            .expect("query enum boundary support")
    });
    assert!(live.contains("pub fn roundtrip_mode"), "{live}");
    assert!(live.contains("pub fn echo_set"), "{live}");
    assert!(live.contains("pub fn echo_dict"), "{live}");
    assert!(live.contains("fn inherited_set"), "{live}");
    assert!(replay.contains("pub struct Mode"), "{replay}");
    assert!(replay.contains("pub struct Signed"), "{replay}");
    assert!(replay.contains("pub struct Unsigned"), "{replay}");
    assert!(selected.contains("pub fn echo_set"), "{selected}");
    assert!(selected.contains("pub fn echo_dict"), "{selected}");
    assert!(selected.contains("fn inherited_set"), "{selected}");
    assert!(
        live.contains("pub enum Label"),
        "live StrEnum keeps its legacy mirror\n{live}"
    );
    if boundary_policies {
        assert!(live.contains("ConformMode"), "{live}");
        assert!(live.contains("EjectMode"), "{live}");
    }
    let mut consumer = r#"
mod arbitrary_outer {
    pub mod live { include!("live.rs"); }
    pub mod replay { include!("replay.rs"); }
    pub mod selected { include!("selected.rs"); }
    pub mod open_string { include!("open_string.rs"); }
}
use pyo3::prelude::*;

fn main() -> PyResult<()> {
    Python::attach(|py| {
        arbitrary_outer::live::enum_values_owner::pyo3_embed_python_source_code(py)?;
        arbitrary_outer::live::enum_values_runtime::pyo3_embed_python_source_code(py)?;
        exercise(py, "live")?;
        exercise_replay(py)?;
        exercise_selected(py)?;
        exercise_open_string(py)?;
        // BOUNDARY_FALLBACK_PROBES
        println!("PASS: rich enum live and capture/replay values, aliases, and imported identity");
        Ok(())
    })
}

fn exercise(py: Python<'_>, _which: &str) -> PyResult<()> {
    use arbitrary_outer::live::enum_values_owner::{Mode, Signed, StaticMissing, StrictMode, Unsigned};
    use arbitrary_outer::live::enum_values_runtime::BaseMethods as _;
    use std::collections::{HashMap, HashSet};

    let named = Mode::Read | Mode::Write;
    assert_eq!(named.value(), 3);
    let mut assigned = Mode::Read;
    assigned |= Mode::Write;
    assert_eq!(assigned, named);
    assigned &= Mode::Read;
    assert_eq!(assigned, Mode::Read);
    assigned ^= Mode::Write;
    assert_eq!(assigned, named);
    assert_eq!(Mode::from_py(&assigned.into_py(py)?)?.value(), 3);
    assert_eq!(Mode::ReadAlias, Mode::Read);
    let actual = named.into_py(py)?;
    assert!(actual.is_instance(py.import("enum_values_owner")?.getattr("Mode")?.as_any())?);
    assert_eq!(arbitrary_outer::live::enum_values_runtime::roundtrip_mode(py, &named)?.value(), 3);
    assert_eq!(Mode::from_py(&actual)?.value(), 3);
    assert_eq!(Mode::from_value(8).into_py(py)?.getattr("value")?.extract::<u64>()?, 8);

    assert!(
        Mode::from_value(8).into_py(py).is_ok(),
        "the fixture Mode must preserve unknown bits"
    );

    let signed = Signed::from_value(-17);
    assert_eq!(signed.value(), -17);
    assert_eq!(Signed::from_py(&signed.into_py(py)?)?.value(), -17);
    assert_eq!(arbitrary_outer::live::enum_values_runtime::roundtrip_signed(py, &signed)?.value(), -17);
    let unsigned = Unsigned::from_value(u64::MAX);
    assert_eq!(unsigned.value(), u64::MAX);
    assert_eq!(Unsigned::from_py(&unsigned.into_py(py)?)?.value(), u64::MAX);
    assert_eq!(arbitrary_outer::live::enum_values_runtime::roundtrip_unsigned(py, &unsigned)?.value(), u64::MAX);
    let static_missing = StaticMissing::from_value(2);
    let error = static_missing.into_py(py).expect_err("static _missing_ returns None");
    assert!(error.is_instance_of::<pyo3::exceptions::PyValueError>(py));
    let values = HashSet::from([Mode::Read, Mode::Write]);
    let echoed = arbitrary_outer::live::enum_values_runtime::echo_set(py, &values)?;
    assert_eq!(echoed, values);
    let map = HashMap::from([(Mode::ReadAlias, 9_i64)]);
    assert_eq!(arbitrary_outer::live::enum_values_runtime::echo_dict(py, &map)?, map);
    let py_child = py.import("enum_values_runtime")?.getattr("Child")?.call0()?;
    let child = arbitrary_outer::live::enum_values_runtime::Child::from_py_any(py_child)?;
    assert_eq!(child.inherited_set(py, &values)?, values);
    assert!(StrictMode::from_value(8).into_py(py).is_err());

    // Exact-class conversions reject bools, int subclasses, signed flags, and overflow.
    let mode_class = py.import("enum_values_owner")?.getattr("Mode")?;
    let mode_member = mode_class.getattr("READ")?;
    mode_member.setattr("_value_", true)?;
    assert!(Mode::from_py(&mode_member).is_err());
    mode_member.setattr("_value_", 1)?;
    let impostor = py.eval(c"type('IntLike', (int,), {})(1)", None, None)?;
    mode_member.setattr("_value_", &impostor)?;
    assert!(Mode::from_py(&mode_member).is_err());
    mode_member.setattr("_value_", -1)?;
    assert!(Mode::from_py(&mode_member).is_err());
    let flag_overflow = py.eval(c"2**64", None, None)?;
    mode_member.setattr("_value_", &flag_overflow)?;
    assert!(Mode::from_py(&mode_member).is_err());
    mode_member.setattr("_value_", 1)?;
    let signed_overflow = py.eval(c"2**63", None, None)?;
    let signed_overflow = py.import("enum_values_owner")?.getattr("Signed")?.call1((signed_overflow,))?;
    assert!(Signed::from_py(&signed_overflow).is_err());
    let unsigned_overflow = py.eval(c"2**64", None, None)?;
    let unsigned_overflow = py.import("enum_values_owner")?.getattr("Unsigned")?.call1((unsigned_overflow,))?;
    assert!(Unsigned::from_py(&unsigned_overflow).is_err());
    Ok(())
}

fn exercise_replay(py: Python<'_>) -> PyResult<()> {
    use arbitrary_outer::replay::enum_values_owner::{Mode, Signed, Unsigned};
    let named = Mode::Read | Mode::Write;
    let mut assigned = Mode::Read;
    assigned |= Mode::Write;
    assert_eq!(assigned, named);
    assigned &= Mode::Read;
    assert_eq!(assigned, Mode::Read);
    assigned ^= Mode::Write;
    assert_eq!(assigned, named);
    assert_eq!(Mode::from_py(&assigned.into_py(py)?)?.value(), 3);
    assert_eq!(Mode::from_py(&named.into_py(py)?)?.value(), 3);
    assert_eq!(Mode::ReadAlias, Mode::Read);
    assert!(Mode::from_value(8).into_py(py).is_ok());
    let signed = Signed::from_value(-17);
    assert_eq!(Signed::from_py(&signed.into_py(py)?)?.value(), -17);
    let unsigned = Unsigned::from_value(u64::MAX);
    assert_eq!(Unsigned::from_py(&unsigned.into_py(py)?)?.value(), u64::MAX);
    Ok(())
}

fn exercise_selected(py: Python<'_>) -> PyResult<()> {
    use arbitrary_outer::selected::enum_values_owner::Mode;
    use arbitrary_outer::selected::enum_values_runtime::BaseMethods as _;
    use std::collections::HashMap;
    let values = std::collections::HashSet::from([Mode::Read, Mode::Write]);
    assert_eq!(
        arbitrary_outer::selected::enum_values_runtime::echo_set(py, &values)?,
        values
    );
    let map = HashMap::from([(Mode::ReadAlias, 12_i64)]);
    assert_eq!(
        arbitrary_outer::selected::enum_values_runtime::echo_dict(py, &map)?,
        map
    );
    let py_child = py.import("enum_values_runtime")?.getattr("Child")?.call0()?;
    let child = arbitrary_outer::selected::enum_values_runtime::Child::from_py_any(py_child)?;
    assert_eq!(child.inherited_set(py, &values)?, values);
    Ok(())
}

fn exercise_open_string(py: Python<'_>) -> PyResult<()> {
    use arbitrary_outer::open_string::enum_values_external::Label;
    let unknown = Label::from_value("future-label".to_owned());
    assert_eq!(unknown.value(), "future-label");
    assert_eq!(Label::StartAlias, Label::Start);
    assert_eq!(unknown.clone().into_value(), "future-label");
    assert_eq!(Label::from_py(&unknown.clone().into_py(py)?)?.value(), "future-label");
    assert_eq!(unknown.into_py(py)?.extract::<String>()?, "future-label");
    Ok(())
}
"#
    .to_owned();
    if boundary_policies {
        consumer = consumer.replace(
            "// BOUNDARY_FALLBACK_PROBES",
            r#"
        let conform = arbitrary_outer::live::enum_values_owner::ConformMode::Read.into_py_any(py)?;
        assert!(conform.is_instance(py.import("enum_values_owner")?.getattr("ConformMode")?.as_any())?);
        let eject = arbitrary_outer::live::enum_values_owner::EjectMode::Read.into_py_any(py)?;
        assert!(eject.is_instance(py.import("enum_values_owner")?.getattr("EjectMode")?.as_any())?);
        let conform_runtime = py.import("enum_values_owner")?.getattr("ConformMode")?.call1((8,))?;
        assert_eq!(conform_runtime.getattr("value")?.extract::<u64>()?, 0);
        let eject_runtime = py.import("enum_values_owner")?.getattr("EjectMode")?.call1((8,))?;
        assert!(eject_runtime.is_instance_of::<pyo3::types::PyInt>());
"#,
        );
    } else {
        consumer = consumer.replace("// BOUNDARY_FALLBACK_PROBES", "");
    }
    run_consumer(&live, &replay, &selected, &open_string, &consumer);
}

fn run_consumer(live: &str, replay: &str, selected: &str, open_string: &str, main: &str) {
    let mut consumer = bounded_consumer::OwnedTempDir::allocate("enum_values_runtime").unwrap();
    fs::create_dir(consumer.path().join("src")).unwrap();
    fs::write(consumer.path().join("src/live.rs"), live).unwrap();
    fs::write(consumer.path().join("src/replay.rs"), replay).unwrap();
    fs::write(consumer.path().join("src/selected.rs"), selected).unwrap();
    fs::write(consumer.path().join("src/open_string.rs"), open_string).unwrap();
    fs::write(consumer.path().join("src/main.rs"), main).unwrap();
    for edition in ["2021", "2024"] {
        fs::write(
            consumer.path().join("Cargo.toml"),
            format!(
                "[package]\nname = \"enum_values_consumer\"\nversion = \"0.0.0\"\nedition = \"{edition}\"\nrust-version = \"1.85\"\npublish = false\n[workspace]\n[dependencies]\npyo3 = {{ version = \"={}\", default-features = false, features = [\"auto-initialize\"] }}\n",
                env!("PYO3_BINDGEN_PYO3_VERSION")
            ),
        )
        .unwrap();
        let mut command =
            Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
        command
            .args(["run", "--offline", "--quiet"])
            .current_dir(consumer.path())
            .env("CARGO_TARGET_DIR", consumer.path().join("target"));
        let output = consumer
            .run(&mut command, bounded_consumer::cargo_command_timeout())
            .unwrap_or_else(|error| panic!("enum values consumer command failed: {error}"));
        assert!(
            output.status.success(),
            "edition-{edition} enum values consumer failed:\n{}\n{}\n\n--- live generated bindings ---\n{live}\n\n--- replay generated bindings ---\n{replay}",
            output.stdout,
            output.stderr
        );
        assert!(
            output
                .stdout
                .contains("PASS: rich enum live and capture/replay"),
            "edition-{edition} consumer exited without runtime assertions:\n{}\n{}",
            output.stdout,
            output.stderr
        );
    }
}
