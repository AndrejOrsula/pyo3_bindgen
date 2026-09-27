//! This integration binary deliberately contains no live-generation test.

#[test]
fn observed_external_ir_never_initializes_python() {
    // SAFETY: Py_IsInitialized is a public interpreter-state query requiring no
    // attachment. This binary performs no Python initialization or finalization.
    assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
    let schema = serde_json::from_str(
        r#"{"modules":[{"name":"execution_free","is_package":false,
        "functions":[{"name":"execution_free.f","kind":"Function","return_type":"Any"}]
    }]}"#,
    )
    .unwrap();
    let codegen = pyo3_bindgen_engine::Codegen::default()
        .modules_from_ir(schema)
        .unwrap();
    let result = codegen.clone().generate_artifact_with_analysis().unwrap();
    assert_eq!(result.analysis().positions().len(), 1);
    let checked = codegen
        .clone()
        .generate_artifact_with_precision(pyo3_bindgen_engine::analysis::PrecisionPolicy::new(0))
        .unwrap();
    assert_eq!(checked.assessment().matching_positions(), 0);
    let serialized = codegen
        .clone()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default(),
        )
        .unwrap();
    assert_eq!(
        serialized.analyzed().generated().artifact.bytes(),
        result.generated().artifact.bytes()
    );
    let byte_failure = codegen
        .clone()
        .generate_artifact_with_analysis_output(
            pyo3_bindgen_engine::analysis::AnalysisOutputOptions::default().with_max_bytes(0),
        )
        .unwrap_err();
    assert_eq!(byte_failure.code(), "analysis_byte_limit_exceeded");
    let rejected = codegen
        .generate_artifact_with_precision(
            pyo3_bindgen_engine::analysis::PrecisionPolicy::new(0)
                .with_reasons([pyo3_bindgen_engine::analysis::Reason::ExplicitAny])
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(rejected.code(), "precision_limit_exceeded");
    assert_eq!(unsafe { pyo3::ffi::Py_IsInitialized() }, 0);
}
