use std::path::{Path, PathBuf};

fn workspace_root() -> Option<PathBuf> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = crate_dir.parent()?.to_owned();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
    manifest.contains("[workspace]").then_some(root)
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

fn assert_actions_are_sha_pinned(name: &str, workflow: &str) {
    for line in workflow.lines().map(str::trim) {
        let Some(reference) = line.strip_prefix("uses:") else {
            continue;
        };
        let (_, revision) = reference
            .trim()
            .split_once('@')
            .unwrap_or_else(|| panic!("{name} action should include a revision: {line}"));
        let revision = revision
            .split_whitespace()
            .next()
            .expect("action revision should not be empty");
        assert!(
            revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{name} action must be pinned to a full commit SHA: {line}"
        );
    }
}

fn assert_pre_commit_revisions_are_sha_pinned(config: &str) {
    for line in config.lines().map(str::trim) {
        let Some(revision) = line.strip_prefix("rev:") else {
            continue;
        };
        let revision = revision
            .split_whitespace()
            .next()
            .expect("pre-commit revision should not be empty");
        assert!(
            revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "pre-commit hooks must be pinned to full commit SHAs: {line}"
        );
    }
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
    let Some(root) = workspace_root() else {
        return;
    };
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
fn feature_consumer_fixtures_track_workspace_pyo3() {
    let Some(root) = workspace_root() else {
        return;
    };
    let pyo3_version = workspace_pyo3_version(&root);
    let manifest_pin = format!(r#"pyo3 = {{ version = "={pyo3_version}""#);
    let lock_pin = format!("name = \"pyo3\"\nversion = \"{pyo3_version}\"");

    for fixture in ["num_complex_consumer", "numpy_consumer"] {
        let fixture = root
            .join("pyo3_bindgen_engine/tests/fixtures")
            .join(fixture);
        let manifest = std::fs::read_to_string(fixture.join("Cargo.toml.fixture"))
            .expect("feature consumer manifest should exist");
        let lock = std::fs::read_to_string(fixture.join("Cargo.lock.fixture"))
            .expect("feature consumer lockfile should exist");

        assert!(
            manifest.contains(&manifest_pin),
            "feature consumer should pin the workspace PyO3 version"
        );
        assert!(
            lock.contains(&lock_pin),
            "feature consumer lockfile should resolve the workspace PyO3 version"
        );
    }
}

#[test]
fn release_workflows_are_pinned_read_only_and_fail_closed() {
    let Some(root) = workspace_root() else {
        return;
    };
    let rust_workflow = std::fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("rust workflow should exist");
    let pre_commit_workflow =
        std::fs::read_to_string(root.join(".github/workflows/pre-commit.yml"))
            .expect("pre-commit workflow should exist");
    let security_workflow = std::fs::read_to_string(root.join(".github/workflows/security.yml"))
        .expect("scheduled security workflow should exist");
    let publish_workflow = std::fs::read_to_string(root.join(".github/workflows/publish.yml"))
        .expect("manual publish workflow should exist");
    let security_policy = std::fs::read_to_string(root.join("SECURITY.md"))
        .expect("repository security policy should exist");
    let deny_config =
        std::fs::read_to_string(root.join("deny.toml")).expect("cargo-deny config should exist");
    let pre_commit_config = std::fs::read_to_string(root.join(".pre-commit-config.yaml"))
        .expect("pre-commit configuration should exist");
    let release_preflight = std::fs::read_to_string(root.join("scripts/release-preflight.sh"))
        .expect("release preflight should exist");
    let workspace_publisher = std::fs::read_to_string(root.join("scripts/publish-workspace.sh"))
        .expect("workspace publisher should exist");

    for (name, workflow) in [
        ("Rust", rust_workflow.as_str()),
        ("pre-commit", pre_commit_workflow.as_str()),
        ("security", security_workflow.as_str()),
        ("publish", publish_workflow.as_str()),
    ] {
        assert_actions_are_sha_pinned(name, workflow);
        assert!(
            workflow.contains("permissions:") && workflow.contains("contents: read"),
            "{name} workflow should default to read-only repository access"
        );
        assert!(
            !workflow.contains("persist-credentials: true"),
            "{name} workflow must not persist checkout credentials"
        );
    }
    assert_pre_commit_revisions_are_sha_pinned(&pre_commit_config);
    assert!(
        !root.join(".github/workflows/dependabot.yml").exists(),
        "Dependabot should propose updates without bypassing human review"
    );
    assert!(
        !rust_workflow.contains("release:") && !rust_workflow.contains("cargo publish"),
        "publishing must not be coupled to publishing GitHub release metadata"
    );
    for required in [
        "windows-2025",
        "macos-15",
        "x86_64-pc-windows-gnu",
        "\"3.8\"",
        "\"3.14\"",
        "\"3.14t\"",
        "pypy3.11",
        "graalpy-cross-check:",
        "PYO3_CROSS_PYTHON_IMPLEMENTATION: \"GraalVM\"",
        "PYO3_CROSS_PYTHON_VERSION: \"3.11\"",
        "cargo check --locked --all-features --lib -p pyo3_bindgen_engine",
        "cargo check --locked --features numpy,num-complex --lib -p pyo3_bindgen",
        "cargo check --locked --all-features --bin pyo3_bindgen -p pyo3_bindgen_cli",
        "pyo3/abi3-py310",
        "cargo-hack@0.6.45",
        "feature-powerset",
        "--locked",
    ] {
        assert!(
            rust_workflow.contains(required),
            "Rust workflow should cover {required}"
        );
    }
    let windows_msrv_job = rust_workflow
        .split_once("  windows-msrv-cross-check:")
        .and_then(|(_, jobs)| jobs.split_once("\n  python-compatibility:"))
        .map(|(job, _)| job)
        .expect("Rust workflow should contain a bounded Windows MSRV cross-check job");
    let normalized_windows_msrv_job = normalize_whitespace(windows_msrv_job);
    for required in [
        "PYO3_CROSS: \"1\"",
        "PYO3_CROSS_PYTHON_VERSION: \"3.10\"",
        "RUSTFLAGS: \"-D warnings\"",
        "toolchain: ${{ env.MSRV }}",
        "targets: x86_64-pc-windows-gnu",
    ] {
        assert!(
            windows_msrv_job.contains(required),
            "Windows MSRV cross-check should contain {required}"
        );
    }
    assert_eq!(
        windows_msrv_job.matches("cargo check ").count(),
        3,
        "Windows MSRV cross-check should run exactly three scoped cargo checks"
    );
    for required in [
        "cargo check -p pyo3_bindgen_engine --all-targets --all-features --locked --verbose --target x86_64-pc-windows-gnu",
        "cargo check -p pyo3_bindgen --all-targets --features numpy,num-complex --locked --verbose --target x86_64-pc-windows-gnu",
        "cargo check -p pyo3_bindgen_cli --all-targets --all-features --locked --verbose --target x86_64-pc-windows-gnu",
    ] {
        assert!(
            normalized_windows_msrv_job.contains(required),
            "Windows MSRV cross-check should contain {required}"
        );
    }
    assert!(
        !windows_msrv_job.contains("--workspace")
            && !windows_msrv_job.contains("pyo3_bindgen_macros"),
        "Windows MSRV cross-check must exclude host-built proc macros"
    );
    let graalpy_job = rust_workflow
        .split_once("  graalpy-cross-check:")
        .and_then(|(_, jobs)| jobs.split_once("\n  deny:"))
        .map(|(job, _)| job)
        .expect("Rust workflow should contain a bounded GraalPy job");
    for required in [
        "RUSTFLAGS: \"-D warnings\"",
        "cargo check --locked -p pyo3_bindgen_macros",
    ] {
        assert!(
            graalpy_job.contains(required),
            "GraalPy job should contain {required}"
        );
    }
    assert!(
        publish_workflow.contains("RELEASE_RUST_TOOLCHAIN: \"1.97.0\"")
            && release_preflight.contains("RELEASE_RUST_TOOLCHAIN:-1.97.0")
            && workspace_publisher.contains("RELEASE_RUST_TOOLCHAIN:-1.97.0")
            && !release_preflight.contains("+stable")
            && !workspace_publisher.contains("+stable"),
        "release packaging and publication should use one exact Rust toolchain"
    );
    assert!(
        publish_workflow.contains("RELEASE_PYTHON_VERSION: \"3.10.20\"")
            && release_preflight.contains("RELEASE_PYTHON_VERSION:-3.10.20")
            && workspace_publisher.contains("RELEASE_PYTHON_VERSION:-3.10.20")
            && release_preflight.contains("export PYO3_PYTHON")
            && workspace_publisher.contains("export PYO3_PYTHON"),
        "release packaging should use one exact Python interpreter"
    );
    assert!(
        release_preflight.contains("--locked")
            && workspace_publisher.contains("--locked")
            && !workspace_publisher.contains("--no-verify"),
        "release scripts must preserve lockfile and package verification gates"
    );
    for required in [
        "workflow_dispatch:",
        "environment: crates-io",
        "id-token: write",
        "rust-lang/crates-io-auth-action@",
        "scripts/release-preflight.sh",
        "scripts/publish-workspace.sh",
    ] {
        assert!(
            publish_workflow.contains(required),
            "publish workflow should contain {required}"
        );
    }
    assert!(
        security_workflow.contains("schedule:") && security_workflow.contains("cargo-deny-action@"),
        "security workflow should refresh advisory evidence on a schedule"
    );
    for required in [
        "pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml",
        "pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml",
        "Cargo.toml.fixture",
        "Cargo.lock.fixture",
        "command-arguments: --config deny.toml --allow license-exception-not-encountered advisories bans licenses sources",
        "cargo-deny 0.19.8",
    ] {
        assert!(
            rust_workflow.contains(required) && security_workflow.contains(required),
            "pull-request and scheduled dependency checks should cover {required}"
        );
    }
    assert!(
        deny_config.contains("BSD-2-Clause"),
        "the license policy should permit the locked NumPy consumer dependency"
    );
    assert!(
        security_policy.contains("security/advisories/new")
            && security_policy.contains("Do not open a public issue"),
        "security policy should provide a private disclosure route"
    );
    assert!(
        !publish_workflow.contains("--no-verify")
            && !publish_workflow.contains("CARGO_REGISTRY_TOKEN: ${{ secrets."),
        "publishing should verify packages and use short-lived trusted credentials"
    );
    assert!(
        !publish_workflow
            .lines()
            .filter(|line| line.trim_start().starts_with("run:"))
            .any(|line| line.contains("${{ inputs.")),
        "untrusted workflow inputs must reach shell commands through environment variables"
    );
    assert_workflow_runs_on_default_branch("Rust", &rust_workflow);
    assert_workflow_runs_on_default_branch("pre-commit", &pre_commit_workflow);
}

#[test]
fn pyo3_version_examples_track_workspace_pin() {
    let Some(root) = workspace_root() else {
        return;
    };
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
    let Some(root) = workspace_root() else {
        return;
    };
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
