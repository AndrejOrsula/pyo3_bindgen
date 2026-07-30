#[path = "../build_support.rs"]
mod build_support;

#[test]
fn pyo3_version_parser_supports_workspace_and_packaged_manifests() {
    let workspace = r#"pyo3 = { version = "=0.29.0", default-features = false }"#;
    let packaged = r#"
        [dependencies.pyo3]
        version = "=0.29.0"
        default-features = false
    "#;

    assert_eq!(build_support::parse_pyo3_version(workspace), Some("0.29.0"));
    assert_eq!(build_support::parse_pyo3_version(packaged), Some("0.29.0"));
}

#[test]
fn pyo3_version_parser_rejects_non_exact_requirements() {
    for requirement in ["0.29", "0.29.0", "^0.29.0", "~0.29.0", ">=0.29.0"] {
        let manifest = format!(r#"pyo3 = {{ version = "{requirement}" }}"#);
        assert_eq!(
            build_support::parse_pyo3_version(&manifest),
            None,
            "{requirement} is not an exact resolved version"
        );
    }
}

#[test]
fn compiled_pyo3_version_matches_resolved_manifest() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let expected = [
        manifest_dir.join("Cargo.toml"),
        manifest_dir.join("../Cargo.toml"),
    ]
    .into_iter()
    .find_map(|path| {
        let manifest = std::fs::read_to_string(path).ok()?;
        build_support::parse_pyo3_version(&manifest).map(str::to_owned)
    });

    assert_eq!(
        Some(env!("PYO3_BINDGEN_PYO3_VERSION")),
        expected.as_deref(),
        "compiled report provenance must match the package or workspace manifest"
    );
}
