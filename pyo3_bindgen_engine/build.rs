fn main() {
    // Expose #[cfg] flags of pyo3
    pyo3_build_config::use_pyo3_cfgs();

    // Expose the workspace-pinned PyO3 version for generation reports.
    let workspace_manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.toml");
    println!("cargo:rerun-if-changed={}", workspace_manifest.display());
    if let Ok(manifest) = std::fs::read_to_string(&workspace_manifest) {
        if let Some(version) = manifest.lines().find_map(parse_pyo3_version) {
            println!("cargo:rustc-env=PYO3_BINDGEN_PYO3_VERSION={version}");
        }
    }
}

fn parse_pyo3_version(line: &str) -> Option<&str> {
    let line = line.trim();
    if !line.starts_with("pyo3 =") {
        return None;
    }
    let version_start = line.find("version = \"")? + "version = \"".len();
    let version_end = line[version_start..].find('"')?;
    Some(&line[version_start..version_start + version_end])
}
