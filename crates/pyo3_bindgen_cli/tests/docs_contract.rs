use std::path::PathBuf;
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("CLI crate is nested below the workspace root")
        .to_path_buf()
}

#[test]
fn active_document_index_and_local_links_are_complete() {
    let root = workspace_root();
    let output = Command::new("bash")
        .arg(root.join("scripts/check-docs.sh"))
        .current_dir(&root)
        .env("PYTHON_BIN", "python3")
        .output()
        .expect("documentation contract script starts");

    assert!(
        output.status.success(),
        "documentation contract failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
