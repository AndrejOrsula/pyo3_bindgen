use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("pyo3_bindgen_cli should live under the workspace root")
        .to_owned()
}

fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn release_notes_cover_api_breakage_and_fallbacks() {
    let root = workspace_root();
    let notes = std::fs::read_to_string(root.join("docs/release_notes_0.6.md"))
        .expect("docs/release_notes_0.6.md should exist");
    let notes = normalize_whitespace(&notes).to_lowercase();

    for required in [
        "generated api breakage",
        "wrapper semantics",
        "enum mirror behavior",
        "report format",
        "known fallbacks",
        "gymnasium dogfood",
        "generic",
        "pyo3",
        "cpython",
    ] {
        assert!(
            notes.contains(required),
            "release notes should cover {required}"
        );
    }
}
