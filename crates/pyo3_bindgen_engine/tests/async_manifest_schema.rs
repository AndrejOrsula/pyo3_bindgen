use pyo3_bindgen_engine::analysis::AnalysisOutputOptions;
use pyo3_bindgen_engine::comparison::{ComparisonOptions, Manifest};
use pyo3_bindgen_engine::selection::{ReferencedTypes, SelectionOptions, SelectionOutputOptions};
use pyo3_bindgen_engine::{Codegen, Config, GenerationOptions};
use serde_json::{Value, json};

const SOURCE: &str = "
class Item:
    pass

async def fetch(value: Item) -> Item:
    return value
";

fn codegen(async_adapters: bool, explicit_none: bool) -> Codegen {
    let config = Config::builder()
        .traverse_submodules(false)
        .generate_provenance(false)
        .build();
    Codegen::new(config)
        .with_generation_options(
            GenerationOptions::new()
                .with_async_adapters(async_adapters)
                .with_explicit_none(explicit_none),
        )
        .with_selection(
            SelectionOptions::new(["async_manifest_probe.fetch"])
                .with_referenced_types(ReferencedTypes::Dynamic),
        )
        .expect("selection before acquisition")
        .module_from_str(SOURCE, "async_manifest_probe")
        .expect("trusted async fixture")
}

fn manifest_schema() -> Value {
    serde_json::from_str(include_str!("../../../schemas/semantic_manifest.json"))
        .expect("manifest schema JSON")
}

fn manifest(generator: Codegen, coordinated: bool) -> Value {
    let selected = if coordinated {
        generator
            .generate_artifact_with_selection_output(SelectionOutputOptions::default())
            .expect("coordinated selection")
            .into_parts()
            .0
    } else {
        generator
            .generate_artifact_with_selection()
            .expect("in-memory selection")
    };
    serde_json::from_slice(selected.manifest_artifact().bytes()).expect("manifest JSON")
}

fn check_analysis(generator: Codegen, async_adapters: bool) {
    let output = generator
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .expect("selected analysis");
    let document: Value = serde_json::from_slice(output.sidecar().bytes()).expect("analysis JSON");
    let positions = document["positions"]
        .as_array()
        .expect("analysis positions");
    let awaited = positions
        .iter()
        .filter(|position| position["identity"]["position"]["kind"] == "awaited_return")
        .collect::<Vec<_>>();
    assert_eq!(awaited.len(), usize::from(async_adapters), "{document}");
    if let Some(position) = awaited.first() {
        assert_eq!(position["identity"]["symbol"], "async_manifest_probe.fetch");
        assert!(
            position["mappings"]
                .as_array()
                .expect("awaited mappings")
                .iter()
                .any(|mapping| {
                    mapping["locations"]
                        .as_array()
                        .expect("helper locations")
                        .iter()
                        .any(|location| location["member"] == "fetch_task")
                }),
            "awaited result must belong to an emitted helper: {position}"
        );
    }
}

#[test]
fn selected_async_manifests_validate_without_awaited_precision_positions() {
    // Exercise both baseline delivery paths and both async/explicit-none opt-in paths.
    for (case, async_adapters, explicit_none, coordinated) in [
        ("baseline in-memory", false, false, false),
        ("baseline coordinated", false, false, true),
        ("async family", true, false, false),
        (
            "async and explicit-none families coordinated",
            true,
            true,
            true,
        ),
    ] {
        let generator = codegen(async_adapters, explicit_none);
        let document = manifest(generator.clone(), coordinated);
        assert_eq!(
            document["precision"],
            json!({
                "affected_positions": 1,
                "omitted_targets": 1,
                "fallbacks": [{
                    "position": {
                        "symbol": "async_manifest_probe.fetch",
                        "symbol_kind": "function",
                        "kind": {"kind": "parameter", "ordinal": 0}
                    },
                    "target": "async_manifest_probe.Item",
                    "reason": "not_selected"
                }]
            }),
            "{case}: precision must contain the ordinary parameter fallback only"
        );
        let schema = manifest_schema();
        let validator = jsonschema::validator_for(&schema).expect("manifest validator");
        validator.validate(&document).unwrap_or_else(|error| {
            panic!(
                "{case}: {}: {error}; manifest: {document}",
                error.instance_path()
            )
        });
        Manifest::from_slice(
            &serde_json::to_vec(&document).expect("manifest bytes"),
            &ComparisonOptions::default(),
        )
        .expect("manifest comparison reader agrees with schema");
        println!("{case}: awaited precision absent, schema valid");
        check_analysis(generator, async_adapters);
    }
}
