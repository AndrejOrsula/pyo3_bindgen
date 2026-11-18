//! This integration binary deliberately contains no live-generation test.

use pyo3::ffi::Py_IsInitialized;
use pyo3_bindgen_engine::Codegen;
use pyo3_bindgen_engine::analysis::{AnalysisOutputOptions, PrecisionPolicy, Reason};

#[test]
fn observed_external_ir_never_initializes_python() {
    // SAFETY: Py_IsInitialized is a public interpreter-state query requiring no
    // attachment. This binary performs no Python initialization or finalization.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
    let schema = serde_json::from_str(
        r#"{"modules":[{"name":"execution_free","is_package":false,
        "functions":[{"name":"execution_free.f","kind":"Function","return_type":"Any"}]
    }]}"#,
    )
    .unwrap();
    let codegen = Codegen::default().modules_from_ir(schema).unwrap();
    let result = codegen.clone().generate_artifact_with_analysis().unwrap();
    assert_eq!(
        result.analysis().positions().len(),
        1,
        "external IR analysis should include the single declared return position"
    );
    let checked = codegen
        .clone()
        .generate_artifact_with_precision(PrecisionPolicy::new(0))
        .unwrap();
    assert_eq!(
        checked.assessment().matching_positions(),
        0,
        "the Any return should not count as an exact precision match"
    );
    let serialized = codegen
        .clone()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default())
        .unwrap();
    assert_eq!(
        serialized.analyzed().generated().artifact.bytes(),
        result.generated().artifact.bytes(),
        "analysis serialization should preserve generated Rust bytes"
    );
    let byte_failure = codegen
        .clone()
        .generate_artifact_with_analysis_output(AnalysisOutputOptions::default().with_max_bytes(0))
        .unwrap_err();
    assert_eq!(
        byte_failure.code(),
        "analysis_byte_limit_exceeded",
        "the zero-byte sidecar limit should reject serialized analysis"
    );
    let rejected = codegen
        .generate_artifact_with_precision(
            PrecisionPolicy::new(0)
                .with_reasons([Reason::ExplicitAny])
                .unwrap(),
        )
        .unwrap_err();
    assert_eq!(
        rejected.code(),
        "precision_limit_exceeded",
        "the explicit Any reason should trigger the zero-match precision limit"
    );
    // SAFETY: Py_IsInitialized is a public interpreter-state query requiring no
    // attachment. This binary performs no Python initialization or finalization.
    assert_eq!(unsafe { Py_IsInitialized() }, 0);
}
