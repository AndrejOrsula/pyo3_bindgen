#![cfg(feature = "macros")]

use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[test]
fn facade_proc_macro_pass_consumer_compiles() {
    let Some(root) = workspace_root() else {
        return;
    };
    let consumer = TempDir::new("macro_pass");
    write_consumer_manifest(&consumer.path, &root, "macro_pass_consumer");
    copy_fixture(&consumer.path, "macro_pass.rs");

    let output = cargo_check(&consumer.path);
    assert!(
        output.status.success(),
        "public import_python! pass consumer should compile\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn facade_proc_macro_rejects_invalid_input_deterministically() {
    let Some(root) = workspace_root() else {
        return;
    };
    let consumer = TempDir::new("macro_compile_fail");
    write_consumer_manifest(&consumer.path, &root, "macro_compile_fail_consumer");
    copy_fixture(&consumer.path, "macro_compile_fail.rs");

    let output = cargo_check(&consumer.path);
    assert!(
        !output.status.success(),
        "invalid import_python! input should fail to compile\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let diagnostics = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        diagnostics.contains("expected string literal"),
        "invalid import_python! input should retain the stable parser diagnostic:\n{diagnostics}"
    );
}

fn workspace_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            std::fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .map(Path::to_path_buf)
}

fn write_consumer_manifest(path: &Path, root: &Path, name: &str) {
    let facade_path = root.join("crates/pyo3_bindgen");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n\n[dependencies]\npyo3 = {{ version = \"=0.29.0\", default-features = false, features = [\"py-clone\"] }}\npyo3_bindgen = {{ path = {:?}, features = [\"macros\"] }}\n",
        facade_path.to_string_lossy().to_string(),
    );
    std::fs::write(path.join("Cargo.toml"), manifest).expect("macro consumer manifest writable");
}

fn copy_fixture(path: &Path, fixture: &str) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    std::fs::copy(source, path.join("src/lib.rs")).expect("macro fixture should be copied");
}

fn cargo_check(path: &Path) -> std::process::Output {
    Command::new(env!("CARGO"))
        .args(["check", "--offline", "--quiet"])
        .current_dir(path)
        .env("CARGO_TARGET_DIR", path.join("target"))
        .output()
        .expect("macro consumer cargo check should spawn")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_{name}_{}_{}",
            std::process::id(),
            unique,
        ));
        std::fs::create_dir_all(path.join("src")).expect("temporary consumer should be created");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
