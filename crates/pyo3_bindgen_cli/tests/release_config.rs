use std::path::{Path, PathBuf};

fn workspace_root() -> Option<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            std::fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .map(Path::to_path_buf)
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
        if reference.trim().starts_with("./.github/workflows/") {
            continue;
        }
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
        .strip_prefix('=')
        .unwrap_or_else(|| panic!("workspace PyO3 dependency should use an exact =X.Y.Z pin"))
        .to_owned()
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
fn workspace_layout_separates_publishable_crates_from_examples() {
    let Some(root) = workspace_root() else {
        return;
    };
    let manifest =
        std::fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest should exist");
    let members = bounded_section(&manifest, "members = [", "]", "workspace manifest");
    let default_members =
        bounded_section(&manifest, "default-members = [", "]", "workspace manifest");

    for package in [
        "pyo3_bindgen",
        "pyo3_bindgen_cli",
        "pyo3_bindgen_engine",
        "pyo3_bindgen_macros",
    ] {
        let package_path = format!("crates/{package}");
        assert!(
            root.join(&package_path).join("Cargo.toml").is_file(),
            "{package} should live under crates/"
        );
        assert!(
            !root.join(package).exists(),
            "{package} should not remain at the workspace root"
        );
        assert!(
            members.contains(&format!("\"{package_path}\""))
                && default_members.contains(&format!("\"{package_path}\"")),
            "{package_path} should be an explicit workspace and default member"
        );
    }

    assert!(
        members.contains("\"examples\"") && !default_members.contains("\"examples\""),
        "examples should be a non-default workspace member"
    );
    let examples_manifest = std::fs::read_to_string(root.join("examples/Cargo.toml"))
        .expect("examples manifest should exist");
    assert!(
        examples_manifest.contains("publish = false"),
        "examples package must remain unpublished"
    );
    for dependency in ["pyo3_bindgen", "pyo3_bindgen_engine", "pyo3_bindgen_macros"] {
        assert!(
            manifest.contains(&format!(
                "{dependency} = {{ path = \"crates/{dependency}\","
            )),
            "{dependency} workspace dependency should use its crates/ path"
        );
    }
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
    let public_docs = std::fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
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
            .join("crates/pyo3_bindgen_engine/tests/fixtures")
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

    for source in [
        "crates/pyo3_bindgen_engine/tests/bindgen.rs",
        "crates/pyo3_bindgen_engine/tests/gymnasium_dogfood.rs",
        "crates/pyo3_bindgen_engine/tests/ir_hierarchy_compile.rs",
        "crates/pyo3_bindgen_engine/tests/module_methods.rs",
        "crates/pyo3_bindgen_engine/tests/property_safety.rs",
        "crates/pyo3_bindgen_engine/tests/schema_ir.rs",
    ] {
        let source_text =
            std::fs::read_to_string(root.join(source)).expect("consumer test source should exist");
        assert!(
            source_text.contains(r#"env!("PYO3_BINDGEN_PYO3_VERSION")"#)
                && source_text.contains(r#"version = "={pyo3_version}""#)
                && !source_text.contains(&format!(r#"version = "{pyo3_version}""#)),
            "{source} temporary consumers must use the exact workspace PyO3 pin",
        );
    }
}

#[cfg(unix)]
#[test]
fn release_scripts_stabilize_relative_tool_overrides_before_chdir() {
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_executable(path: &Path, source: &str) {
        std::fs::write(path, source).expect("wrapper source should be writable");
        let mut permissions = std::fs::metadata(path)
            .expect("wrapper metadata should be readable")
            .permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(path, permissions).expect("wrapper should become executable");
    }

    fn assert_success(name: &str, output: &Output) {
        assert!(
            output.status.success(),
            "{name} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let Some(root) = workspace_root() else {
        return;
    };
    let root = root
        .canonicalize()
        .expect("workspace root should canonicalize");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should follow the Unix epoch")
        .as_nanos();
    let test_directory = TestDirectory(std::env::temp_dir().join(format!(
        "pyo3-bindgen-release-relative-tools-{}-{nonce}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    let tools = test_directory.0.join("tools");
    std::fs::create_dir_all(&tools).expect("wrapper directory should be creatable");
    let cargo_wrapper = tools.join("cargo-wrapper");
    let python_wrapper = tools.join("python-wrapper");
    let git_wrapper = tools.join("git-wrapper");
    let curl_wrapper = tools.join("curl-wrapper");
    let cargo_log = test_directory.0.join("cargo-cwds.log");
    let python_log = test_directory.0.join("python-cwds.log");
    write_executable(
        &cargo_wrapper,
        r#"#!/usr/bin/env bash
set -Eeuo pipefail
printf '%s\n' "$PWD" >> "${RELEASE_TEST_CARGO_LOG:?}"
if [[ "${1:-}" == +* ]]; then
    shift
fi
exec "${RELEASE_TEST_REAL_CARGO:?}" "$@"
"#,
    );
    write_executable(
        &python_wrapper,
        r#"#!/usr/bin/env bash
set -Eeuo pipefail
printf '%s\n' "$PWD" >> "${RELEASE_TEST_PYTHON_LOG:?}"
exec "${RELEASE_TEST_REAL_PYTHON:?}" "$@"
"#,
    );
    write_executable(&git_wrapper, "#!/usr/bin/env bash\nexit 0\n");
    write_executable(&curl_wrapper, "#!/usr/bin/env bash\nexit 0\n");

    let rustc = Command::new("rustc")
        .arg("--version")
        .output()
        .expect("the current Rust compiler should be runnable");
    assert_success("rustc --version", &rustc);
    let rust_version = String::from_utf8_lossy(&rustc.stdout)
        .split_whitespace()
        .nth(1)
        .expect("rustc should report a version")
        .to_owned();
    // The version is only an input for building a valid exact-version toolchain override; this
    // test is about how the release scripts stabilize relative tool paths before `cd`. A
    // pre-release toolchain such as `1.99.0-beta.1` has no exact `X.Y.Z` spelling, so the
    // precondition cannot be met and the honest outcome is a skip, not a failure.
    let exact_version = rust_version.split('.').count() == 3
        && rust_version
            .split('.')
            .all(|component| component.parse::<u64>().is_ok());
    if !exact_version {
        eprintln!(
            "skipping release script override test: rustc reports {rust_version}, not an exact X.Y.Z"
        );
        return;
    }

    let mut python_candidates = Vec::<OsString>::new();
    if let Some(configured) = std::env::var_os("PYO3_PYTHON") {
        python_candidates.push(configured);
    }
    python_candidates.push(OsString::from("python3"));
    let (real_python, python_version) = python_candidates
        .into_iter()
        .find_map(|candidate| {
            let output = Command::new(&candidate)
                .args([
                    "-c",
                    "import sys, sysconfig; print(sys.implementation.name); \
                     print('.'.join(map(str, sys.version_info[:3]))); \
                     print(int(sysconfig.get_config_var('Py_ENABLE_SHARED') == 1))",
                ])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let facts = String::from_utf8(output.stdout).ok()?;
            let mut facts = facts.lines();
            let implementation = facts.next()?;
            let version = facts.next()?;
            let shared = facts.next()?;
            (implementation == "cpython" && shared == "1").then(|| (candidate, version.to_owned()))
        })
        .expect("release script regression needs a shared local CPython");

    let real_cargo = PathBuf::from(env!("CARGO"));
    let real_cargo = if real_cargo.is_absolute() {
        real_cargo
    } else {
        std::env::current_dir()
            .expect("test process should have a current directory")
            .join(real_cargo)
    };
    let rejected_pyo3_overrides = [
        "PYO3_BUILD_EXTENSION_MODULE",
        "PYO3_CONFIG_FILE",
        "PYO3_CROSS",
        "PYO3_CROSS_LIB_DIR",
        "PYO3_CROSS_PYTHON_VERSION",
        "PYO3_CROSS_PYTHON_IMPLEMENTATION",
        "PYO3_NO_PYTHON",
        "PYO3_PRINT_CONFIG",
        "PYO3_USE_ABI3_FORWARD_COMPATIBILITY",
        "PYO3_USE_STABLE_ABI_FORWARD_COMPATIBILITY",
        "UNSAFE_PYO3_SKIP_VERSION_CHECK",
    ];
    let command = |script: &Path, cargo_bin: &str, python_bin: &str| {
        let mut command = Command::new(script);
        command
            .arg("--check")
            .current_dir(&test_directory.0)
            .env("CARGO_BIN", cargo_bin)
            .env("PYTHON_BIN", python_bin)
            .env_remove("GIT_BIN")
            .env_remove("CURL_BIN")
            .env("RELEASE_RUST_TOOLCHAIN", &rust_version)
            .env("RELEASE_PYTHON_VERSION", &python_version)
            .env("RELEASE_TEST_REAL_CARGO", &real_cargo)
            .env("RELEASE_TEST_REAL_PYTHON", &real_python)
            .env("RELEASE_TEST_CARGO_LOG", &cargo_log)
            .env("RELEASE_TEST_PYTHON_LOG", &python_log)
            .env_remove("CARGO_REGISTRY_TOKEN");
        for variable in rejected_pyo3_overrides {
            command.env_remove(variable);
        }
        command
    };

    let preflight = root.join("scripts/release-preflight.sh");
    let publisher = root.join("scripts/publish-workspace.sh");
    let relative_cargo = "./tools/cargo-wrapper";
    let relative_python = "./tools/python-wrapper";
    let mut relative_preflight = command(&preflight, relative_cargo, relative_python);
    relative_preflight.env("GIT_BIN", "./tools/git-wrapper");
    let output = relative_preflight
        .output()
        .expect("relative-wrapper preflight should run");
    assert_success("release preflight with relative wrappers", &output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("check OK"),
        "preflight should reach its post-chdir check result"
    );

    let mut relative_publisher = command(&publisher, relative_cargo, relative_python);
    relative_publisher
        .env("GIT_BIN", "./tools/git-wrapper")
        .env("CURL_BIN", "./tools/curl-wrapper");
    let output = relative_publisher
        .output()
        .expect("relative-wrapper publisher should run");
    assert_success("workspace publisher with relative wrappers", &output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("check OK"),
        "publisher and its inherited preflight should reach their check results"
    );

    let original_path = std::env::var_os("PATH").unwrap_or_default();
    let mut lookup_paths = vec![tools.clone()];
    lookup_paths.extend(std::env::split_paths(&original_path));
    let lookup_path =
        std::env::join_paths(lookup_paths).expect("wrapper PATH should be representable");
    let mut bare_lookup = command(&preflight, "cargo-wrapper", "python-wrapper");
    bare_lookup.env("PATH", lookup_path);
    let output = bare_lookup
        .output()
        .expect("bare PATH-wrapper preflight should run");
    assert_success("release preflight with bare PATH wrappers", &output);

    let not_executable = tools.join("not-executable");
    std::fs::write(&not_executable, "#!/usr/bin/env bash\nexit 0\n")
        .expect("non-executable fixture should be writable");
    let output = command(&preflight, "./tools/not-executable", relative_python)
        .output()
        .expect("non-executable override check should run");
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("not an executable file"),
        "non-executable override must fail closed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let mut function_override = command(&preflight, "release_test_cargo_function", relative_python);
    function_override.env(
        "BASH_FUNC_release_test_cargo_function%%",
        "() { return 0; }",
    );
    let output = function_override
        .output()
        .expect("function-only override check should run");
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr)
                .contains("required executable not found in PATH"),
        "function-only override must fail closed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let mut git_function_override = command(&preflight, relative_cargo, relative_python);
    git_function_override
        .env("GIT_BIN", "release_test_git_function")
        .env("BASH_FUNC_release_test_git_function%%", "() { return 0; }");
    let output = git_function_override
        .output()
        .expect("function-only Git override check should run");
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr)
                .contains("required executable not found in PATH"),
        "function-only Git override must fail closed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let mut curl_function_override = command(&publisher, relative_cargo, relative_python);
    curl_function_override
        .env("CURL_BIN", "release_test_curl_function")
        .env("BASH_FUNC_release_test_curl_function%%", "() { return 0; }");
    let output = curl_function_override
        .output()
        .expect("function-only curl override check should run");
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr)
                .contains("required executable not found in PATH"),
        "function-only curl override must fail closed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let cargo_cwds = std::fs::read_to_string(&cargo_log).expect("cargo wrapper log should exist");
    let cargo_cwds = cargo_cwds.lines().collect::<Vec<_>>();
    assert!(
        cargo_cwds.len() >= 4
            && cargo_cwds
                .iter()
                .all(|directory| Path::new(directory) == root),
        "every Cargo wrapper invocation should survive the scripts' chdir: {cargo_cwds:?}"
    );
    let python_cwds =
        std::fs::read_to_string(&python_log).expect("Python wrapper log should exist");
    assert!(
        python_cwds
            .lines()
            .any(|directory| Path::new(directory) == root),
        "Python wrapper should be reusable after chdir: {python_cwds:?}"
    );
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
    let cargo_deny_workflow =
        std::fs::read_to_string(root.join(".github/workflows/cargo-deny.yml"))
            .expect("reusable cargo-deny workflow should exist");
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
    let release_common = std::fs::read_to_string(root.join("scripts/release-common.sh"))
        .expect("shared release policy should exist");

    for (name, script) in [
        ("release preflight", release_preflight.as_str()),
        ("workspace publisher", workspace_publisher.as_str()),
    ] {
        assert!(
            script.contains("source \"${SCRIPT_DIR}/release-common.sh\""),
            "{name} should source the shared release policy"
        );
        assert!(
            !script.contains("resolve_executable()")
                && !script.contains("reject_pyo3_environment_overrides()")
                && !script.contains("metadata = json.load(sys.stdin)"),
            "{name} should not duplicate shared release-policy implementations"
        );
    }
    assert!(
        release_common.contains("metadata = json.load(sys.stdin)")
            && release_preflight.contains(
                "release_common_workspace_metadata \"$CARGO_BIN\" \"$PYTHON_BIN\" \"$RUST_TOOLCHAIN\" sorted"
            )
            && workspace_publisher.contains(
                "release_common_workspace_metadata \"$CARGO_BIN\" \"$PYTHON_BIN\" \"$RUST_TOOLCHAIN\""
            ),
        "both release entrypoints should use the shared manifest validator"
    );

    for variable in [
        "PYO3_BUILD_EXTENSION_MODULE",
        "PYO3_CONFIG_FILE",
        "PYO3_CROSS",
        "PYO3_CROSS_LIB_DIR",
        "PYO3_CROSS_PYTHON_VERSION",
        "PYO3_CROSS_PYTHON_IMPLEMENTATION",
        "PYO3_NO_PYTHON",
        "PYO3_PRINT_CONFIG",
        "PYO3_USE_ABI3_FORWARD_COMPATIBILITY",
        "PYO3_USE_STABLE_ABI_FORWARD_COMPATIBILITY",
        "UNSAFE_PYO3_SKIP_VERSION_CHECK",
    ] {
        assert!(
            release_common.contains(variable),
            "shared release policy must reject the PyO3 override {variable}"
        );
    }

    for (name, workflow) in [
        ("Rust", rust_workflow.as_str()),
        ("pre-commit", pre_commit_workflow.as_str()),
        ("security", security_workflow.as_str()),
        ("publish", publish_workflow.as_str()),
        ("cargo-deny", cargo_deny_workflow.as_str()),
    ] {
        assert_actions_are_sha_pinned(name, workflow);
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
    for (name, workflow) in [
        ("Rust", rust_workflow.as_str()),
        ("pre-commit", pre_commit_workflow.as_str()),
        ("publish", publish_workflow.as_str()),
        ("cargo-deny", cargo_deny_workflow.as_str()),
    ] {
        assert_checkouts_do_not_persist_credentials(name, workflow);
    }
    assert!(
        security_workflow.contains("workflow_call:")
            && security_workflow.contains("uses: ./.github/workflows/cargo-deny.yml")
            && !security_workflow.contains("- uses: actions/checkout@"),
        "security workflow should be validated as a local reusable caller"
    );
    assert!(
        cargo_deny_workflow.contains("workflow_call:"),
        "cargo-deny workflow should be reusable"
    );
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
    assert!(
        rust_workflow.contains(
            r#"pyo3 = { version = "%s", default-features = false, features = ["py-clone"] }"#
        ) && rust_workflow.contains(r#""${pyo3_requirement}" > Cargo.toml"#),
        "the compile-sweep warmup must preserve the exact workspace PyO3 requirement"
    );
    assert!(
        !rust_workflow.contains(r#"pyo3 = { version = "=%s""#),
        "the compile-sweep warmup must not prepend a second `=` to the workspace requirement"
    );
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
            && release_common.contains("PINNED_RUST_TOOLCHAIN=\"1.97.0\"")
            && release_preflight.contains("RELEASE_RUST_TOOLCHAIN:-${PINNED_RUST_TOOLCHAIN}")
            && workspace_publisher.contains("RELEASE_RUST_TOOLCHAIN:-${PINNED_RUST_TOOLCHAIN}")
            && release_preflight.contains("release_common_validate_release_versions")
            && workspace_publisher.contains("release_common_validate_release_versions")
            && !release_preflight.contains("+stable")
            && !workspace_publisher.contains("+stable"),
        "release packaging and publication should use one exact Rust toolchain"
    );
    assert!(
        publish_workflow.contains("RELEASE_PYTHON_VERSION: \"3.10.20\"")
            && release_common.contains("PINNED_PYTHON_VERSION=\"3.10.20\"")
            && release_preflight.contains("RELEASE_PYTHON_VERSION:-${PINNED_PYTHON_VERSION}")
            && workspace_publisher.contains("RELEASE_PYTHON_VERSION:-${PINNED_PYTHON_VERSION}")
            && release_common.contains("sys.implementation.name")
            && release_common.contains("release requires CPython")
            && release_common.contains("Py_ENABLE_SHARED")
            && release_common.contains("Py_ENABLE_SHARED\") == 1")
            && release_common.contains("release requires a shared, linkable CPython")
            && release_common.contains("export PYO3_PYTHON")
            && release_preflight.contains(
                "release_common_validate_python \"$PYTHON_BIN\" \"$PYTHON_VERSION\" true"
            )
            && workspace_publisher.contains(
                "release_common_validate_python \"$PYTHON_BIN\" \"$PYTHON_VERSION\" false"
            ),
        "release packaging should use one exact shared Python interpreter"
    );
    let version_validation = bounded_section(
        &release_common,
        "release_common_validate_release_versions() {",
        "release_common_validate_python() {",
        "shared release policy",
    );
    for required in [
        "[[ \"$rust_toolchain\" == \"$PINNED_RUST_TOOLCHAIN\" ]]",
        "normal release requires RELEASE_RUST_TOOLCHAIN=${PINNED_RUST_TOOLCHAIN}",
        "[[ \"$python_version\" == \"$PINNED_PYTHON_VERSION\" ]]",
        "normal release requires RELEASE_PYTHON_VERSION=${PINNED_PYTHON_VERSION}",
    ] {
        assert!(
            version_validation.contains(required),
            "shared release policy should enforce checked-in release pins in normal mode: {required}"
        );
    }
    for (name, script) in [
        ("release preflight", release_preflight.as_str()),
        ("workspace publisher", workspace_publisher.as_str()),
    ] {
        assert!(
            script.contains(
                "--check accepts exact-version overrides for local structural validation"
            ),
            "{name} should document that only check mode permits exact-version overrides"
        );
    }
    assert!(
        release_preflight.contains("--locked")
            && workspace_publisher.contains("--locked")
            && !workspace_publisher.contains("--no-verify"),
        "release scripts must preserve lockfile and package verification gates"
    );
    assert!(
        release_preflight
            .matches("\"$GIT_BIN\" status --porcelain=v1 --untracked-files=all")
            .count()
            == 2
            && release_preflight.contains(r#"tree_status="$("$GIT_BIN" status"#)
            && release_preflight.contains(r#"final_tree_status="$("$GIT_BIN" status"#)
            && release_preflight.contains("die \"could not inspect working tree\"")
            && release_preflight.contains("die \"could not re-inspect working tree\"")
            && !release_preflight.contains(r#"[[ -z "$("$GIT_BIN" status"#),
        "release preflight must fail when either working-tree inspection fails"
    );
    let token_check_position = release_preflight
        .find("if [[ -z \"${CARGO_REGISTRY_TOKEN:-}\" ]]")
        .expect("release preflight should require the crates.io token");
    let token_unset_position = release_preflight
        .find("unset CARGO_REGISTRY_TOKEN")
        .expect("release preflight should discard the crates.io token before packaging");
    let package_position = release_preflight
        .find("package --workspace --exclude pyo3_bindgen_examples --locked")
        .expect("release preflight should package the workspace");
    assert!(
        token_check_position < token_unset_position && token_unset_position < package_position,
        "release preflight must discard the token after checking it and before package builds"
    );
    assert!(
        release_preflight.contains(
            r#"final_tag_commit="$("$GIT_BIN" rev-parse --verify "refs/tags/${expected_tag}^{commit}")""#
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
        r#"current_head="$("$GIT_BIN" rev-parse --verify "HEAD^{commit}")" ||"#,
        "[[ \"$current_head\" == \"$release_head\" ]]",
        r#"tree_status="$("$GIT_BIN" status --porcelain=v1 --untracked-files=all)" ||"#,
        "[[ -z \"$tree_status\" ]]",
        r#"current_tag="$("$GIT_BIN" rev-parse --verify "refs/tags/${expected_tag}^{commit}")" ||"#,
        "[[ \"$current_tag\" == \"$release_head\" ]]",
        "unset CARGO_REGISTRY_TOKEN",
        "\"$GIT_BIN\" ls-remote --exit-code \"$public_remote\"",
        "[[ \"$public_tag_commit\" == \"$release_head\" ]]",
    ] {
        assert!(
            publisher_identity.contains(required),
            "publisher identity check should contain {required}"
        );
    }
    assert!(
        workspace_publisher.contains(
            r#"release_head="$("$GIT_BIN" -C "$REPOSITORY_ROOT" rev-parse --verify 'HEAD^{commit}')" ||"#
        ) && workspace_publisher
            .contains(r#"post_preflight_head="$("$GIT_BIN" rev-parse --verify 'HEAD^{commit}')" ||"#)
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
        security_workflow.contains("schedule:")
            && cargo_deny_workflow.contains("cargo-deny-action@"),
        "security workflow should refresh advisory evidence on a schedule"
    );
    for required in [
        "crates/pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml",
        "crates/pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml",
        "Cargo.toml.fixture",
        "Cargo.lock.fixture",
        "EmbarkStudios/cargo-deny-action@3c6349835b2b7b196a839186cb8b78e02f7b5f25 # v2.1.1; cargo-deny 0.20.2",
        "arguments: --all-features --config deny.toml",
        "command-arguments: --allow license-exception-not-encountered advisories bans licenses sources",
    ] {
        assert!(
            cargo_deny_workflow.contains(required),
            "reusable dependency checks should cover {required}"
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
    let public_docs = std::fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");
    let notes = release_notes(&root, &release_minor_version(&root));

    let dependency_snippet = format!("pyo3 = {{ version = \"{pyo3_minor_version}\"");
    let api_snippet = format!("targets the `pyo3` `{pyo3_minor_version}` API");
    let release_notes_snippet = format!("PyO3 `{pyo3_minor_version}`");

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
    let public_docs = std::fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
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
