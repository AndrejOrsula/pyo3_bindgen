use pyo3_bindgen_engine::analysis::{
    AnalysisOutputOptions, AnalyzedEnumFamily, AnalyzedEnumOutcome, AnalyzedEnumReason,
    PositionKind, RustScope,
};
use pyo3_bindgen_engine::selection::{SelectionOptions, SelectionOutputOptions};
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use serde_json::Value;

const OWNER: &str = "import enum as _enum

class Mode(_enum.IntFlag):
    READ = 1
    READ_ALIAS = 1
    WRITE = 2
    BOTH = 3

class Status(_enum.Enum):
    NEGATIVE = -1
    ZERO = 0
    @classmethod
    def _missing_(cls, value):
        if type(value) is int:
            item = object.__new__(cls)
            item._name_ = None
            item._value_ = value
            return item
";

const RUNTIME_BODY: &str = "
from typing import Set
from enum_analysis_owner import Mode as PublicMode
from enum_analysis_owner import Status as PublicStatus

def roundtrip(value: PublicMode) -> PublicMode:
    return value

def echo_set(values: Set[PublicMode]) -> Set[PublicMode]:
    return values

def status_roundtrip(value: PublicStatus) -> PublicStatus:
    return value

class Base:
    def inherited_set(self, values: Set[PublicMode]) -> Set[PublicMode]:
        return values
    @property
    def mode(self) -> PublicMode:
        return PublicMode.READ

class Child(Base):
    pass
";

/// Registers the owner only when no embedded owner exists: embedded source refuses to
/// reuse a `sys.modules` entry without its matching marker.
fn runtime_source() -> String {
    format!(
        "import sys as _sys\nimport types as _types\nif \"enum_analysis_owner\" not in _sys.modules:\n    _owner = _types.ModuleType(\"enum_analysis_owner\")\n    exec({OWNER:?}, _owner.__dict__)\n    _sys.modules[\"enum_analysis_owner\"] = _owner\n{RUNTIME_BODY}"
    )
}

fn config() -> Config {
    Config::builder()
        .generate_dependencies(false)
        .traverse_submodules(false)
        .generate_provenance(false)
        .build()
}

fn options() -> GenerationOptions {
    GenerationOptions::new()
        .with_flag_enum_values(true)
        .with_open_enum_values(true)
        .with_enum_alias_identity(true)
}

#[test]
fn selected_enum_analysis_records_final_mappings_and_imported_inherited_aliases() {
    let output = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new([
            "enum_analysis_runtime.roundtrip",
            "enum_analysis_runtime.echo_set",
            "enum_analysis_runtime.status_roundtrip",
            "enum_analysis_runtime.Child.inherited_set",
        ]))
        .unwrap()
        .module_from_str(OWNER, "enum_analysis_owner")
        .unwrap()
        .module_from_str(&runtime_source(), "enum_analysis_runtime")
        .unwrap()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_analysis(AnalysisOutputOptions::default()),
        )
        .unwrap();

    let analysis = output.analysis().expect("selection analysis is retained");
    let flag = analysis
        .enum_mappings()
        .expect("enum-value family has declaration decisions")
        .iter()
        .find(|mapping| mapping.symbol() == "enum_analysis_owner.Mode")
        .expect("selected flag definition has a mapping row");
    assert_eq!(
        flag.family(),
        AnalyzedEnumFamily::FlagBits,
        "flag mapping: {flag:?}"
    );
    assert_eq!(
        flag.outcome(),
        AnalyzedEnumOutcome::Mapped,
        "flag mapping: {flag:?}"
    );
    assert_eq!(
        flag.reason(),
        AnalyzedEnumReason::Mapped,
        "flag mapping: {flag:?}"
    );
    assert!(flag.rust_locations().iter().any(|location| {
        location.bound_symbol() == "enum_analysis_owner.Mode" && location.member() == "Mode"
    }));
    assert!(
        flag.rust_locations()
            .iter()
            .any(|location| location.member() == "ReadAlias")
    );

    let status = analysis
        .enum_mappings()
        .unwrap()
        .iter()
        .find(|mapping| mapping.symbol() == "enum_analysis_owner.Status")
        .expect("selected open integer definition has a mapping row");
    assert_eq!(
        status.family(),
        AnalyzedEnumFamily::OpenInteger,
        "status mapping: {status:?}"
    );
    assert_eq!(
        status.outcome(),
        AnalyzedEnumOutcome::Mapped,
        "status mapping: {status:?}"
    );

    let inherited = analysis
        .positions()
        .iter()
        .find(|position| {
            position.identity().symbol() == "enum_analysis_runtime.Base.inherited_set"
                && matches!(
                    position.identity().kind(),
                    PositionKind::Parameter { ordinal: 1 }
                )
        })
        .expect("selected inherited parameter has a source position");
    let reference = inherited.mappings()[0]
        .enum_references()
        .iter()
        .find(|reference| reference.symbol() == "enum_analysis_owner.Mode")
        .expect("the actual resolved alias points to its canonical owner");
    // CPython 3.10 evaluates annotations eagerly and erases the imported spelling;
    // newer string-annotation runtimes retain the local lookup address.
    assert!(matches!(
        reference.bound_symbol(),
        "enum_analysis_runtime.PublicMode" | "enum_analysis_owner.Mode"
    ));
    assert_eq!(reference.path(), &[0], "enum reference: {reference:?}");
    let location = inherited.mappings()[0]
        .locations()
        .iter()
        .find(|location| location.member() == "inherited_set")
        .expect("inherited method mapping has an emitted Rust location");
    assert!(matches!(
        location.scope(),
        RustScope::Inherent { class, delegate }
            if class == "Base" && delegate.as_deref() == Some("BaseMethods")
    ));

    let sidecar = output
        .analysis_artifact()
        .expect("analysis sidecar is present");
    let document: Value = serde_json::from_slice(sidecar.bytes()).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../schemas/analysis.json")).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(
        validator.is_valid(&document),
        "invalid analysis: {document}"
    );
    assert_eq!(
        document["options"]["type_families"]["flag_enum_values"], 1,
        "analysis: {document}"
    );
    assert_eq!(
        document["options"]["type_families"]["open_enum_values"], 1,
        "analysis: {document}"
    );
    assert_eq!(
        document["options"]["type_families"]["enum_alias_identity"],
        1
    );
    assert!(document["enum_mappings"].is_array(), "analysis: {document}");

    let caller_only = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new(["enum_analysis_runtime.roundtrip"]))
        .unwrap()
        .module_from_str(OWNER, "enum_analysis_owner")
        .unwrap()
        .module_from_str(&runtime_source(), "enum_analysis_runtime")
        .unwrap()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_analysis(AnalysisOutputOptions::default()),
        )
        .unwrap();
    let caller_analysis = caller_only
        .analysis()
        .expect("caller-only selection keeps analysis");
    assert!(
        caller_analysis
            .enum_mappings()
            .unwrap()
            .iter()
            .any(|mapping| {
                mapping.symbol() == "enum_analysis_owner.Mode"
                    && mapping.family() == AnalyzedEnumFamily::FlagBits
            })
    );
    assert!(caller_analysis.positions().iter().any(|position| {
        position.identity().symbol() == "enum_analysis_runtime.roundtrip"
            && position.mappings().iter().any(|mapping| {
                mapping
                    .enum_references()
                    .iter()
                    .any(|reference| reference.symbol() == "enum_analysis_owner.Mode")
            })
    }));
}

#[test]
fn live_flag_outside_u64_records_its_class_fallback() {
    const WIDE: &str = "import enum as _enum

class Wide(_enum.IntFlag):
    LOW = 1
    HIGH = 1 << 70

def roundtrip(value: Wide) -> Wide:
    return value
";
    let output = Codegen::new(config())
        .with_generation_options(options())
        .with_selection(SelectionOptions::new(["enum_analysis_wide.roundtrip"]))
        .unwrap()
        .module_from_str(WIDE, "enum_analysis_wide")
        .unwrap()
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default().with_analysis(AnalysisOutputOptions::default()),
        )
        .unwrap();

    let analysis = output.analysis().expect("selection analysis is retained");
    let wide = analysis
        .enum_mappings()
        .expect("enum-value family has declaration decisions")
        .iter()
        .find(|mapping| mapping.symbol() == "enum_analysis_wide.Wide")
        .expect("a flag that falls back to a class still has a mapping row");
    assert_eq!(wide.family(), AnalyzedEnumFamily::FlagBits, "{wide:?}");
    assert_eq!(wide.outcome(), AnalyzedEnumOutcome::Fallback, "{wide:?}");
    assert_eq!(
        wide.reason(),
        AnalyzedEnumReason::UnsupportedValue,
        "{wide:?}"
    );
}
