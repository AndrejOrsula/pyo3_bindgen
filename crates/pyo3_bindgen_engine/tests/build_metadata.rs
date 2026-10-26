#[path = "../build_support.rs"]
mod build_support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[test]
fn build_script_resolves_manifest_directory_at_execution_time() {
    let build_script =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"))
            .expect("engine build script should exist");

    assert!(
        build_script.contains("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR"),
        "shared target directories must invalidate build output when the checkout changes"
    );
    assert!(
        build_script.contains(r#"std::env::var_os("CARGO_MANIFEST_DIR")"#),
        "the build script must resolve its checkout when it executes"
    );
    assert!(
        !build_script.contains(r#"env!("CARGO_MANIFEST_DIR")"#),
        "compile-time checkout paths poison reused build-script binaries"
    );
}

/// Resolve against an in-memory tree, recording every manifest the resolver reads.
fn resolve(package: &str, files: &[(&str, &str)]) -> (Option<String>, Vec<String>) {
    let files = files
        .iter()
        .map(|(path, text)| (PathBuf::from(path), (*text).to_owned()))
        .collect::<BTreeMap<_, _>>();
    let mut read = Vec::new();
    let version = build_support::resolve_pyo3_version(Path::new(package), |path| {
        let text = files.get(path).cloned()?;
        read.push(path.display().to_string());
        Some(text)
    });
    (version, read)
}

const MEMBER: &str = r#"
[package]
name = "member"

[dependencies]
pyo3 = { workspace = true, features = ["py-clone"] }
"#;

#[test]
fn workspace_inherited_pin_comes_from_the_defining_workspace() {
    let root = r#"
[workspace]
members = ["crates/member"]

[workspace.dependencies]
pyo3 = { version = "=0.29.0", default-features = false }
"#;
    let unrelated = "[dependencies]\npyo3 = \"=0.28.0\"\n";
    assert_eq!(
        resolve(
            "/repo/crates/member/Cargo.toml",
            &[
                ("/repo/crates/member/Cargo.toml", MEMBER),
                (
                    "/repo/crates/Cargo.toml",
                    "[package]\nname = \"not-a-root\"\n"
                ),
                ("/repo/Cargo.toml", root),
                ("/Cargo.toml", unrelated),
            ],
        ),
        (
            Some("0.29.0".to_owned()),
            vec![
                "/repo/crates/member/Cargo.toml".to_owned(),
                "/repo/crates/Cargo.toml".to_owned(),
                "/repo/Cargo.toml".to_owned(),
            ]
        )
    );

    let table_root = "[workspace]\n\n[workspace.dependencies.pyo3]\nversion = \"=0.29.1\"\n";
    assert_eq!(
        resolve(
            "/repo/member/Cargo.toml",
            &[
                ("/repo/member/Cargo.toml", MEMBER),
                ("/repo/Cargo.toml", table_root)
            ],
        )
        .0
        .as_deref(),
        Some("0.29.1")
    );
}

#[test]
fn explicit_package_workspace_path_selects_the_root() {
    let member = r#"
[package]
name = "member"
workspace = "../../root"

[dependencies.pyo3]
workspace = true
"#;
    let root = "[workspace]\n[workspace.dependencies]\npyo3 = \"=0.29.2\"\n";
    let nearer = "[workspace]\n[workspace.dependencies]\npyo3 = \"=0.27.0\"\n";
    let (version, read) = resolve(
        "/a/b/member/Cargo.toml",
        &[
            ("/a/b/member/Cargo.toml", member),
            ("/a/b/Cargo.toml", nearer),
            ("/a/b/member/../../root/Cargo.toml", root),
        ],
    );
    assert_eq!(version.as_deref(), Some("0.29.2"));
    assert!(!read.contains(&"/a/b/Cargo.toml".to_owned()), "{read:?}");
}

#[test]
fn packaged_and_root_package_manifests_use_their_own_exact_pin() {
    let packaged = r#"
[package]
name = "pyo3_bindgen_engine"

[dependencies.pyo3]
version = "=0.29.0"
default-features = false
"#;
    assert_eq!(
        resolve(
            "/vendor/engine/Cargo.toml",
            &[("/vendor/engine/Cargo.toml", packaged)]
        )
        .0,
        Some("0.29.0".to_owned())
    );

    let root_package = r#"
[package]
name = "root"

[workspace]

[workspace.dependencies]
pyo3 = "=0.29.3"

[dependencies]
pyo3.workspace = true
"#;
    assert_eq!(
        resolve("/root/Cargo.toml", &[("/root/Cargo.toml", root_package)]).0,
        Some("0.29.3".to_owned())
    );
}

#[test]
fn non_exact_or_missing_pins_never_fall_through_to_unrelated_parents() {
    let parent = "[workspace]\n[workspace.dependencies]\npyo3 = \"=0.28.0\"\n[dependencies]\npyo3 = \"=0.28.0\"\n";
    for requirement in ["0.29", "0.29.0", "^0.29.0", "~0.29.0", ">=0.29", "=0.29"] {
        let package = format!(
            "[package]\nname = \"consumer\"\n\n[dependencies]\npyo3 = {{ version = \"{requirement}\" }}\n"
        );
        let (version, read) = resolve(
            "/parent/consumer/Cargo.toml",
            &[
                ("/parent/consumer/Cargo.toml", &package),
                ("/parent/Cargo.toml", parent),
            ],
        );
        assert_eq!(version, None, "{requirement} names no single version");
        assert_eq!(read, ["/parent/consumer/Cargo.toml"], "{requirement}");
    }

    let dev_only = "[package]\nname = \"consumer\"\n\n[dev-dependencies]\npyo3 = \"=0.29.0\"\n\n[target.'cfg(unix)'.dependencies]\npyo3 = \"=0.29.0\"\n";
    assert_eq!(
        resolve(
            "/parent/consumer/Cargo.toml",
            &[
                ("/parent/consumer/Cargo.toml", dev_only),
                ("/parent/Cargo.toml", parent)
            ],
        )
        .0,
        None
    );

    let orphan = resolve(
        "/orphan/member/Cargo.toml",
        &[("/orphan/member/Cargo.toml", MEMBER)],
    );
    assert_eq!(orphan.0, None);
}

#[test]
fn string_contents_and_comments_are_never_read_as_manifest_structure() {
    let package = r#"
[package]
name = "described"
description = """
[dependencies]
pyo3 = "=0.28.0"
"""
readme = '''
[workspace]
'''
documentation = "https://example.invalid/[dependencies]" # [dependencies]
# pyo3 = "=0.27.0"

[dependencies]
pyo3 = "=0.29.2" # pinned
"#;
    assert_eq!(
        resolve("/repo/Cargo.toml", &[("/repo/Cargo.toml", package)]).0,
        Some("0.29.2".to_owned())
    );

    // An escaped quote cannot close a basic multi-line string early.
    let escaped = "[package]\nname = \"escaped\"\ndescription = \"\"\"quote \\\"\"\" still open\n[dependencies]\npyo3 = \"=0.28.0\"\n\"\"\"\n\n[dependencies]\npyo3 = { workspace = true }\n";
    let root = "[workspace]\n\n[workspace.dependencies]\npyo3 = \"=0.29.2\"\n";
    let (version, read) = resolve(
        "/repo/member/Cargo.toml",
        &[
            ("/repo/member/Cargo.toml", escaped),
            ("/repo/Cargo.toml", root),
        ],
    );
    assert_eq!(version, Some("0.29.2".to_owned()));
    assert_eq!(read.len(), 2, "{read:?}");
}

#[test]
fn compiled_pyo3_version_matches_resolved_manifest() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let expected = build_support::resolve_pyo3_version(&manifest_path, |path| {
        std::fs::read_to_string(path).ok()
    });

    assert_eq!(
        Some(env!("PYO3_BINDGEN_PYO3_VERSION")),
        expected.as_deref(),
        "compiled report provenance must match the package or workspace manifest"
    );
}
