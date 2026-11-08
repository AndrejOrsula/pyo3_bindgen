#![allow(clippy::unwrap_used)]
use pyo3_bindgen_engine::capture::{CaptureFailureKind, CaptureLossReason, CaptureOptions};
use pyo3_bindgen_engine::{
    Codegen, Config, ExternalIrMetadata, GenerationOptions, MetadataFamily, MetadataStatus,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SOURCE: &str = r#"import enum

class Bits(enum.IntFlag):
    READ = 1
    READ_ALIAS = 1
    WRITE = 2
    BOTH = 3

class Open(enum.Enum):
    NEGATIVE = -2
    NEGATIVE_ALIAS = -2
    ZERO = 0
    POSITIVE = 7
    @classmethod
    def _missing_(cls, value):
        return None

if hasattr(enum, "StrEnum"):
    class Label(enum.StrEnum):
        START = "start"
else:
    class Label(str, enum.Enum):
        START = "start"
"#;

fn config() -> Config {
    Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn enum_options() -> GenerationOptions {
    GenerationOptions::new()
        .with_flag_enum_values(true)
        .with_open_enum_values(true)
}

fn capture(options: GenerationOptions) -> pyo3_bindgen_engine::capture::CaptureOutput {
    Codegen::new(config())
        .with_generation_options(options)
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(SOURCE, "enum_value_capture")
        .unwrap()
        .capture()
        .unwrap()
}

fn capture_imported_alias(
    options: GenerationOptions,
) -> pyo3_bindgen_engine::capture::CaptureOutput {
    const OWNER: &str = "import enum\nclass Mode(enum.IntFlag):\n    READ = 1\n    WRITE = 2\n";
    let runtime = "from typing import Dict, Set\nfrom enum_alias_owner import Mode as PublicMode\n\ndef echo_set(values: Set[PublicMode]) -> Set[PublicMode]:\n    return values\n\ndef echo_dict(values: Dict[PublicMode, int]) -> Dict[PublicMode, int]:\n    return values\n";
    Codegen::new(config())
        .with_generation_options(options)
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(OWNER, "enum_alias_owner")
        .unwrap()
        .module_from_str(runtime, "enum_alias_runtime")
        .unwrap()
        .capture()
        .unwrap()
}

fn enum_values_oracle() -> jsonschema::Validator {
    jsonschema::validator_for(
        &serde_json::from_str(include_str!("../../../schemas/enum_values.json")).unwrap(),
    )
    .unwrap()
}

fn capture_oracle() -> jsonschema::Validator {
    let base = "https://github.com/AndrejOrsula/pyo3_bindgen/schemas/";
    let registry = jsonschema::Registry::new()
        .add(
            format!("{base}schema_ir.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/schema_ir.json")).unwrap(),
        )
        .unwrap()
        .add(
            format!("{base}analysis.json"),
            serde_json::from_str::<Value>(include_str!("../../../schemas/analysis.json")).unwrap(),
        )
        .unwrap()
        .prepare()
        .unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(
            &serde_json::from_str::<Value>(include_str!("../../../schemas/capture.json")).unwrap(),
        )
        .unwrap()
}

#[test]
fn live_enum_values_capture_matches_schema_identity_and_replays_with_independent_opt_in() {
    let captured = capture(enum_options());
    assert!(
        captured
            .manifest()
            .assessment()
            .losses()
            .iter()
            .all(
                |loss| !["enum_value_capture.Bits", "enum_value_capture.Open"]
                    .contains(&loss.symbol())
            )
    );
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
    capture_oracle().validate(&envelope).unwrap();
    let metadata = &envelope["extensions"]["pyo3_bindgen.enum_values"];
    enum_values_oracle().validate(metadata).unwrap();

    let schema_bytes = serde_json::to_vec(captured.schema()).unwrap();
    assert_eq!(
        metadata["schema_identity"]["bytes"],
        json!(schema_bytes.len())
    );
    assert_eq!(
        metadata["schema_identity"]["sha256"],
        json!(format!("{:x}", Sha256::digest(&schema_bytes)))
    );
    let records = metadata["enums"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["path"], "enum_value_capture.Bits");
    assert_eq!(records[0]["family"], "flag_bits");
    assert_eq!(records[0]["storage"], "u64");
    assert_eq!(records[0]["members"][1]["alias_of"], "READ");
    assert_eq!(records[0]["members"][1]["value"], "1");
    assert_eq!(records[1]["path"], "enum_value_capture.Open");
    assert_eq!(records[1]["family"], "open_integer");
    assert_eq!(records[1]["storage"], "i64");
    assert_eq!(records[1]["members"][0]["value"], "-2");
    assert_eq!(records[1]["members"][1]["alias_of"], "NEGATIVE");

    let module = &captured.schema().modules[0];
    let bits = module
        .enums
        .iter()
        .find(|item| item.name.ends_with(".Bits"))
        .unwrap();
    assert!(bits.is_flag);
    assert!(!bits.is_open);
    let open = module
        .enums
        .iter()
        .find(|item| item.name.ends_with(".Open"))
        .unwrap();
    assert!(!open.is_flag);
    assert!(open.is_open);
    let label = module
        .enums
        .iter()
        .find(|item| item.name.ends_with(".Label"))
        .unwrap();
    assert!(!label.is_open);
    assert!(!label.string_backed);

    let metadata =
        ExternalIrMetadata::from_envelope_json(captured.schema(), captured.artifact().bytes())
            .unwrap();
    assert_eq!(
        metadata.status(MetadataFamily::EnumValues),
        MetadataStatus::Recognized
    );
    let unopted = Codegen::new(config())
        .with_external_ir_metadata(metadata.clone())
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate_artifact_with_report();
    assert!(
        unopted.is_err(),
        "capture metadata must not enable replay policy"
    );
    let replay = Codegen::new(config())
        .with_generation_options(enum_options())
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    assert!(replay.artifact.contents().contains("pub struct Bits"));
    assert!(replay.artifact.contents().contains("pub struct Open"));
}

#[test]
fn disabled_or_late_enum_capture_options_preserve_default_bytes_and_timing_guard() {
    let default = capture(GenerationOptions::new());
    let disabled = capture(
        GenerationOptions::new()
            .with_flag_enum_values(false)
            .with_open_enum_values(false),
    );
    assert_eq!(default.artifact().bytes(), disabled.artifact().bytes());
    assert_eq!(default.raw_sha256(), disabled.raw_sha256());

    let failure = Codegen::new(config())
        .with_generation_options(enum_options())
        .with_capture(CaptureOptions::default())
        .unwrap()
        .module_from_str(SOURCE, "enum_value_late")
        .unwrap()
        .with_generation_options(GenerationOptions::new())
        .capture()
        .unwrap_err();
    assert_eq!(failure.kind(), CaptureFailureKind::Engine);
}

#[test]
fn unsupported_requested_open_values_remain_a_capture_loss() {
    let source = "import enum\nclass Values(enum.Enum):\n    VALID = 1\n    INVALID = 'two'\n    @classmethod\n    def _missing_(cls, value):\n        return None\n";
    let failure = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_open_enum_values(true))
        .with_capture(CaptureOptions::default())
        .unwrap()
        .module_from_str(source, "enum_value_loss")
        .unwrap()
        .capture()
        .unwrap_err();
    assert_eq!(failure.kind(), CaptureFailureKind::Incomplete);
    assert!(
        failure
            .assessment()
            .unwrap()
            .losses()
            .iter()
            .any(|loss| loss.symbol() == "enum_value_loss.Values"
                && loss.reason() == CaptureLossReason::MissingObservation),
        "{:?}",
        failure.assessment().unwrap().losses()
    );
}

#[test]
fn imported_enum_alias_annotations_survive_capture_only_with_alias_identity_opt_in() {
    let options = enum_options().with_enum_alias_identity(true);
    let captured = capture_imported_alias(options.clone());
    let runtime = captured
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "enum_alias_runtime")
        .unwrap();
    let echo_set = runtime
        .functions
        .iter()
        .find(|function| function.name.ends_with(".echo_set"))
        .unwrap();
    assert_eq!(
        echo_set.params[0].annotation,
        "builtins.set[enum_alias_runtime.PublicMode]"
    );
    assert_eq!(
        echo_set.return_type,
        "builtins.set[enum_alias_runtime.PublicMode]"
    );
    let echo_dict = runtime
        .functions
        .iter()
        .find(|function| function.name.ends_with(".echo_dict"))
        .unwrap();
    assert_eq!(
        echo_dict.params[0].annotation,
        "builtins.dict[enum_alias_runtime.PublicMode, builtins.int]"
    );
    assert_eq!(
        echo_dict.return_type,
        "builtins.dict[enum_alias_runtime.PublicMode, builtins.int]"
    );
    assert!(runtime.imports.iter().any(|import| {
        import.origin == "enum_alias_owner.Mode" && import.target == "enum_alias_runtime.PublicMode"
    }));

    let metadata =
        ExternalIrMetadata::from_envelope_json(captured.schema(), captured.artifact().bytes())
            .unwrap();
    let replay = Codegen::new(config())
        .with_generation_options(options)
        .with_external_ir_metadata(metadata)
        .unwrap()
        .modules_from_ir(captured.schema().clone())
        .unwrap()
        .generate_artifact_with_report()
        .unwrap();
    let source = replay.artifact.contents();
    assert!(source.contains("pub fn echo_set"), "{source}");
    assert!(source.contains("pub fn echo_dict"), "{source}");
    assert!(
        source.contains("pub use super::enum_alias_owner::Mode as PublicMode;"),
        "{source}"
    );
    assert!(source.contains("HashSet<PublicMode>"), "{source}");
    assert!(
        source.contains("HashMap<PublicMode, ::core::primitive::i64>"),
        "{source}"
    );

    let without_alias_identity = capture_imported_alias(enum_options());
    let runtime = without_alias_identity
        .schema()
        .modules
        .iter()
        .find(|module| module.name == "enum_alias_runtime")
        .unwrap();
    let echo_set = runtime
        .functions
        .iter()
        .find(|function| function.name.ends_with(".echo_set"))
        .unwrap();
    assert_eq!(echo_set.params[0].annotation, "typing.Any");
    assert!(
        without_alias_identity
            .manifest()
            .assessment()
            .losses()
            .iter()
            .any(|loss| loss.symbol() == "enum_alias_runtime.echo_set")
    );
}

#[test]
fn unsupported_flag_boundaries_keep_the_existing_flag_loss_and_omit_rich_facts() {
    let source = "import enum\nif hasattr(enum, 'CONFORM'):\n    class Values(enum.IntFlag, boundary=enum.CONFORM):\n        READ = 1\n        WRITE = 2\nelse:\n    class Values(enum.IntFlag):\n        READ = 1\n        WRITE = 2\n";
    let captured = Codegen::new(config())
        .with_generation_options(GenerationOptions::new().with_flag_enum_values(true))
        .with_capture(CaptureOptions::default().with_allow_partial(true))
        .unwrap()
        .module_from_str(source, "enum_value_boundary")
        .unwrap()
        .capture()
        .unwrap();
    let envelope: Value = serde_json::from_slice(captured.artifact().bytes()).unwrap();
    let record_paths = envelope["extensions"]["pyo3_bindgen.enum_values"]["enums"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["path"].as_str())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let represented = record_paths.contains(&"enum_value_boundary.Values");
    let lost = captured
        .manifest()
        .assessment()
        .losses()
        .iter()
        .any(|loss| loss.symbol() == "enum_value_boundary.Values");
    assert_ne!(
        represented, lost,
        "unsupported flag boundary must be represented or recorded as a loss; paths={record_paths:?}, lost={lost}"
    );
}
