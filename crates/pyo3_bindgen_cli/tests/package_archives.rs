use std::path::{Path, PathBuf};
use std::process::Command;

const PACKAGES: &[&str] = &[
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
];

fn workspace_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            std::fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .map(Path::to_path_buf)
}

fn source_workspace() -> Option<(PathBuf, String)> {
    let root = workspace_root()?;
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
    manifest.contains("[workspace]").then_some((root, manifest))
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(name: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_{name}_{}_{}",
            std::process::id(),
            unique
        ));
        std::fs::create_dir_all(&path).expect("temporary package directory should be created");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_command_succeeds(name: &str, output: std::process::Output) {
    assert!(
        output.status.success(),
        "{name} failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_packaged_engine_test(manifest: &Path, target_dir: &Path, name: &str, test_args: &[&str]) {
    let output = Command::new(env!("CARGO"))
        .arg("test")
        .arg("--manifest-path")
        .arg(manifest)
        .args(["--all-features", "--locked"])
        .args(test_args)
        .env("CARGO_TARGET_DIR", target_dir)
        .output()
        .unwrap_or_else(|error| panic!("{name} should run: {error}"));
    assert_command_succeeds(name, output);
}

#[test]
fn publishable_archives_contain_canonical_licenses_and_portable_readme() {
    // `cargo package` verifies the CLI from an isolated single-crate workspace.
    // Avoid recursively packaging from that extracted archive; this regression
    // belongs to the source workspace release gate.
    let Some((root, manifest)) = source_workspace() else {
        return;
    };

    let canonical_mit =
        std::fs::read(root.join("LICENSE-MIT")).expect("workspace MIT license should be readable");
    let canonical_apache = std::fs::read(root.join("LICENSE-APACHE"))
        .expect("workspace Apache license should be readable");
    let readme = std::fs::read_to_string(root.join("README.md"))
        .expect("workspace README should be readable");

    for package in PACKAGES {
        let package_dir = root.join("crates").join(package);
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
        if *package == "pyo3_bindgen_engine" {
            for fixture in ["num_complex_consumer", "numpy_consumer"] {
                for template in ["Cargo.toml.fixture", "Cargo.lock.fixture"] {
                    let required = format!("tests/fixtures/{fixture}/{template}");
                    assert!(
                        files.lines().any(|file| file == required.as_str()),
                        "{package} archive is missing {required}:\n{files}"
                    );
                }
            }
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
    assert!(!readme.contains("](./crates/pyo3_bindgen_engine/"));
}

#[test]
fn packaged_engine_feature_consumers_are_self_contained() {
    let Some((root, manifest)) = source_workspace() else {
        return;
    };
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let temp = TempDir::create("packaged_engine_test");
    let package_target = temp.0.join("package-target");

    let package = Command::new(env!("CARGO"))
        .args([
            "package",
            "--locked",
            "--allow-dirty",
            "--no-verify",
            "-p",
            "pyo3_bindgen_engine",
            "--target-dir",
        ])
        .arg(&package_target)
        .current_dir(&root)
        .output()
        .expect("cargo package should run");
    assert_command_succeeds("cargo package for extracted engine test", package);

    let archive = package_target
        .join("package")
        .join(format!("pyo3_bindgen_engine-{version}.crate"));
    let extracted_root = temp.0.join("extracted");
    std::fs::create_dir_all(&extracted_root).expect("archive extraction directory should exist");
    let extract = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&extracted_root)
        .output()
        .expect("tar should be available to inspect the package archive");
    assert_command_succeeds("extract packaged engine", extract);

    let extracted_package = extracted_root.join(format!("pyo3_bindgen_engine-{version}"));
    let extracted_manifest = extracted_package.join("Cargo.toml");
    let extracted_lock = extracted_package.join("Cargo.lock");
    if !extracted_lock.exists() {
        // Cargo 1.83 does not include a lockfile in library crate archives. Seed
        // its standalone graph from the checked-in workspace lock, then let the
        // same Cargo prune unrelated workspace packages before the locked test.
        std::fs::copy(root.join("Cargo.lock"), &extracted_lock)
            .expect("workspace lockfile should seed legacy Cargo package tests");
        let prepare_lock = Command::new(env!("CARGO"))
            .args(["metadata", "--manifest-path"])
            .arg(&extracted_manifest)
            .args(["--format-version", "1", "--all-features"])
            .env("CARGO_TARGET_DIR", temp.0.join("metadata-target"))
            .output()
            .expect("legacy Cargo should prepare the standalone package lockfile");
        assert_command_succeeds("prepare standalone engine lockfile", prepare_lock);
    }
    let test_target = temp.0.join("test-target");
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine build metadata test",
        &["--test", "build_metadata"],
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine report provenance test",
        &[
            "--test",
            "bindgen",
            "bindgen_report_tracks_modules_outputs_and_warnings",
            "--",
            "--exact",
        ],
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine feature test",
        &["--test", "feature_bindings"],
    );
}
