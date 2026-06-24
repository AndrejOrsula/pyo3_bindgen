use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("pyo3_bindgen_cli should live under the workspace root")
        .to_owned()
}

fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_workflow_runs_on_default_branch(name: &str, workflow: &str) {
    assert!(
        workflow.contains("push:") && workflow.contains("branches:"),
        "{name} workflow should define an explicit push branch gate"
    );
    assert!(
        workflow.lines().any(|line| line.trim() == "- dev"),
        "{name} workflow should run on the repository default branch `dev`"
    );
}

fn workspace_manifest(root: &Path) -> String {
    std::fs::read_to_string(root.join("Cargo.toml")).expect("workspace Cargo.toml should exist")
}

fn quoted_value_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(key)? + key.len();
    let end = line[start..].find('"')?;
    Some(&line[start..start + end])
}

fn workspace_package_version(root: &Path) -> String {
    let manifest = workspace_manifest(root);
    let mut in_workspace_package = false;

    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_workspace_package = line == "[workspace.package]";
            continue;
        }

        if in_workspace_package && line.starts_with("version =") {
            if let Some(version) = quoted_value_after(line, "version = \"") {
                return version.to_owned();
            }
        }
    }

    panic!("workspace Cargo.toml should pin the workspace package version");
}

fn workspace_dependency_version(root: &Path, dependency: &str) -> String {
    let manifest = workspace_manifest(root);
    let mut in_workspace_dependencies = false;

    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_workspace_dependencies = line == "[workspace.dependencies]";
            continue;
        }

        if in_workspace_dependencies && line.starts_with(&format!("{dependency} =")) {
            if let Some(version) = quoted_value_after(line, "version = \"") {
                return version.to_owned();
            }
        }
    }

    panic!("workspace Cargo.toml should pin {dependency}");
}

fn workspace_pyo3_version(root: &Path) -> String {
    workspace_dependency_version(root, "pyo3")
}

fn release_notes_path(root: &Path, release_minor_version: &str) -> PathBuf {
    root.join(format!("docs/release_notes_{release_minor_version}.md"))
}

fn release_notes(root: &Path, release_minor_version: &str) -> String {
    std::fs::read_to_string(release_notes_path(root, release_minor_version))
        .expect("release notes for workspace package version should exist")
}

fn release_minor_version(root: &Path) -> String {
    minor_version(&workspace_package_version(root))
}

fn internal_workspace_dependency_versions(root: &Path) -> [String; 3] {
    [
        workspace_dependency_version(root, "pyo3_bindgen"),
        workspace_dependency_version(root, "pyo3_bindgen_engine"),
        workspace_dependency_version(root, "pyo3_bindgen_macros"),
    ]
}

fn minor_version(version: &str) -> String {
    let mut parts = version.split('.');
    let major = parts.next().expect("version should have a major component");
    let minor = parts.next().expect("version should have a minor component");
    format!("{major}.{minor}")
}

#[test]
fn release_version_examples_track_workspace_package_version() {
    let root = workspace_root();
    let workspace_version = workspace_package_version(&root);
    let release_minor_version = minor_version(&workspace_version);

    assert_eq!(
        internal_workspace_dependency_versions(&root),
        [
            workspace_version.clone(),
            workspace_version.clone(),
            workspace_version.clone()
        ],
        "internal workspace dependency versions should track the workspace package version"
    );

    let readme = std::fs::read_to_string(root.join("README.md")).expect("README.md should exist");
    let public_docs = std::fs::read_to_string(root.join("pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");
    let notes = release_notes(&root, &release_minor_version);

    let version_note = format!("Version `{release_minor_version}` of `pyo3_bindgen`");
    let dependency_snippet = format!("pyo3_bindgen = {{ version = \"{release_minor_version}\"");
    let release_notes_heading = format!("# pyo3_bindgen {release_minor_version} Release Notes");

    assert!(
        readme.contains(&version_note),
        "README API compatibility note should track workspace package minor version"
    );
    assert!(
        readme.matches(&dependency_snippet).count() >= 2,
        "README dependency examples should track workspace package minor version"
    );
    assert!(
        public_docs.matches(&dependency_snippet).count() >= 2,
        "public crate docs dependency examples should track workspace package minor version"
    );
    assert!(
        notes.contains(&release_notes_heading),
        "release notes heading should track workspace package minor version"
    );
}

#[test]
fn dependabot_metadata_action_tracks_current_release_gate_lines() {
    let root = workspace_root();
    let dependabot_workflow =
        std::fs::read_to_string(root.join(".github/workflows/dependabot.yml"))
            .expect("dependabot workflow should exist");
    let rust_workflow = std::fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("rust workflow should exist");
    let pre_commit_workflow =
        std::fs::read_to_string(root.join(".github/workflows/pre-commit.yml"))
            .expect("pre-commit workflow should exist");

    assert!(
        dependabot_workflow.contains("dependabot/fetch-metadata@v3"),
        "dependabot automation should use the current fetch-metadata action major"
    );
    assert!(
        !dependabot_workflow.contains("dependabot/fetch-metadata@v2"),
        "dependabot automation should not keep the stale fetch-metadata v2 major"
    );
    assert_eq!(
        rust_workflow.matches("actions/setup-python@v6").count()
            + pre_commit_workflow
                .matches("actions/setup-python@v6")
                .count(),
        2,
        "release workflows should use the current setup-python action major"
    );
    assert!(
        !rust_workflow.contains("actions/setup-python@v5")
            && !pre_commit_workflow.contains("actions/setup-python@v5"),
        "release workflows should not keep the stale setup-python v5 major"
    );
    assert_workflow_runs_on_default_branch("Rust", &rust_workflow);
    assert_workflow_runs_on_default_branch("pre-commit", &pre_commit_workflow);
}

#[test]
fn pyo3_version_examples_track_workspace_pin() {
    let root = workspace_root();
    let pyo3_version = workspace_pyo3_version(&root);
    let pyo3_minor_version = minor_version(&pyo3_version);

    let readme = std::fs::read_to_string(root.join("README.md")).expect("README.md should exist");
    let public_docs = std::fs::read_to_string(root.join("pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");
    let dogfood =
        std::fs::read_to_string(root.join("pyo3_bindgen_engine/tests/gymnasium_dogfood.rs"))
            .expect("gymnasium dogfood test should exist");
    let bindgen = std::fs::read_to_string(root.join("pyo3_bindgen_engine/tests/bindgen.rs"))
        .expect("bindgen integration test should exist");
    let notes = release_notes(&root, &release_minor_version(&root));

    let dependency_snippet = format!("pyo3 = {{ version = \"{pyo3_minor_version}\"");
    let api_snippet = format!("targets the `pyo3` `{pyo3_minor_version}` API");
    let release_notes_snippet = format!("PyO3 `{pyo3_minor_version}`");
    let fixture_snippet = format!("pyo3 = {{ version = \"{pyo3_version}\"");

    assert!(
        readme.contains(&dependency_snippet),
        "README dependency example should track workspace pyo3 minor version"
    );
    assert!(
        readme.contains(&api_snippet),
        "README API compatibility note should track workspace pyo3 minor version"
    );
    assert!(
        public_docs.contains(&dependency_snippet),
        "public crate docs dependency example should track workspace pyo3 minor version"
    );
    assert!(
        notes.contains(&release_notes_snippet),
        "release notes should name the workspace pyo3 minor version"
    );
    assert!(
        dogfood.contains(&fixture_snippet),
        "gymnasium dogfood fixture should compile against the workspace pyo3 version"
    );
    assert!(
        bindgen.matches(&fixture_snippet).count() >= 2,
        "generated runtime fixtures should compile against the workspace pyo3 version"
    );
}

#[test]
fn release_notes_cover_api_breakage_and_fallbacks() {
    let root = workspace_root();
    let release_minor_version = release_minor_version(&root);
    let notes = release_notes(&root, &release_minor_version);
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
