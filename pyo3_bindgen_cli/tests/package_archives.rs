use std::path::{Path, PathBuf};
use std::process::Command;

const PACKAGES: &[&str] = &[
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("CLI crate should have a parent directory")
        .to_path_buf()
}

#[test]
fn publishable_archives_contain_canonical_licenses_and_portable_readme() {
    let root = workspace_root();
    let workspace_manifest = root.join("Cargo.toml");
    let manifest = std::fs::read_to_string(&workspace_manifest)
        .expect("workspace Cargo.toml should be readable");

    // `cargo package` verifies the CLI from an isolated single-crate workspace.
    // Avoid recursively packaging from that extracted archive; this regression
    // belongs to the source workspace release gate.
    if !manifest.contains("[workspace]") {
        return;
    }

    let canonical_mit =
        std::fs::read(root.join("LICENSE-MIT")).expect("workspace MIT license should be readable");
    let canonical_apache = std::fs::read(root.join("LICENSE-APACHE"))
        .expect("workspace Apache license should be readable");
    let readme = std::fs::read_to_string(root.join("README.md"))
        .expect("workspace README should be readable");

    for package in PACKAGES {
        let package_dir = root.join(package);
        assert_eq!(
            std::fs::read(package_dir.join("LICENSE-MIT"))
                .expect("package MIT license should be readable"),
            canonical_mit,
            "{package} must ship the canonical MIT license"
        );
        assert_eq!(
            std::fs::read(package_dir.join("LICENSE-APACHE"))
                .expect("package Apache license should be readable"),
            canonical_apache,
            "{package} must ship the canonical Apache license"
        );

        let output = Command::new(env!("CARGO"))
            .args([
                "package",
                "--list",
                "--locked",
                "--allow-dirty",
                "-p",
                package,
            ])
            .current_dir(&root)
            .output()
            .expect("cargo package --list should run");
        assert!(
            output.status.success(),
            "cargo package --list failed for {package}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let files =
            String::from_utf8(output.stdout).expect("cargo package --list output should be UTF-8");
        for required in ["LICENSE-MIT", "LICENSE-APACHE", "README.md"] {
            assert!(
                files.lines().any(|file| file == required),
                "{package} archive is missing {required}:\n{files}"
            );
        }
    }

    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let release_root = format!("https://github.com/AndrejOrsula/pyo3_bindgen/blob/v{version}/");
    assert!(readme.contains(&format!("{release_root}LICENSE-MIT")));
    assert!(readme.contains(&format!("{release_root}LICENSE-APACHE")));
    assert!(!readme.contains("](LICENSE-MIT)"));
    assert!(!readme.contains("](LICENSE-APACHE)"));
    assert!(!readme.contains("](./pyo3_bindgen_engine/"));
}
