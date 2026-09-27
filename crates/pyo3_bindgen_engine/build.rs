mod build_support;

fn main() {
    // Expose #[cfg] flags of pyo3
    pyo3_build_config::use_pyo3_cfgs();
    write_build_environment();

    // Expose the resolved PyO3 requirement for generation reports. Cargo rewrites
    // workspace dependencies into table-form dependencies in packaged manifests,
    // so inspect the package manifest first and the workspace root as a fallback.
    // A shared target directory can reuse this build-script binary across checkouts.
    // Resolve the manifest root when the binary runs instead of embedding the checkout
    // that originally compiled it, and invalidate cached output when that root changes.
    println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .expect("Cargo must provide CARGO_MANIFEST_DIR to build scripts");
    for directory in manifest_dir.ancestors() {
        let manifest_path = directory.join("Cargo.toml");
        let Ok(manifest) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        // A missing tracked file makes Cargo rerun this script on every invocation.
        // Ancestors without manifests are lookup gaps, not build inputs.
        println!("cargo:rerun-if-changed={}", manifest_path.display());
        if let Some(version) = build_support::parse_pyo3_version(&manifest) {
            println!("cargo:rustc-env=PYO3_BINDGEN_PYO3_VERSION={version}");
            break;
        }
    }
}

fn write_build_environment() {
    use pyo3_build_config::{GilUsed, PythonAbiKind, StableAbi};

    let python = pyo3_build_config::get();
    let abi = python.target_abi();
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc_version = std::env::var_os("RUSTC")
        .and_then(|rustc| {
            std::process::Command::new(rustc)
                .arg("--version")
                .output()
                .ok()
        })
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|version| version.trim().to_owned())
        .filter(|version| !version.is_empty());
    let host = std::env::var("HOST").expect("Cargo must provide HOST to build scripts");
    let target = std::env::var("TARGET").expect("Cargo must provide TARGET to build scripts");
    // Debug string formatting produces escaped Rust literals, not Cargo directives.
    // Paths/compiler details stay out of the report and generation identity contracts.
    let snapshot = format!(
        "BuildInfo {{
            rustc_version: {rustc_version:?}, host: {host:?}, target: {target:?},
            python: PythonBuildInfo {{
                implementation: {implementation:?}, version: ({major}, {minor}),
                executable: {executable:?}, target_implementation: {target_implementation:?},
                target_version: ({target_major}, {target_minor}), target_abi: {target_abi:?},
                abi_kind: {abi_kind:?}, limited_api: {limited_api}, free_threaded: {free_threaded},
                shared: {shared}, library: {library:?}, library_directory: {library_directory:?},
                pointer_width: {pointer_width:?},
            }},
        }}",
        implementation = python.implementation().to_string(),
        major = python.version().major,
        minor = python.version().minor,
        executable = python.executable(),
        target_implementation = abi.implementation().to_string(),
        target_major = abi.version().major,
        target_minor = abi.version().minor,
        target_abi = abi.to_string(),
        abi_kind = abi.kind().to_string(),
        limited_api = matches!(abi.kind(), PythonAbiKind::Stable(_)),
        free_threaded = matches!(
            abi.kind(),
            PythonAbiKind::VersionSpecific(GilUsed::FreeThreaded)
                | PythonAbiKind::Stable(StableAbi::Abi3t)
        ),
        shared = python.shared(),
        library = python.lib_name(),
        library_directory = python.lib_dir(),
        pointer_width = python.pointer_width(),
    );
    let out = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").expect("Cargo must provide OUT_DIR to build scripts"),
    );
    std::fs::write(out.join("build_environment.rs"), snapshot)
        .expect("the build environment snapshot must be writable in OUT_DIR");
}
