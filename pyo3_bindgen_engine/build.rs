mod build_support;

fn main() {
    // Expose #[cfg] flags of pyo3
    pyo3_build_config::use_pyo3_cfgs();

    // Expose the resolved PyO3 requirement for generation reports. Cargo rewrites
    // workspace dependencies into table-form dependencies in packaged manifests,
    // so inspect the package manifest first and the workspace root as a fallback.
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifests = [
        manifest_dir.join("Cargo.toml"),
        manifest_dir.join("../Cargo.toml"),
    ];
    for manifest_path in manifests {
        println!("cargo:rerun-if-changed={}", manifest_path.display());
        let Ok(manifest) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        if let Some(version) = build_support::parse_pyo3_version(&manifest) {
            println!("cargo:rustc-env=PYO3_BINDGEN_PYO3_VERSION={version}");
            break;
        }
    }
}
