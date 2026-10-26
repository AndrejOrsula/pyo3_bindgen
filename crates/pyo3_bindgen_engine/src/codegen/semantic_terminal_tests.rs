use super::*;
use crate::selection::SelectionOptions;

fn selected_generator() -> Codegen {
    let schema: SchemaIr = serde_json::from_str(
        r#"{"modules":[{"name":"selected","is_package":false,"classes":[{"name":"selected.Item"}],"functions":[{"name":"selected.keep","kind":"Function","params":[{"name":"value","annotation":"selected.Item","kind":"PositionalOrKeyword"}],"return_type":"selected.Item"}]}]}"#,
    )
    .expect("semantic-terminal fixture schema must parse");
    Codegen::new(
        Config::builder()
            .generate_dependencies(false)
            .generate_provenance(false)
            .build(),
    )
    .with_selection(SelectionOptions::new(["selected.keep"]))
    .expect("semantic-terminal selection must be accepted")
    .modules_from_ir(schema)
    .expect("semantic-terminal fixture schema must register")
}

fn manifest_builds(generate: impl FnOnce(Codegen)) -> usize {
    let before = SEMANTIC_MANIFEST_BUILDS.with(std::cell::Cell::get);
    generate(selected_generator());
    SEMANTIC_MANIFEST_BUILDS.with(std::cell::Cell::get) - before
}

#[test]
fn only_semantic_manifest_terminals_build_a_manifest() {
    assert_eq!(
        manifest_builds(|codegen| {
            codegen
                .generate_artifact_with_report()
                .expect("report terminal must generate");
        }),
        0,
        "report terminal must not build a semantic manifest"
    );
    assert_eq!(
        manifest_builds(|codegen| {
            codegen.generate().expect("ordinary terminal must generate");
        }),
        0,
        "ordinary terminal must not build a semantic manifest"
    );
    assert_eq!(
        manifest_builds(|codegen| {
            let _ = codegen
                .generate_artifact_with_precision(crate::analysis::PrecisionPolicy::new(usize::MAX))
                .expect("precision terminal must generate");
        }),
        0,
        "precision terminal must not build a semantic manifest"
    );
    assert_eq!(
        manifest_builds(|codegen| {
            codegen
                .generate_artifact_with_analysis_output(
                    crate::analysis::AnalysisOutputOptions::default(),
                )
                .expect("analysis-output terminal must generate");
        }),
        0,
        "analysis-output terminal must not build a semantic manifest"
    );
    assert_eq!(
        manifest_builds(|codegen| {
            codegen
                .generate_artifact_with_selection()
                .expect("selection terminal must generate");
        }),
        1,
        "selection terminal must build one semantic manifest"
    );
}
