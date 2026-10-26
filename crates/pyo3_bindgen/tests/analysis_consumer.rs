use std::fs;

#[path = "test_support/bounded_consumer.rs"]
#[allow(dead_code)]
mod bounded_consumer;

#[test]
fn public_analysis_api_compiles_and_runs_through_the_facade() {
    let Some(root) = bounded_consumer::workspace_root("analysis_consumer") else {
        return;
    };
    let mut consumer = bounded_consumer::ConsumerWorkspace::new("analysis-api");
    fs::write(
        consumer.path().join("Cargo.toml"),
        format!(
            r#"[package]
name = "analysis_consumer"
version = "0.0.0"
edition = "2024"
publish = false
[workspace]
[dependencies]
pyo3_bindgen = {{ path = {:?}, default-features = false }}
serde_json = "1"
"#,
            root.join("crates/pyo3_bindgen")
        ),
    )
    .unwrap();
    fs::write(consumer.path().join("src/main.rs"), r###"
use pyo3_bindgen::{Codegen, SchemaIr, analysis::{AnalyzedArtifact, AnalysisOutputOptions, PositionKind, PrecisionPolicy, Reason}, selection::{SelectionOptions, SelectionOutputOptions}};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let schema: SchemaIr = serde_json::from_str(r##"{"modules":[{"name":"consumer","is_package":false,
        "functions":[{"name":"consumer.identity","kind":"Function","return_type":"Any"}]
    }]}"##)?;
    let generator = Codegen::default().with_analysis()?.modules_from_ir(schema)?;
    let checked = generator.clone().generate_artifact_with_precision(PrecisionPolicy::new(0)
        .with_symbols(["consumer.identity"])?)?;
    assert_eq!(checked.assessment().matching_positions(), 0);
    assert_eq!(checked.assessment().explicit_any_positions(), 1);
    let (checked_artifact, assessment) = checked.into_parts();
    assert_eq!(assessment.policy().maximum(), 0);
    let rejected = generator.clone().generate_artifact_with_precision(PrecisionPolicy::new(0)
        .with_reasons([Reason::ExplicitAny])?).unwrap_err();
    assert_eq!(rejected.code(), "precision_limit_exceeded");
    assert!(rejected.report().complete);
    let serialized = generator.clone().generate_artifact_with_analysis_output(AnalysisOutputOptions::default())?;
    // CLI-policy publication has a native Unix durability proof; other targets compile this API.
    if cfg!(unix) {
    let directory = std::env::current_dir()?;
    let rust_path = directory.join("paired.rs");
    let analysis_path = directory.join("analysis.json");
    let mut publication = pyo3_bindgen::publication::Request::new(None, Some(rust_path.clone()), None, false)
        .with_analysis(analysis_path.clone()).start().map_err(|outcome| outcome.failure().unwrap().message())?;
    publication.publish_output(&serialized).map_err(|error| error.to_string())?;
    let delivered = publication.finish();
    assert_eq!(delivered.operation_id(), serialized.analyzed().analysis().operation_id());
    assert_eq!(std::fs::read(&rust_path)?, serialized.analyzed().generated().artifact.bytes());
    assert_eq!(std::fs::read(&analysis_path)?, serialized.sidecar().bytes());
    assert!(matches!(delivered.analysis_delivery(), pyo3_bindgen::publication::AnalysisDeliveryState::Published(_)));
    delivered.into_legacy_result()?;
    }
    let (serialized_analysis, no_policy, sidecar) = serialized.into_parts();
    assert!(no_policy.is_none());
    let json: serde_json::Value = serde_json::from_slice(sidecar.bytes())?;
    assert_eq!(json["operation_id"], serialized_analysis.analysis().operation_id());
    let rejected = generator.clone().generate_artifact_with_analysis_output(
        AnalysisOutputOptions::default().with_max_bytes(0)).unwrap_err();
    assert_eq!(rejected.byte_limit_exceeded().unwrap().limit(), 0);
    let output: AnalyzedArtifact = generator
        .generate_artifact_with_analysis_detailed()?;
    assert_eq!(output.generated().artifact.bytes(), checked_artifact.generated().artifact.bytes());
    assert_eq!(output.generated().artifact.bytes(), serialized_analysis.generated().artifact.bytes());
    assert!(output.generated().artifact.contents().contains("pub fn identity"));
    let position = &output.analysis().positions()[0];
    assert_eq!(position.identity().kind(), &PositionKind::Return);
    assert_eq!(position.mappings()[0].components()[0].owned_reasons(), &[Reason::ExplicitAny]);
    assert!(!position.has_fallback());

    let selected_schema: SchemaIr = serde_json::from_str(r##"{"modules":[{"name":"selected_consumer","is_package":false,
        "functions":[{"name":"selected_consumer.keep","kind":"Function","params":[{"name":"value","kind":"PositionalOrKeyword","annotation":""}],"return_type":"int"}]
    }]}"##)?;
    let selected = Codegen::default()
        .with_selection(SelectionOptions::new(["selected_consumer.keep"]))?
        .modules_from_ir(selected_schema)?
        .generate_artifact_with_selection_output(
            SelectionOutputOptions::default()
                .with_analysis(AnalysisOutputOptions::default())
                .with_precision(PrecisionPolicy::new(1)),
        )?;
    let selected_analysis: serde_json::Value = serde_json::from_slice(
        selected.analysis_artifact().expect("analysis requested").bytes(),
    )?;
    assert_eq!(selected_analysis["precision"]["matching_positions"], 1);
    for reason in [
        "literal_union_ambiguous",
        "literal_union_limit",
        "literal_union_unsupported",
    ] {
        assert!(
            !selected_analysis["precision"]["policy"]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == reason)
        );
    }
    let (generated, analysis) = output.into_parts();
    assert_eq!(generated.report.operation_id.as_deref(), Some(analysis.operation_id()));
    println!("analysis-consumer-ok");
    Ok(())
}
"###).unwrap();
    let output = bounded_consumer::cargo_run_with_env(&mut consumer, &[]).unwrap_or_else(|error| {
        panic!(
            "public analysis consumer failed: {error}\n{}\n{}",
            error.stdout(),
            error.stderr()
        )
    });
    assert!(
        output.status.success(),
        "{}\n{}",
        output.stdout,
        output.stderr
    );
    assert_eq!(
        output.stdout.trim(),
        "analysis-consumer-ok",
        "public analysis consumer should reach its completion marker"
    );
}
