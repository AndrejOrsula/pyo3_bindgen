//! Build script of the engine: records the resolved `PyO3` version for build metadata.

mod build_support;

use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

fn main() {
    // Expose #[cfg] flags of pyo3
    pyo3_build_config::use_pyo3_cfgs();
    write_build_environment();

    // Expose the resolved PyO3 requirement for generation reports. Cargo rewrites
    // workspace dependencies into table-form dependencies in packaged manifests, so
    // the package manifest decides and `workspace = true` defers to the defining
    // workspace; unrelated ancestor manifests never supply the version.
    // A shared target directory can reuse this build-script binary across checkouts.
    // Resolve the manifest root when the binary runs instead of embedding the checkout
    // that originally compiled it, and invalidate cached output when that root changes.
    println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .expect("Cargo must provide CARGO_MANIFEST_DIR to build scripts");
    let version = build_support::resolve_pyo3_version(&manifest_dir.join("Cargo.toml"), |path| {
        let manifest = fs::read_to_string(path).ok()?;
        // A missing tracked file makes Cargo rerun this script on every invocation.
        // Manifests that do not exist are lookup gaps, not build inputs.
        println!("cargo:rerun-if-changed={}", path.display());
        Some(manifest)
    });
    if let Some(version) = version {
        println!("cargo:rustc-env=PYO3_BINDGEN_PYO3_VERSION={version}");
    }
}

fn write_build_environment() {
    use pyo3_build_config::{GilUsed, PythonAbiKind, StableAbi};

    let python = pyo3_build_config::get();
    let abi = python.target_abi();
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc_version = env::var_os("RUSTC")
        .and_then(|rustc| Command::new(rustc).arg("--version").output().ok())
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|version| version.trim().to_owned())
        .filter(|version| !version.is_empty());
    let host = env::var("HOST").expect("Cargo must provide HOST to build scripts");
    let target = env::var("TARGET").expect("Cargo must provide TARGET to build scripts");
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
    let out =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo must provide OUT_DIR to build scripts"));
    fs::write(out.join("build_environment.rs"), snapshot)
        .expect("the build environment snapshot must be writable in OUT_DIR");
}
