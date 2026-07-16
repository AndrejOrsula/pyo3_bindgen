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

fn bounded_section<'a>(document: &'a str, start: &str, end: &str, name: &str) -> &'a str {
    document
        .split_once(start)
        .and_then(|(_, remainder)| remainder.split_once(end))
        .map(|(section, _)| section)
        .unwrap_or_else(|| panic!("{name} should contain a bounded {start} section"))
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
        let line = line.strip_prefix('-').unwrap_or(line).trim_start();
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

fn assert_checkouts_do_not_persist_credentials(name: &str, workflow: &str) {
    let lines = workflow.lines().collect::<Vec<_>>();
    let mut checkout_count = 0;
    for (index, line) in lines.iter().enumerate() {
        if !line.trim_start().starts_with("- uses: actions/checkout@") {
            continue;
        }
        checkout_count += 1;
        let step_indent = line.len() - line.trim_start().len();
        let checkout_step = lines[index + 1..]
            .iter()
            .take_while(|line| {
                line.trim().is_empty() || line.len() - line.trim_start().len() > step_indent
            })
            .copied()
            .collect::<Vec<_>>();
        let with_index = checkout_step
            .iter()
            .position(|line| {
                line.len() - line.trim_start().len() == step_indent + 2 && line.trim() == "with:"
            })
            .unwrap_or_else(|| panic!("{name} checkout step should contain a `with` block"));
        let with_indent = step_indent + 2;
        let persists_credentials = checkout_step[with_index + 1..]
            .iter()
            .take_while(|line| {
                line.trim().is_empty() || line.len() - line.trim_start().len() > with_indent
            })
            .any(|line| {
                line.len() - line.trim_start().len() == with_indent + 2
                    && line.trim() == "persist-credentials: false"
            });
        assert!(
            persists_credentials,
            "{name} checkout `with` block must disable persisted credentials"
        );
    }
    assert!(
        checkout_count > 0,
        "{name} workflow should check out source"
    );
}

fn assert_repository_permissions_are_read_only(name: &str, workflow: &str) {
    for raw_line in workflow.lines() {
        let line = raw_line.split('#').next().unwrap_or(raw_line).trim();
        assert!(
            !line.contains("write-all") && (!line.contains(": write") || line == "id-token: write"),
            "{name} workflow must not grant repository write permission: {line}"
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
    let dependabot_config = std::fs::read_to_string(root.join(".github/dependabot.yml"))
        .expect("Dependabot configuration should exist");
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
        assert_checkouts_do_not_persist_credentials(name, workflow);
        assert_repository_permissions_are_read_only(name, workflow);
        assert!(
            workflow.contains("permissions:") && workflow.contains("contents: read"),
            "{name} workflow should default to read-only repository access"
        );
        assert!(
            !workflow.contains("persist-credentials: true"),
            "{name} workflow must not persist checkout credentials"
        );
        assert!(
            !workflow.contains("pull_request_target")
                && !workflow.to_lowercase().contains("auto-merge")
                && !workflow.contains("dependabot[bot]"),
            "{name} workflow must not grant Dependabot updates a review-bypassing auto-merge path"
        );
    }
    assert_pre_commit_revisions_are_sha_pinned(&pre_commit_config);
    assert!(
        !dependabot_config.to_lowercase().contains("auto-merge")
            && !dependabot_config.to_lowercase().contains("automerge"),
        "Dependabot configuration must not enable auto-merge, bypassing human review"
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
    let normalized_graalpy_job = normalize_whitespace(graalpy_job);
    for required in [
        "PYO3_CROSS: \"1\"",
        "PYO3_CROSS_PYTHON_VERSION: \"3.11\"",
        "PYO3_CROSS_PYTHON_IMPLEMENTATION: \"GraalVM\"",
        "RUSTFLAGS: \"-D warnings\"",
    ] {
        assert!(
            graalpy_job.contains(required),
            "GraalPy job should contain {required}"
        );
    }
    assert_eq!(
        graalpy_job.matches("cargo check ").count(),
        4,
        "GraalPy cross-check should run exactly four scoped cargo checks"
    );
    for required in [
        "cargo check --locked --all-features --lib -p pyo3_bindgen_engine",
        "cargo check --locked --features numpy,num-complex --lib -p pyo3_bindgen",
        "cargo check --locked --all-features --bin pyo3_bindgen -p pyo3_bindgen_cli",
        "cargo check --locked -p pyo3_bindgen_macros",
    ] {
        assert!(
            normalized_graalpy_job.contains(required),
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
    assert!(
        release_preflight
            .matches("git status --porcelain=v1 --untracked-files=all")
            .count()
            == 2
            && release_preflight.contains("tree_status=\"$(git status")
            && release_preflight.contains("final_tree_status=\"$(git status")
            && release_preflight.contains("die \"could not inspect working tree\"")
            && release_preflight.contains("die \"could not re-inspect working tree\"")
            && !release_preflight.contains("[[ -z \"$(git status"),
        "release preflight must fail when either working-tree inspection fails"
    );
    let token_check_position = release_preflight
        .find("if [[ -z \"${CARGO_REGISTRY_TOKEN:-}\" ]]")
        .expect("release preflight should require the crates.io token");
    let token_unset_position = release_preflight
        .find("unset CARGO_REGISTRY_TOKEN")
        .expect("release preflight should discard the crates.io token before packaging");
    let package_position = release_preflight
        .find("package --workspace --exclude examples --locked")
        .expect("release preflight should package the workspace");
    assert!(
        token_check_position < token_unset_position && token_unset_position < package_position,
        "release preflight must discard the token after checking it and before package builds"
    );
    assert!(
        release_preflight.contains(
            "final_tag_commit=\"$(git rev-parse --verify \"refs/tags/${expected_tag}^{commit}\")\""
        ) && release_preflight.contains("[[ \"$final_tag_commit\" == \"$head_commit\" ]]")
            && release_preflight
                .contains("local tag ${expected_tag} changed during package verification"),
        "release preflight must recheck local tag identity after packaging"
    );
    let publisher_identity = bounded_section(
        &workspace_publisher,
        "verify_release_identity() {",
        "fetch_remote_checksum() {",
        "workspace publisher",
    );
    for required in [
        "current_head=\"$(git rev-parse --verify \"HEAD^{commit}\")\" ||",
        "[[ \"$current_head\" == \"$release_head\" ]]",
        "tree_status=\"$(git status --porcelain=v1 --untracked-files=all)\" ||",
        "[[ -z \"$tree_status\" ]]",
        "current_tag=\"$(git rev-parse --verify \"refs/tags/${expected_tag}^{commit}\")\" ||",
        "[[ \"$current_tag\" == \"$release_head\" ]]",
        "unset CARGO_REGISTRY_TOKEN",
        "git ls-remote --exit-code \"$public_remote\"",
        "[[ \"$public_tag_commit\" == \"$release_head\" ]]",
    ] {
        assert!(
            publisher_identity.contains(required),
            "publisher identity check should contain {required}"
        );
    }
    assert!(
        workspace_publisher.contains(
            "release_head=\"$(git -C \"$REPOSITORY_ROOT\" rev-parse --verify 'HEAD^{commit}')\" ||"
        ) && workspace_publisher
            .contains("post_preflight_head=\"$(git rev-parse --verify 'HEAD^{commit}')\" ||")
            && workspace_publisher.contains("[[ \"$post_preflight_head\" == \"$release_head\" ]]")
            && workspace_publisher.contains("repository_url")
            && workspace_publisher.contains("public_remote"),
        "publisher must pin repository identity across preflight"
    );
    let publisher_loop = bounded_section(
        &workspace_publisher,
        "for index in \"${!PACKAGES[@]}\"; do",
        "note \"all release crates are present",
        "workspace publisher",
    );
    let publish_command = "\"$CARGO_BIN\" \"+${RUST_TOOLCHAIN}\" publish";
    let before_publish = publisher_loop
        .split_once(publish_command)
        .map(|(before, _)| before)
        .expect("publisher loop should contain cargo publish");
    assert!(
        before_publish.contains(
            "crate_file=\"${target_directory}/package/${package}-${workspace_version}.crate\""
        ),
        "publisher should reconstruct the package archive path inside the publish loop"
    );
    let registry_position = before_publish
        .rfind("fetch_remote_checksum")
        .expect("publisher should recheck crates.io before publishing");
    let archive_position = before_publish
        .rfind("current_checksum=\"$(sha256_file \"$crate_file\")\"")
        .expect("publisher should rehash archive before publishing");
    let identity_position = before_publish
        .rfind("verify_release_identity")
        .expect("publisher should verify identity before publishing");
    assert!(
        registry_position < archive_position && archive_position < identity_position,
        "publisher must verify registry, archive, then repository immediately before mutation"
    );
    assert!(
        publisher_loop.contains(
            "done\n\nverify_release_identity \"after confirming workspace ${workspace_version}\""
        ),
        "publisher must verify release identity once more after all registry confirmations"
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
        publish_workflow
            .contains("description: Exact release tag present in the public repository (vX.Y.Z)")
            && publish_workflow.contains("ref: refs/tags/${{ inputs.tag }}"),
        "publish handoff should require one candidate tag in every repository checkout boundary"
    );
    assert!(
        security_workflow.contains("schedule:") && security_workflow.contains("cargo-deny-action@"),
        "security workflow should refresh advisory evidence on a schedule"
    );
    for required in [
        "pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml",
        "pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml",
        "Cargo.toml.fixture",
        "Cargo.lock.fixture",
        "EmbarkStudios/cargo-deny-action@3c6349835b2b7b196a839186cb8b78e02f7b5f25 # v2.1.1; cargo-deny 0.20.2",
        "arguments: --all-features --config deny.toml",
        "command-arguments: --allow license-exception-not-encountered advisories bans licenses sources",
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
    for line in publish_workflow
        .lines()
        .filter(|line| line.contains("${{ inputs."))
    {
        assert!(
            matches!(
                line.trim(),
                "ref: refs/tags/${{ inputs.tag }}" | "RELEASE_TAG: ${{ inputs.tag }}"
            ),
            "untrusted workflow inputs may only select checkout ref or enter shell through an environment variable: {line}"
        );
    }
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
fn public_dependency_guidance_matches_generated_code_requirements() {
    let Some(root) = workspace_root() else {
        return;
    };
    let pyo3_minor_version = minor_version(&workspace_pyo3_version(&root));
    let release_minor_version = release_minor_version(&root);
    let pyo3_dependency = format!("pyo3 = {{ version = \"{pyo3_minor_version}\"");
    let facade_dependency = format!(
        "pyo3_bindgen = {{ version = \"{release_minor_version}\", features = [\"macros\"] }}"
    );

    let readme = std::fs::read_to_string(root.join("README.md")).expect("README.md should exist");
    let public_docs = std::fs::read_to_string(root.join("pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");

    for (name, document) in [
        ("README", readme.as_str()),
        ("public docs", public_docs.as_str()),
    ] {
        let build_script = bounded_section(document, "Option 1: Build script", "Option 2:", name);
        let macros = bounded_section(document, "Option 2: Procedural macros", "Option 3:", name);

        assert!(
            build_script.contains(&pyo3_dependency),
            "{name} build-script instructions should require direct PyO3 dependency"
        );
        assert!(
            !build_script.contains("pyo3_bindgen::pyo3"),
            "{name} must not claim facade re-export can satisfy generated `::pyo3` paths"
        );
        assert!(
            macros.contains(&pyo3_dependency),
            "{name} macro instructions should require direct PyO3 dependency"
        );
        assert!(
            macros.contains(&facade_dependency),
            "{name} macro instructions should enable macros on the facade crate"
        );
        assert!(
            !macros.contains("pyo3_bindgen_macros =")
                && !macros.contains("add `pyo3_bindgen_macros`"),
            "{name} must not instruct consumers to depend on the internal macro crate"
        );
    }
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
