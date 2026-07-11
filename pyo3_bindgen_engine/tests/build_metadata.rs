#[path = "../build_support.rs"]
mod build_support;

#[test]
fn pyo3_version_parser_supports_workspace_and_packaged_manifests() {
    let workspace = r#"pyo3 = { version = "0.29.0", default-features = false }"#;
    let packaged = r#"
        [dependencies.pyo3]
        version = "0.29.0"
        default-features = false
    "#;

    assert_eq!(build_support::parse_pyo3_version(workspace), Some("0.29.0"));
    assert_eq!(build_support::parse_pyo3_version(packaged), Some("0.29.0"));
}
