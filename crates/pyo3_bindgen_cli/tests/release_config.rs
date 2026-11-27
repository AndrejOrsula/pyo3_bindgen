use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{env, fs, process};
use yaml_rust2::{Yaml, YamlLoader};

#[path = "support/owned_temp.rs"]
mod owned_temp;

fn workspace_root() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source_tree_shape = manifest_dir
        .file_name()
        .is_some_and(|name| name == "pyo3_bindgen_cli")
        && manifest_dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "crates");
    if source_tree_shape {
        let root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("CLI source-tree manifest must have a workspace parent");
        let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap_or_else(|error| {
            panic!(
                "release configuration tests require the source workspace manifest {}: {error}",
                root.join("Cargo.toml").display()
            )
        });
        assert!(
            manifest.contains("[workspace]"),
            "release configuration tests require a [workspace] manifest at {}",
            root.join("Cargo.toml").display()
        );
        return Some(root.to_path_buf());
    }

    let root = manifest_dir.ancestors().find(|directory| {
        fs::read_to_string(directory.join("Cargo.toml"))
            .is_ok_and(|manifest| manifest.contains("[workspace]"))
    });
    if let Some(root) = root {
        return Some(root.to_path_buf());
    }

    assert!(
        env::var_os("PYO3_BINDGEN_REQUIRE_WORKSPACE").is_none(),
        "release configuration tests require the source workspace; packaged-archive runs may omit it only when PYO3_BINDGEN_REQUIRE_WORKSPACE is unset"
    );
    eprintln!(
        "SKIP release_config: source workspace unavailable (expected for an installed package archive)"
    );
    None
}

fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bounded_section<'a>(document: &'a str, start: &str, end: &str, name: &str) -> &'a str {
    document
        .split_once(start)
        .and_then(|(_, remainder)| remainder.split_once(end))
        .map_or_else(
            || panic!("{name} should contain a bounded {start} section"),
            |(section, _)| section,
        )
}

fn usage_build_tutorials(usage: &str) -> [(&'static str, &str); 2] {
    [
        (
            "live",
            bounded_section(usage, "Option 1: Build script", "Option 2:", "usage guide"),
        ),
        (
            "schema",
            bounded_section(
                usage,
                "### Reproducible schema builds",
                "## Static interface stubs",
                "usage guide",
            ),
        ),
    ]
}

fn parse_yaml(name: &str, source: &str) -> Yaml {
    let mut documents = YamlLoader::load_from_str(source)
        .unwrap_or_else(|error| panic!("{name} should be valid YAML: {error}"));
    assert_eq!(
        documents.len(),
        1,
        "{name} should contain one YAML document"
    );
    documents.remove(0)
}

fn workflow_step<'a>(workflow: &'a Yaml, job_name: &str, step_name: &str) -> &'a Yaml {
    workflow["jobs"][job_name]["steps"]
        .as_vec()
        .unwrap_or_else(|| panic!("workflow {job_name} job should have steps"))
        .iter()
        .find(|step| step["name"].as_str() == Some(step_name))
        .unwrap_or_else(|| panic!("workflow {job_name} should contain step {step_name}"))
}

fn workflow_job<'a>(workflow: &'a Yaml, name: &str) -> &'a Yaml {
    let job = &workflow["jobs"][name];
    assert_ne!(
        job,
        &Yaml::BadValue,
        "workflow should contain a top-level {name} job"
    );
    job
}

fn workflow_job_steps(job: &Yaml) -> &[Yaml] {
    match job["steps"].as_vec() {
        Some(steps) => steps,
        None if job["steps"].is_badvalue() => &[],
        None => panic!("workflow job steps should be a sequence"),
    }
}

fn workflow_job_runs(job: &Yaml) -> Vec<&str> {
    workflow_job_steps(job)
        .iter()
        .filter_map(|step| step["run"].as_str())
        .collect()
}

fn workflow_job_uses(job: &Yaml, action: &str) -> bool {
    workflow_job_steps(job).iter().any(|step| {
        step["uses"]
            .as_str()
            .is_some_and(|uses| uses.starts_with(action))
    })
}

fn workflow_job_use_count(job: &Yaml, action_prefix: &str) -> usize {
    workflow_job_steps(job)
        .iter()
        .filter(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with(action_prefix))
        })
        .count()
}

fn workflow_job_has_continued_step(job: &Yaml) -> bool {
    !job["continue-on-error"].is_badvalue()
        || workflow_job_steps(job)
            .iter()
            .any(|step| !step["continue-on-error"].is_badvalue())
}

/// Returns a `permissions` mapping as `(scope, level)` pairs in document order.
fn permission_names(permissions: &Yaml) -> Option<Vec<(&str, &str)>> {
    permissions.as_hash().map(|entries| {
        entries
            .iter()
            .filter_map(|(name, level)| Some((name.as_str()?, level.as_str()?)))
            .collect()
    })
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
        if reference.trim().starts_with("./.github/workflows/")
            || reference.trim().starts_with("./.github/actions/")
        {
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

fn assert_cache_follows_toolchain(name: &str, job: &Yaml) {
    let steps = workflow_job_steps(job);
    let toolchain_position = steps
        .iter()
        .rposition(|step| step["uses"].as_str() == Some("./.github/actions/setup-rust"))
        .unwrap_or_else(|| panic!("{name} should provision a Rust toolchain"));
    let cache_position = steps
        .iter()
        .position(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("Swatinem/rust-cache@"))
        })
        .unwrap_or_else(|| panic!("{name} should use the shared Rust cache"));
    assert!(
        toolchain_position < cache_position,
        "{name} must initialize the Rust toolchain before the Rust cache"
    );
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
    fs::read_to_string(root.join("Cargo.toml")).expect("workspace Cargo.toml should exist")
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
    fs::read_to_string(release_notes_path(root, release_minor_version))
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
        fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest should exist");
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
    let examples_manifest = fs::read_to_string(root.join("examples/Cargo.toml"))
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

    let readme = fs::read_to_string(root.join("README.md")).expect("README.md should exist");
    let usage = fs::read_to_string(root.join("docs/USAGE.md")).expect("docs/USAGE.md should exist");
    let public_docs = fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");
    let notes = release_notes(&root, &release_minor_version);

    let version_note = format!("Version `{release_minor_version}` of `pyo3_bindgen`");
    let dependency_snippet = format!("pyo3_bindgen = {{ version = \"{release_minor_version}\"");
    let release_notes_heading = format!("# pyo3_bindgen {release_minor_version} Release Notes");

    assert!(
        readme.contains(&version_note),
        "README API compatibility note should track workspace package and PyO3 versions"
    );
    let usage_url = format!(
        "https://github.com/AndrejOrsula/pyo3_bindgen/blob/v{workspace_version}/docs/USAGE.md"
    );
    assert!(
        readme.contains(&usage_url),
        "README tagged usage guide link should track workspace package version"
    );
    for (name, tutorial) in usage_build_tutorials(&usage) {
        assert!(
            tutorial.contains(&format!("pyo3_bindgen = \"={workspace_version}\"")),
            "usage guide {name} tutorial should pin the workspace package version"
        );
    }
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

    for fixture in [
        "compile_sweep_consumer",
        "num_complex_consumer",
        "numpy_consumer",
    ] {
        let fixture = root
            .join("crates/pyo3_bindgen_engine/tests/fixtures")
            .join(fixture);
        let manifest = fs::read_to_string(fixture.join("Cargo.toml.fixture"))
            .expect("feature consumer manifest should exist");
        let lock = fs::read_to_string(fixture.join("Cargo.lock.fixture"))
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
            fs::read_to_string(root.join(source)).expect("consumer test source should exist");
        assert!(
            source_text.contains(r#"env!("PYO3_BINDGEN_PYO3_VERSION")"#)
                && source_text.contains(r#"version = "={pyo3_version}""#)
                && !source_text.contains(&format!(r#"version = "{pyo3_version}""#)),
            "{source} temporary consumers must use the exact workspace PyO3 pin",
        );
    }
}

/// The `0.N` or `0.N.M` version literal that directly follows `start`, separated from it
/// only by punctuation (including string-literal escapes), whitespace, and the words
/// `version` or `Some`.
fn pyo3_version_after(line: &str, start: usize) -> Option<&str> {
    let rest = &line[start..];
    let index = rest.find("0.")?;
    let gap = rest[..index].replace("version", "").replace("Some", "");
    if !gap
        .chars()
        .all(|character| " ={}\\\"'-:,()[]".contains(character))
    {
        return None;
    }
    let literal = &rest[index..];
    let end = literal
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
        .unwrap_or(literal.len());
    let literal = literal[..end].trim_end_matches('.');
    let parts = literal.split('.').collect::<Vec<_>>();
    ((2..=3).contains(&parts.len()) && parts.iter().all(|part| !part.is_empty())).then_some(literal)
}

/// Every `PyO3` release named next to a `pyo3`, `pyo3-*`, or `pyo3_version` anchor in a
/// tracked file, and every `pyo3*` package in a lockfile fixture, must match the workspace
/// pin, so a `PyO3` upgrade cannot leave a stale copy behind.
#[test]
fn every_tracked_pyo3_version_matches_the_workspace_pin() {
    let Some(root) = workspace_root() else {
        return;
    };
    let version = workspace_pyo3_version(&root);
    let series = version
        .rsplit_once('.')
        .map(|(series, _)| series.to_owned())
        .expect("the workspace PyO3 pin has three parts");
    let listing = process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files should run");
    assert!(listing.status.success(), "git ls-files failed: {listing:?}");
    let listing = String::from_utf8(listing.stdout).expect("tracked paths should be UTF-8");
    // History and synthetic-manifest parsers name other PyO3 releases on purpose.
    let exempt = [
        "Cargo.lock",
        "crates/pyo3_bindgen_engine/tests/build_metadata.rs",
    ];
    let mut checked = 0_usize;
    let mut stale = Vec::new();
    let tracked_paths = listing
        .split('\0')
        .filter(|path| !path.is_empty() && !exempt.contains(path));
    for path in tracked_paths {
        let Ok(source) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        let lockfile = path.ends_with("Cargo.lock.fixture");
        let mut package = "";
        for (number, line) in source.lines().enumerate() {
            if lockfile {
                if let Some(name) = line.strip_prefix("name = \"") {
                    package = name.trim_end_matches('"');
                } else if let Some(locked) = line.strip_prefix("version = \"") {
                    let locked = locked.trim_end_matches('"');
                    if package == "pyo3" || package.starts_with("pyo3-") {
                        checked += 1;
                        if locked != version {
                            stale.push(format!("{path}:{}: {package} {locked}", number + 1));
                        }
                    }
                }
                continue;
            }
            let lower = line.to_ascii_lowercase();
            for (start, _) in lower.match_indices("pyo3") {
                let rest = &lower[start + 4..];
                let anchor = if rest.starts_with("_version") {
                    start + 12
                } else if rest.starts_with('_')
                    || rest.starts_with(|c: char| c.is_ascii_alphanumeric())
                {
                    continue;
                } else {
                    start + 4
                };
                let Some(found) = pyo3_version_after(line, anchor) else {
                    continue;
                };
                checked += 1;
                let expected = if found.split('.').count() == 3 {
                    &version
                } else {
                    &series
                };
                if found != expected {
                    stale.push(format!("{path}:{}: {}", number + 1, line.trim()));
                }
            }
        }
    }
    assert!(
        checked > 20,
        "the sweep found only {checked} PyO3 version copies"
    );
    assert!(
        stale.is_empty(),
        "PyO3 version copies differ from the workspace pin {version}:\n{}",
        stale.join("\n")
    );
}

/// Dependabot must update every directory that has its own Cargo manifest and lockfile, and
/// hold each major that needs a newer Rust than the workspace MSRV, so example lockfiles do
/// not drift unseen and held majors do not keep reopening pull requests.
#[test]
fn dependabot_covers_every_cargo_lockfile_and_holds_msrv_majors() {
    let Some(root) = workspace_root() else {
        return;
    };
    let listing = process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z"])
        .output()
        .expect("git ls-files should run");
    assert!(listing.status.success(), "git ls-files failed: {listing:?}");
    let listing = String::from_utf8(listing.stdout).expect("tracked paths should be UTF-8");
    // A lockfile without a manifest beside it is a template, such as the playground's
    // curated lock, which Dependabot cannot update.
    let mut lock_directories = listing
        .split('\0')
        .filter_map(|path| path.strip_suffix("Cargo.lock"))
        .filter(|directory| directory.is_empty() || directory.ends_with('/'))
        .filter(|directory| root.join(directory).join("Cargo.toml").is_file())
        .map(|directory| format!("/{}", directory.trim_end_matches('/')))
        .collect::<Vec<_>>();
    lock_directories.sort();

    let config = fs::read_to_string(root.join(".github/dependabot.yml"))
        .expect("Dependabot configuration should exist");
    let config = parse_yaml("Dependabot configuration", &config);
    let cargo_updates = config["updates"]
        .as_vec()
        .expect("Dependabot configuration should list updates")
        .iter()
        .filter(|update| update["package-ecosystem"].as_str() == Some("cargo"))
        .collect::<Vec<_>>();
    let mut covered = cargo_updates
        .iter()
        .flat_map(|update| {
            update["directory"].as_str().into_iter().chain(
                update["directories"]
                    .as_vec()
                    .into_iter()
                    .flatten()
                    .filter_map(Yaml::as_str),
            )
        })
        .collect::<Vec<_>>();
    covered.sort_unstable();
    assert_eq!(
        covered, lock_directories,
        "Dependabot Cargo updates must cover exactly the directories with a manifest and lockfile"
    );

    let manifest =
        fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest should exist");
    let msrv = manifest
        .split_once("rust-version = \"")
        .and_then(|(_, version)| version.split_once('"'))
        .map(|(version, _)| version)
        .expect("workspace rust-version should be declared");
    // Review these version holds when the workspace MSRV changes.
    assert_eq!(
        msrv, "1.85",
        "the Dependabot holds were chosen for Rust 1.85; recheck them for the new MSRV"
    );
    let holds = [
        ("typed-builder", ">= 0.23"),
        ("criterion", ">= 0.8"),
        ("sha2", ">= 0.11"),
        ("tree-sitter", ">= 0.27"),
    ];
    for update in cargo_updates {
        let ignored = update["ignore"].as_vec().map_or(&[][..], Vec::as_slice);
        for (dependency, versions) in holds {
            assert!(
                ignored.iter().any(|entry| {
                    entry["dependency-name"].as_str() == Some(dependency)
                        && entry["versions"].as_vec().is_some_and(|ranges| {
                            ranges.iter().any(|range| range.as_str() == Some(versions))
                        })
                }),
                "Dependabot Cargo updates must ignore {dependency} {versions}, held by the MSRV"
            );
        }
    }
}

#[test]
fn duplicated_pyo3_pins_track_the_workspace_version() {
    let Some(root) = workspace_root() else {
        return;
    };
    let version = workspace_pyo3_version(&root);
    let exact_pin = format!(r#"version = "={version}""#);

    for (path, expected) in [
        (
            "crates/pyo3_bindgen_engine/tests/fixtures/compile_sweep_consumer/Cargo.toml.fixture",
            1,
        ),
        (
            "crates/pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml.fixture",
            1,
        ),
        (
            "crates/pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml.fixture",
            1,
        ),
        ("examples/playground/Cargo.toml", 1),
        ("examples/playground/compiler/Cargo.toml", 1),
        ("docs/USAGE.md", 4),
    ] {
        let source = fs::read_to_string(root.join(path))
            .unwrap_or_else(|error| panic!("{path} should be readable: {error}"));
        assert_eq!(
            source.matches(&exact_pin).count(),
            expected,
            "{path} should contain {expected} exact workspace PyO3 pin(s)"
        );
    }

    let workspace =
        fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest should be readable");
    for dependency in ["pyo3", "pyo3-build-config"] {
        assert!(
            workspace.contains(&format!(r#"{dependency} = {{ version = "={version}""#)),
            "workspace {dependency} pin should track PyO3 {version}"
        );
    }

    for (path, pin) in [
        (
            "examples/playground/build-curated.py",
            format!(r#"PYO3_VERSION = "{version}""#),
        ),
        (
            "examples/playground/build-compiler.py",
            format!(r#""pyo3_version": "{version}""#),
        ),
        (
            "examples/playground/site/compiler-worker.js",
            format!("pyo3_version: '{version}'"),
        ),
        (
            "examples/playground/site/playground.py",
            format!(r#"or "{version}""#),
        ),
    ] {
        let source = fs::read_to_string(root.join(path))
            .unwrap_or_else(|error| panic!("{path} should be readable: {error}"));
        assert!(source.contains(&pin), "{path} should use PyO3 {version}");
    }
}

/// `(name, version) -> checksum` for every registry package in a Cargo lockfile.
fn locked_registry_packages(lock: &str) -> BTreeMap<(String, String), String> {
    let field = |entry: &str, key: &str| {
        entry.lines().find_map(|line| {
            line.strip_prefix(key)
                .and_then(|value| value.strip_prefix(" = \""))
                .and_then(|value| value.strip_suffix('"'))
                .map(str::to_owned)
        })
    };
    lock.split("[[package]]")
        .skip(1)
        .filter_map(|entry| {
            field(entry, "source").filter(|source| source.starts_with("registry+"))?;
            Some((
                (field(entry, "name")?, field(entry, "version")?),
                field(entry, "checksum")?,
            ))
        })
        .collect()
}

#[test]
fn compile_sweep_fixture_lock_matches_the_workspace_lock() {
    let Some(root) = workspace_root() else {
        return;
    };
    let workspace_lock = locked_registry_packages(
        &fs::read_to_string(root.join("Cargo.lock"))
            .expect("workspace Cargo.lock should be readable"),
    );
    let fixture_lock = locked_registry_packages(
        &fs::read_to_string(root.join(
            "crates/pyo3_bindgen_engine/tests/fixtures/compile_sweep_consumer/Cargo.lock.fixture",
        ))
        .expect("compile-sweep consumer lockfile should exist"),
    );

    assert!(
        fixture_lock.contains_key(&("pyo3".to_owned(), workspace_pyo3_version(&root))),
        "the compile-sweep lockfile should resolve the workspace PyO3 version"
    );
    for (package, checksum) in &fixture_lock {
        assert_eq!(
            workspace_lock.get(package),
            Some(checksum),
            "compile-sweep lockfile package {} {} must match the workspace lockfile",
            package.0,
            package.1,
        );
    }
}

#[cfg(unix)]
struct ReleaseTagFixture(PathBuf);

#[cfg(unix)]
impl Drop for ReleaseTagFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
impl ReleaseTagFixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "pyo3-bindgen-release-tag-{}-{nonce}-{}",
            process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("tag fixture directory should be creatable");
        Self(path)
    }

    fn bash(&self, root: &Path, script: &str) -> process::Command {
        let mut command = process::Command::new("bash");
        command
            .args(["-p", "-c", script])
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CEILING_DIRECTORIES",
                self.0.parent().expect("tag fixture should have a parent"),
            )
            .env("RELEASE_COMMON", root.join("scripts/release-common.sh"));
        command
    }
}

#[cfg(unix)]
#[test]
fn release_local_tag_resolver_requires_exact_tag_ref() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseTagFixture::new();
    let output = fixture
        .bash(
            &root,
            r#"set -Eeuo pipefail
source "$RELEASE_COMMON"
die() { printf '%s\n' "$*" >&2; exit 1; }
git init --quiet --template= --object-format=sha1
git config user.name 'Release Test'
git config user.email release-test@example.invalid
git commit --quiet --allow-empty -m fixture
git tag v1.2.3
git tag -a v1.2.4 -m annotated
git branch refs/tags/v9.9.9
head_commit="$(git rev-parse --verify 'HEAD^{commit}')"
for tag in v1.2.3 v1.2.4; do
    tag_commit="$(release_common_resolve_local_tag_commit git "$tag")" || die "could not resolve $tag"
    [[ "$tag_commit" == "$head_commit" ]] || die "$tag did not peel to HEAD"
done
old_commit="$(git rev-parse --verify 'refs/tags/v9.9.9^{commit}')"
[[ "$old_commit" == "$head_commit" ]] || die 'old lookup should resolve the branch to HEAD'
if tag_commit="$(release_common_resolve_local_tag_commit git v9.9.9)" || [[ -n "$tag_commit" ]]; then
    die 'local tag lookup must reject the branch in place of a missing tag'
fi
"#,
        )
        .output()
        .expect("local tag resolver subprocess should run");
    assert!(
        output.status.success(),
        "local tag lookup must peel exact tag refs and reject lookalike branches\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn release_remote_tag_resolver_rejects_rewritten_url() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseTagFixture::new();
    let output = fixture
        .bash(
            &root,
            r#"set -Eeuo pipefail
source "$RELEASE_COMMON"
die() { printf '%s\n' "$*" >&2; exit 1; }
tag_commit="$(release_common_resolve_remote_tag_commit git "${PINNED_PUBLIC_REPOSITORY_URL}.git" v0.6.0 "public tag")"
printf '%s\n' "$tag_commit"
"#,
        )
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "url.https://mirror.invalid/.insteadOf")
        .env("GIT_CONFIG_VALUE_0", "https://github.com/")
        // Keep this test offline even if the URL check regresses.
        .env("GIT_ALLOW_PROTOCOL", "")
        .output()
        .expect("remote tag resolver subprocess should run");
    assert!(
        !output.status.success()
            && output.stdout.is_empty()
            && String::from_utf8_lossy(&output.stderr).contains(
                "public tag: Git rewrote remote URL https://github.com/AndrejOrsula/pyo3_bindgen.git to https://mirror.invalid/AndrejOrsula/pyo3_bindgen.git"
            ),
        "remote tag lookup must reject Git URL rewrites\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn release_remote_tag_parser_accepts_only_lightweight_or_annotated_tags() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_executable(path: &Path, source: &str) {
        fs::write(path, source).expect("fake Git source should be writable");
        let mut permissions = fs::metadata(path)
            .expect("fake Git metadata should be readable")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).expect("fake Git should become executable");
    }

    let Some(root) = workspace_root() else {
        return;
    };
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should follow the Unix epoch")
        .as_nanos();
    let test_directory = TestDirectory(env::temp_dir().join(format!(
        "pyo3-bindgen-release-tag-parser-{}-{nonce}-{}",
        process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    fs::create_dir_all(&test_directory.0).expect("parser test directory should be creatable");
    let fake_git = test_directory.0.join("fake-git");
    let git_args_log = test_directory.0.join("git-args.log");
    write_executable(
        &fake_git,
        r#"#!/usr/bin/env bash
if [[ "${1:-}" == ls-remote && "${2:-}" == --get-url ]]; then
    printf '%s\n' "$3"
    exit 0
fi
printf '%s\0' "$@" > "${RELEASE_TEST_GIT_ARGS_LOG:?}"
printf '%s' "${RELEASE_TEST_GIT_OUTPUT-}"
[[ "${RELEASE_TEST_GIT_APPEND_NUL:-0}" == 0 ]] || printf '\0'
exit "${RELEASE_TEST_GIT_STATUS:-0}"
"#,
    );

    let common = root.join("scripts/release-common.sh");
    let run_parser = |refs: &str, status: &str, append_nul: bool| {
        Command::new("bash")
            .arg("-c")
            .arg(
                r#"source "$RELEASE_COMMON"
die() { printf '%s\n' "$*" >&2; exit 1; }
release_common_resolve_remote_tag_commit "$FAKE_GIT" https://example.invalid v0.6.0 "parser test"
"#,
            )
            .env("RELEASE_COMMON", &common)
            .env("FAKE_GIT", &fake_git)
            .env("RELEASE_TEST_GIT_ARGS_LOG", &git_args_log)
            .env("RELEASE_TEST_GIT_OUTPUT", refs)
            .env("RELEASE_TEST_GIT_STATUS", status)
            .env(
                "RELEASE_TEST_GIT_APPEND_NUL",
                if append_nul { "1" } else { "0" },
            )
            .output()
            .expect("tag parser subprocess should run")
    };
    let direct = "A".repeat(40);
    let direct_row = |sha: &str| format!("{sha}\trefs/tags/v0.6.0");
    let peeled_row = |sha: &str| format!("{sha}\trefs/tags/v0.6.0^{{}}");

    let output = run_parser(&direct_row(&direct), "0", false);
    assert!(
        output.status.success(),
        "lightweight tag should parse\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n", direct.to_lowercase())
    );
    let git_args = fs::read(&git_args_log).expect("fake Git should record its arguments");
    let git_args = git_args
        .split(|byte| *byte == 0)
        .filter(|argument| !argument.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        git_args,
        [
            b"ls-remote".as_slice(),
            b"--exit-code".as_slice(),
            b"https://example.invalid".as_slice(),
            b"refs/tags/v0.6.0".as_slice(),
            b"refs/tags/v0.6.0^{}".as_slice(),
        ],
        "tag parser must request only the exact direct and peeled refs"
    );

    let output = run_parser(&format!("{}\n", direct_row(&direct)), "0", false);
    assert!(
        output.status.success(),
        "a normal terminal newline should parse\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n", direct.to_lowercase())
    );

    let annotated_object = "B".repeat(40);
    let annotated_commit = "C".repeat(40);
    let annotated = format!(
        "{}\n{}\n",
        direct_row(&annotated_object),
        peeled_row(&annotated_commit)
    );
    let output = run_parser(&annotated, "0", false);
    assert!(
        output.status.success(),
        "annotated tag should parse\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n", annotated_commit.to_lowercase())
    );

    let annotated_without_terminal_lf = format!(
        "{}\n{}",
        direct_row(&annotated_object),
        peeled_row(&annotated_commit)
    );
    let output = run_parser(&annotated_without_terminal_lf, "0", false);
    assert!(
        output.status.success(),
        "annotated tag without a terminal newline should parse\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let invalid = "g".repeat(40);
    let short = "d".repeat(39);
    let malformed = [
        ("missing output", String::new()),
        ("missing direct row", peeled_row(&annotated_commit)),
        ("missing SHA field", "\trefs/tags/v0.6.0".to_owned()),
        ("missing ref field", format!("{direct}\t")),
        ("malformed row", format!("{direct} refs/tags/v0.6.0")),
        ("extra field", format!("{direct}\trefs/tags/v0.6.0\textra")),
        ("invalid direct SHA", direct_row(&invalid)),
        ("short direct SHA", direct_row(&short)),
        (
            "invalid peeled SHA",
            format!("{}\n{}", direct_row(&direct), peeled_row(&invalid)),
        ),
        ("unexpected ref", format!("{direct}\trefs/tags/other")),
        ("CRLF row", format!("{}\r\n", direct_row(&direct))),
        ("bare CR in ref", format!("{}\r", direct_row(&direct))),
        ("SOH in ref", format!("{}\u{1}", direct_row(&direct))),
        (
            "record separator in ref",
            format!("{}\u{1e}", direct_row(&direct)),
        ),
        (
            "duplicate direct ref",
            format!("{}\n{}", direct_row(&direct), direct_row(&annotated_object)),
        ),
        (
            "duplicate peeled ref",
            format!(
                "{}\n{}\n{}",
                direct_row(&direct),
                peeled_row(&annotated_commit),
                peeled_row(&annotated_object)
            ),
        ),
        (
            "blank row",
            format!(
                "{}\n\n{}",
                direct_row(&direct),
                peeled_row(&annotated_commit)
            ),
        ),
        ("trailing blank row", format!("{}\n\n", direct_row(&direct))),
        ("annotated trailing blank row", format!("{annotated}\n")),
    ];
    for (name, refs) in malformed {
        let output = run_parser(&refs, "0", false);
        assert!(
            !output.status.success(),
            "{name} must fail closed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let output = run_parser(&direct_row(&direct), "1", false);
    assert!(
        !output.status.success(),
        "an unreadable remote must fail closed"
    );

    let output = run_parser(&direct_row(&direct), "0", true);
    assert!(
        !output.status.success()
            && String::from_utf8_lossy(&output.stderr).contains("returned a NUL byte"),
        "a NUL byte in Git output must fail closed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn release_entrypoints_reject_xtrace_before_setup() {
    use std::process::Command;

    let Some(root) = workspace_root() else {
        return;
    };
    for (name, relative_script) in [
        ("release preflight", "scripts/release-preflight.sh"),
        ("workspace publisher", "scripts/publish-workspace.sh"),
    ] {
        let output = Command::new("bash")
            .args(["-p", "-x"])
            .arg(root.join(relative_script))
            .arg("--check")
            .env_remove("BASH_ENV")
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("PS4")
            .output()
            .expect("xtrace rejection subprocess should run");
        assert!(
            !output.status.success()
                && output.stdout.is_empty()
                && String::from_utf8_lossy(&output.stderr).contains("xtrace (-x) is unsupported"),
            "{name} must reject xtrace before setup\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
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
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_executable(path: &Path, source: &str) {
        fs::write(path, source).expect("wrapper source should be writable");
        let mut permissions = fs::metadata(path)
            .expect("wrapper metadata should be readable")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions).expect("wrapper should become executable");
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
    let test_directory = TestDirectory(env::temp_dir().join(format!(
        "pyo3-bindgen-release-relative-tools-{}-{nonce}-{}",
        process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )));
    let tools = test_directory.0.join("tools");
    fs::create_dir_all(&tools).expect("wrapper directory should be creatable");
    let cargo_wrapper = tools.join("cargo-wrapper");
    let python_wrapper = tools.join("python-wrapper");
    let git_wrapper = tools.join("git-wrapper");
    let curl_wrapper = tools.join("curl-wrapper");
    let rustup_wrapper = tools.join("rustup-wrapper");
    let fixture_toolchain = test_directory.0.join("fixture-toolchain");
    let fixture_toolchain_bin = fixture_toolchain.join("bin");
    let bash_env = test_directory.0.join("bash-env");
    let bash_env_log = test_directory.0.join("bash-env.log");
    let cargo_log = test_directory.0.join("cargo-cwds.log");
    let python_log = test_directory.0.join("python-cwds.log");
    let git_log = test_directory.0.join("git-invocations.log");
    let curl_log = test_directory.0.join("curl-invocations.log");
    let token_log = test_directory.0.join("token-inheritance.log");
    let bash_function_log = test_directory.0.join("bash-function-inheritance.log");
    fs::create_dir_all(&fixture_toolchain_bin)
        .expect("fixture toolchain directory should be creatable");
    write_executable(
        &fixture_toolchain_bin.join("cargo"),
        "#!/usr/bin/env bash\nexit 0\n",
    );
    write_executable(
        &fixture_toolchain_bin.join("rustc"),
        "#!/usr/bin/env bash\n[[ \"${1:-}\" == --version ]] || exit 97\nprintf '%s\\n' 'rustc 1.2.3 (release test fixture)'\n",
    );
    write_executable(
        &rustup_wrapper,
        r#"#!/usr/bin/env bash
set -Eeuo pipefail
[[ "${RUSTUP_AUTO_INSTALL:-}" == 0 ]] || exit 98
if [[ "$#" == 3 && "$1" == toolchain && "$2" == list && "$3" == --verbose ]]; then
    printf '%s\n' "1.2.3-x86_64-unknown-linux-gnu ${RELEASE_TEST_TOOLCHAIN_ROOT:?}"
    exit 0
fi
exit 97
"#,
    );
    write_executable(
        &cargo_wrapper,
        r#"#!/usr/bin/env bash
set -Eeuo pipefail
printf '%s\n' "$PWD" >> "${RELEASE_TEST_CARGO_LOG:?}"
if [[ -n "${RELEASE_TEST_BASH_FUNCTION_LOG:-}" ]]; then
    if declare -F builtin >/dev/null; then
        printf '%s\n' present >> "${RELEASE_TEST_BASH_FUNCTION_LOG}"
    else
        printf '%s\n' absent >> "${RELEASE_TEST_BASH_FUNCTION_LOG}"
    fi
fi
if [[ -n "${RELEASE_TEST_TOKEN_LOG:-}" ]]; then
    if [[ -v CARGO_REGISTRY_TOKEN || -v RELEASE_REGISTRY_TOKEN ]]; then
        printf '%s\n' present >> "${RELEASE_TEST_TOKEN_LOG}"
    else
        printf '%s\n' absent >> "${RELEASE_TEST_TOKEN_LOG}"
    fi
fi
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
if [[ -n "${RELEASE_TEST_BASH_FUNCTION_LOG:-}" ]]; then
    if declare -F builtin >/dev/null; then
        printf '%s\n' present >> "${RELEASE_TEST_BASH_FUNCTION_LOG}"
    else
        printf '%s\n' absent >> "${RELEASE_TEST_BASH_FUNCTION_LOG}"
    fi
fi
if [[ -n "${RELEASE_TEST_TOKEN_LOG:-}" ]]; then
    if [[ -v CARGO_REGISTRY_TOKEN || -v RELEASE_REGISTRY_TOKEN ]]; then
        printf '%s\n' present >> "${RELEASE_TEST_TOKEN_LOG}"
    else
        printf '%s\n' absent >> "${RELEASE_TEST_TOKEN_LOG}"
    fi
fi
exec "${RELEASE_TEST_REAL_PYTHON:?}" "$@"
"#,
    );
    write_executable(
        &git_wrapper,
        "#!/usr/bin/env bash\nprintf '%s\\n' invoked >> \"${RELEASE_TEST_GIT_LOG:?}\"\nexit 0\n",
    );
    write_executable(
        &curl_wrapper,
        "#!/usr/bin/env bash\nprintf '%s\\n' invoked >> \"${RELEASE_TEST_CURL_LOG:?}\"\nexit 0\n",
    );
    write_executable(
        &bash_env,
        r#"printf '%s\n' "${0:-}" >> "${RELEASE_TEST_BASH_ENV_LOG:?}"
case "${0:-}" in
    */release-preflight.sh|*/publish-workspace.sh)
        exit 97
        ;;
esac
"#,
    );

    // CI installs stable and MSRV through rustup aliases. Their bare `rustc` output is numeric,
    // but that numeric spelling need not be present in the local toolchain inventory. Keep this
    // relative-path regression independent of that host detail with a self-contained exact
    // toolchain fixture; the production scripts still enforce the exact-version contract.
    let rust_version = "1.2.3";

    let mut python_candidates = Vec::<OsString>::new();
    if let Some(configured) = env::var_os("PYO3_PYTHON") {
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
        env::current_dir()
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
            .env("RUSTUP_BIN", "./tools/rustup-wrapper")
            .env_remove("CURL_BIN")
            .env("RELEASE_RUST_TOOLCHAIN", rust_version)
            .env("RELEASE_PYTHON_VERSION", &python_version)
            .env("RELEASE_TEST_TOOLCHAIN_ROOT", &fixture_toolchain)
            .env("RELEASE_TEST_REAL_CARGO", &real_cargo)
            .env("RELEASE_TEST_REAL_PYTHON", &real_python)
            .env("RELEASE_TEST_CARGO_LOG", &cargo_log)
            .env("RELEASE_TEST_PYTHON_LOG", &python_log)
            .env("RELEASE_TEST_BASH_FUNCTION_LOG", &bash_function_log)
            .env("RUSTUP_AUTO_INSTALL", "1")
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
    relative_preflight
        .env("GIT_BIN", "./tools/git-wrapper")
        .env("RELEASE_TEST_GIT_LOG", &git_log);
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
        .env("CURL_BIN", "./tools/curl-wrapper")
        .env("RELEASE_TEST_GIT_LOG", &git_log)
        .env("RELEASE_TEST_CURL_LOG", &curl_log);
    let output = relative_publisher
        .output()
        .expect("relative-wrapper publisher should run");
    assert_success("workspace publisher with relative wrappers", &output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("check OK"),
        "publisher and its inherited preflight should reach their check results"
    );
    assert!(
        !git_log.exists() && !curl_log.exists(),
        "check modes must resolve Git/Curl helpers without invoking either"
    );

    for (name, script) in [
        ("release preflight", &preflight),
        ("workspace publisher", &publisher),
    ] {
        let mut hostile_startup = command(script, relative_cargo, relative_python);
        hostile_startup
            .env("BASH_ENV", &bash_env)
            .env("BASH_FUNC_builtin%%", "() { return 97; }")
            .env("RELEASE_TEST_BASH_ENV_LOG", &bash_env_log);
        let output = hostile_startup
            .output()
            .expect("hostile Bash startup check should run");
        assert_success(
            &format!("{name} with BASH_ENV and BASH_FUNC_builtin"),
            &output,
        );
        assert!(
            !bash_env_log.exists(),
            "{name} should ignore BASH_ENV in privileged mode"
        );
    }

    for (name, script) in [
        ("release preflight", &preflight),
        ("workspace publisher", &publisher),
    ] {
        let mut repeated_poison = command(script, relative_cargo, relative_python);
        repeated_poison
            .env("RELEASE_ENV_SANITIZED", "1")
            .env("BASH_FUNC_builtin%%", "() { return 97; }");
        let output = repeated_poison
            .output()
            .expect("repeated Bash startup poison check should run");
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .contains("could not sanitize inherited Bash environment"),
            "{name} should fail closed after one environment scrub attempt\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    for (name, script) in [
        ("release preflight", &preflight),
        ("workspace publisher", &publisher),
    ] {
        let mut token_probe = command(script, relative_cargo, relative_python);
        token_probe
            .env("CARGO_REGISTRY_TOKEN", "test-token")
            .env("RELEASE_REGISTRY_TOKEN", "attacker-exported-token")
            .env("BASH_ENV", &bash_env)
            .env("BASH_FUNC_builtin%%", "() { return 97; }")
            .env("RELEASE_TEST_BASH_ENV_LOG", &bash_env_log)
            .env("RELEASE_TEST_TOKEN_LOG", &token_log);
        let output = token_probe
            .output()
            .expect("token inheritance check should run");
        assert_success(&format!("{name} with an inherited token"), &output);
    }
    let token_log_contents =
        fs::read_to_string(&token_log).expect("token inheritance log should exist");
    let token_states = token_log_contents.lines().collect::<Vec<_>>();
    assert!(
        !token_states.is_empty() && token_states.iter().all(|state| *state == "absent"),
        "check-mode helper processes must not inherit release tokens: {token_states:?}"
    );
    assert!(
        !bash_env_log.exists(),
        "token checks must keep BASH_ENV out of child Bash helpers"
    );
    let function_log_contents = fs::read_to_string(&bash_function_log)
        .expect("child Bash function inheritance log should exist");
    let function_states = function_log_contents.lines().collect::<Vec<_>>();
    assert!(
        !function_states.is_empty() && function_states.iter().all(|state| *state == "absent"),
        "child Bash wrappers must not import BASH_FUNC_* exports: {function_states:?}"
    );

    let missing_rustup = tools.join("missing-rustup");
    let cargo_probe = tools.join("cargo-probe");
    let cargo_probe_log = test_directory.0.join("cargo-probe.log");
    write_executable(
        &missing_rustup,
        "#!/usr/bin/env bash\n[[ \"${RUSTUP_AUTO_INSTALL:-}\" == 0 ]] || exit 98\nprintf '%s\\n' '1.2.3-x86_64-unknown-linux-gnu /tmp/not-installed'\n",
    );
    write_executable(
        &cargo_probe,
        r#"#!/usr/bin/env bash
printf '%s\n' invoked >> "${RELEASE_TEST_CARGO_PROBE:?}"
exit 99
"#,
    );
    let cargo_probe = cargo_probe
        .to_str()
        .expect("cargo probe path should be UTF-8");
    let missing_rustup = missing_rustup
        .to_str()
        .expect("missing rustup path should be UTF-8");
    for (name, script) in [
        ("release preflight", &preflight),
        ("workspace publisher", &publisher),
    ] {
        let mut missing_toolchain = command(script, cargo_probe, relative_python);
        missing_toolchain
            .env("RUSTUP_BIN", missing_rustup)
            .env("RELEASE_TEST_CARGO_PROBE", &cargo_probe_log);
        let output = missing_toolchain
            .output()
            .expect("missing-toolchain check should run");
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("not installed locally"),
            "{name} should reject an unavailable Rust toolchain before Cargo\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !cargo_probe_log.exists(),
            "{name} must not invoke Cargo after local toolchain validation fails"
        );
    }

    let original_path = env::var_os("PATH").unwrap_or_default();
    let mut lookup_paths = vec![tools.clone()];
    lookup_paths.extend(env::split_paths(&original_path));
    let lookup_path = env::join_paths(lookup_paths).expect("wrapper PATH should be representable");
    let mut bare_lookup = command(&preflight, "cargo-wrapper", "python-wrapper");
    bare_lookup.env("PATH", lookup_path);
    let output = bare_lookup
        .output()
        .expect("bare PATH-wrapper preflight should run");
    assert_success("release preflight with bare PATH wrappers", &output);

    let not_executable = tools.join("not-executable");
    fs::write(&not_executable, "#!/usr/bin/env bash\nexit 0\n")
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

    let mut builtin_type_override = command(&preflight, relative_cargo, relative_python);
    builtin_type_override.env("BASH_FUNC_type%%", "() { return 1; }");
    let output = builtin_type_override
        .output()
        .expect("builtin type override check should run");
    assert_success("release preflight with a shadowed type function", &output);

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

    let cargo_cwds = fs::read_to_string(&cargo_log).expect("cargo wrapper log should exist");
    let cargo_cwds = cargo_cwds.lines().collect::<Vec<_>>();
    assert!(
        cargo_cwds.len() >= 4
            && cargo_cwds
                .iter()
                .all(|directory| Path::new(directory) == root),
        "every Cargo wrapper invocation should survive the scripts' chdir: {cargo_cwds:?}"
    );
    let python_cwds = fs::read_to_string(&python_log).expect("Python wrapper log should exist");
    assert!(
        python_cwds
            .lines()
            .any(|directory| Path::new(directory) == root),
        "Python wrapper should be reusable after chdir: {python_cwds:?}"
    );
}

#[cfg(unix)]
struct ReleaseCheckFixture(PathBuf);

#[cfg(unix)]
impl Drop for ReleaseCheckFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
impl ReleaseCheckFixture {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let fixture = Self(env::temp_dir().join(format!(
            "pyo3-bindgen-release-check-{}-{nonce}-{}",
            process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(fixture.0.join("bin"))
            .expect("check fixture directory should be creatable");
        // Stub the toolchain probes, but run the real embedded metadata reader.
        for (name, source) in [
            (
                "rustup",
                r#"#!/usr/bin/env bash
set -Eeuo pipefail
[[ "$*" == 'toolchain list --verbose' ]] || exit 97
printf '%s\n' "${RELEASE_RUST_TOOLCHAIN:?}-x86_64-unknown-linux-gnu ${RELEASE_TEST_TOOLCHAIN_ROOT:?}"
"#,
            ),
            (
                "bin/rustc",
                "#!/usr/bin/env bash\n[[ \"${1:-}\" == --version ]] || exit 97\nprintf 'rustc %s (release check fixture)\\n' \"${RELEASE_RUST_TOOLCHAIN:?}\"\n",
            ),
            (
                "bin/cargo",
                r#"#!/usr/bin/env bash
set -Eeuo pipefail
[[ "${1:-}" == "+${RELEASE_RUST_TOOLCHAIN:?}" ]] || exit 97
shift
if [[ "${1:-}" == metadata ]]; then
    [[ "$*" == 'metadata --format-version 1 --no-deps --locked --offline' ]] || exit 97
    exec "${RELEASE_TEST_REAL_PYTHON:?}" -c '
import json
import os

print(json.dumps({
    "target_directory": os.environ.get("CARGO_TARGET_DIR", "/release-check-target"),
    "packages": [
        {
            "name": name,
            "version": os.environ.get("RELEASE_TEST_METADATA_VERSION", "1.2.3"),
            "repository": os.environ.get(
                "RELEASE_TEST_METADATA_REPOSITORY", "https://github.com/AndrejOrsula/pyo3_bindgen"
            ),
        }
        for name in ("pyo3_bindgen_engine", "pyo3_bindgen_macros", "pyo3_bindgen", "pyo3_bindgen_cli")
    ],
}))
'
fi
: "${RELEASE_TEST_COMMIT:?}"
[[ "${1:-}" == package && "${2:-}" == --workspace ]] || exit 97
mode=default
for argument in "$@"; do
    [[ "$argument" != --all-features ]] || mode=all-features
done
package_dir="${CARGO_TARGET_DIR:?}/package"
mkdir -p "$package_dir"
for name in pyo3_bindgen_engine pyo3_bindgen_macros pyo3_bindgen pyo3_bindgen_cli; do
    [[ "$name:$mode:${RELEASE_TEST_ARCHIVE_BEHAVIOR:-}" != pyo3_bindgen_cli:all-features:missing ]] || continue
    contents=same
    [[ "$name:$mode:${RELEASE_TEST_ARCHIVE_BEHAVIOR:-}" != pyo3_bindgen_cli:all-features:different ]] || contents=different
    printf '%s' "$contents" > "$package_dir/$name-${RELEASE_TEST_METADATA_VERSION:?}.crate"
done
"#,
            ),
            (
                "python",
                r#"#!/usr/bin/env bash
set -Eeuo pipefail
while IFS= read -r -d '' entry; do
    if [[ "${entry#*=}" == *release-token-isolation-marker* ]]; then
        printf '%s\n' 'Python helper inherited the registry token' >&2
        exit 98
    fi
done < <(/usr/bin/env -0)
[[ "$1" == -c ]] || exit 97
case "$2" in
    *sys.implementation.name*) printf '%s\n' cpython ;;
    *sys.version_info*) printf '%s\n' "${RELEASE_PYTHON_VERSION:?}" ;;
    *Py_ENABLE_SHARED*) printf '%s\n' 1 ;;
    *) exec "${RELEASE_TEST_REAL_PYTHON:?}" "$@" ;;
esac
"#,
            ),
            (
                "git",
                r#"#!/usr/bin/env bash
: "${RELEASE_TEST_COMMIT:?}"
case "$1 $2" in
    'status --porcelain=v1') exit 0 ;;
    'rev-parse --verify') printf '%s\n' "${RELEASE_TEST_COMMIT:?}" ;;
    'show-ref --verify') exit 0 ;;
    'ls-remote --get-url') printf '%s\n' "$3" ;;
    'ls-remote --exit-code') printf '%s\t%s\n' "${RELEASE_TEST_COMMIT:?}" "$4" ;;
    *) exit 97 ;;
esac
"#,
            ),
        ] {
            let path = fixture.0.join(name);
            fs::write(&path, source).expect("check fixture tool should be writable");
            let mut permissions = fs::metadata(&path)
                .expect("check fixture tool metadata should be readable")
                .permissions();
            permissions.set_mode(0o700);
            fs::set_permissions(&path, permissions)
                .expect("check fixture tool should become executable");
        }
        fixture
    }

    fn preflight(&self, root: &Path) -> process::Command {
        let mut command = self.command(root);
        command
            .arg("--check")
            .env("RELEASE_RUST_TOOLCHAIN", "1.2.3")
            .env("RELEASE_PYTHON_VERSION", "3.99.0");
        command
    }

    fn normal_preflight(&self, root: &Path) -> process::Command {
        let common = fs::read_to_string(root.join("scripts/release-common.sh"))
            .expect("release common script should be readable");
        let pinned = |key| {
            common
                .lines()
                .find_map(|line| quoted_value_after(line, key))
                .unwrap_or_else(|| panic!("missing {key} release pin"))
        };
        let mut command = self.command(root);
        command
            .env("RELEASE_RUST_TOOLCHAIN", pinned("PINNED_RUST_TOOLCHAIN=\""))
            .env("RELEASE_PYTHON_VERSION", pinned("PINNED_PYTHON_VERSION=\""))
            .env(
                "RELEASE_TEST_COMMIT",
                "0123456789abcdef0123456789abcdef01234567",
            );
        command
    }

    fn command(&self, root: &Path) -> process::Command {
        let mut command = process::Command::new(root.join("scripts/release-preflight.sh"));
        command
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("CARGO_BIN", self.0.join("bin/cargo"))
            .env("PYTHON_BIN", self.0.join("python"))
            .env("GIT_BIN", self.0.join("git"))
            .env("RUSTUP_BIN", self.0.join("rustup"))
            .env("RELEASE_TEST_TOOLCHAIN_ROOT", &self.0)
            .env(
                "RELEASE_TEST_REAL_PYTHON",
                env::var_os("PYO3_PYTHON").unwrap_or_else(|| "python3".into()),
            );
        command
    }
}

#[cfg(unix)]
#[test]
fn release_sanitizer_keeps_token_out_of_helper_environments() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseCheckFixture::new();
    for reexec in [false, true] {
        let mut command = fixture.preflight(&root);
        command
            .env("CARGO_REGISTRY_TOKEN", "release-token-isolation-marker")
            .env("cargo_token", "caller-exported-local-name")
            .env("cargo_registry_token", "caller-exported-bootstrap-name")
            .env("RELEASE_REGISTRY_TOKEN", "caller-exported-release-name");
        if reexec {
            command.env("BASH_FUNC_x%%", "() { return 0; }");
        }
        let output = command.output().expect("token isolation check should run");
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("check OK"),
            "preflight helpers must not inherit the registry token (re-exec={reexec})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn release_entrypoints_reject_empty_tag_values() {
    let Some(root) = workspace_root() else {
        return;
    };
    for (name, relative_script) in [
        ("release preflight", "scripts/release-preflight.sh"),
        ("workspace publisher", "scripts/publish-workspace.sh"),
    ] {
        let output = process::Command::new(root.join(relative_script))
            .args(["--check", "--tag", ""])
            .env_clear()
            .output()
            .expect("empty-tag check should run");
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .contains("--tag requires a non-empty value"),
            "{name} must reject an explicitly empty tag\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn release_entrypoints_separate_verification_from_the_registry_token() {
    let Some(root) = workspace_root() else {
        return;
    };
    let run = |script: &str, args: &[&str], token: Option<&str>| {
        let mut command = process::Command::new(root.join("scripts").join(script));
        command
            .args(args)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default());
        if let Some(token) = token {
            command.env("CARGO_REGISTRY_TOKEN", token);
        }
        let output = command.output().expect("release entrypoint should run");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    // Each refusal precedes tool resolution, so no toolchain or tag is needed to reach it.
    for (script, args, token, expected) in [
        (
            "release-preflight.sh",
            &["--tag", "v0.0.0"][..],
            Some("release-token-isolation-marker"),
            "package verification must run before a registry credential exists",
        ),
        (
            "release-preflight.sh",
            &["--check", "--checksums", "/nonexistent/verified.sha256"][..],
            None,
            "--checksums is not available with --check",
        ),
        (
            "release-preflight.sh",
            &["--checksums", "relative.sha256"][..],
            None,
            "--checksums requires an absolute path",
        ),
        (
            "publish-workspace.sh",
            &[
                "--tag",
                "v0.0.0",
                "--verified-checksums",
                "/nonexistent/verified.sha256",
            ][..],
            None,
            "CARGO_REGISTRY_TOKEN is required",
        ),
        (
            "publish-workspace.sh",
            &["--tag", "v0.0.0"][..],
            Some("release-token-isolation-marker"),
            "--verified-checksums is required",
        ),
    ] {
        let (success, stderr) = run(script, args, token);
        assert!(
            !success && stderr.contains(expected) && !stderr.contains("isolation-marker"),
            "{script} {args:?} should fail with '{expected}'\nstderr:\n{stderr}"
        );
    }
}

#[cfg(unix)]
#[test]
fn release_preflight_requires_archive_parity_in_normal_mode() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseCheckFixture::new();
    let version = workspace_package_version(&root);
    let target = fixture.0.join("target");
    let run = |checksums: Option<&Path>, behavior: Option<&str>| {
        let mut command = fixture.normal_preflight(&root);
        command
            .env("CARGO_TARGET_DIR", &target)
            .env("RELEASE_TEST_METADATA_VERSION", &version);
        if let Some(behavior) = behavior {
            command.env("RELEASE_TEST_ARCHIVE_BEHAVIOR", behavior);
        }
        if let Some(checksums) = checksums {
            command.arg("--checksums").arg(checksums);
        }
        command
            .output()
            .expect("normal preflight fixture should run")
    };

    let checksums = fixture.0.join("verified.sha256");
    let output = run(Some(&checksums), None);
    assert!(
        output.status.success(),
        "matching archives should pass normal preflight\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let digest = "0967115f2813a3541eaef77de9d9d5773f1c0c04314b0bbfe4ff3b3b1c55b5d5";
    let expected = format!(
        "{digest}  pyo3_bindgen_engine-{version}.crate\n\
         {digest}  pyo3_bindgen_macros-{version}.crate\n\
         {digest}  pyo3_bindgen-{version}.crate\n\
         {digest}  pyo3_bindgen_cli-{version}.crate\n"
    );
    assert_eq!(
        fs::read_to_string(&checksums).expect("successful preflight should write record"),
        expected,
        "record must contain exact package names, digests, and release order"
    );

    let late_archive = format!("pyo3_bindgen_cli-{version}.crate");
    for checksums in [Some(fixture.0.join("mismatch.sha256")), None] {
        let output = run(checksums.as_deref(), Some("different"));
        assert!(
            !output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains(&late_archive),
            "late archive mismatch must fail with or without --checksums\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(checksums) = checksums {
            assert!(
                !checksums.exists(),
                "failed preflight must not write a record"
            );
        }
    }

    let missing = fixture.0.join("missing.sha256");
    let output = run(Some(&missing), Some("missing"));
    assert!(
        !output.status.success() && String::from_utf8_lossy(&output.stderr).contains(&late_archive),
        "missing all-features archive must fail even when the default archive exists\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !missing.exists(),
        "missing archive must not produce a record"
    );
}

#[cfg(unix)]
#[test]
fn release_verified_checksums_bind_the_exact_package_list() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseTagFixture::new();
    let output = fixture
        .bash(
            &root,
            r#"set -Eeuo pipefail
source "$RELEASE_COMMON"
die() { printf '%s\n' "$*" >&2; exit 1; }
mkdir package
printf 'first archive' > package/alpha-1.2.3.crate
printf 'second archive' > package/beta-1.2.3.crate
cp -R package all-features
release_common_write_archive_checksums python3 "$PWD/verified.sha256" "$PWD/package" "$PWD/all-features" 1.2.3 alpha beta
expected="$(cd package && sha256sum alpha-1.2.3.crate beta-1.2.3.crate)"
[[ "$(<verified.sha256)" == "$expected" ]] || die 'writer must emit sha256sum lines in package order'
read_back="$(release_common_read_verified_checksums "$PWD/verified.sha256" 1.2.3 alpha beta)"
[[ "$read_back" == "$(cut -d' ' -f1 <<<"$expected")" ]] || die 'reader must return the written checksums'
if release_common_write_archive_checksums python3 "$PWD/verified.sha256" "$PWD/package" "$PWD/all-features" 1.2.3 alpha missing 2>/dev/null; then
    die 'writer must fail when an archive is missing'
fi
mkdir package/gamma-1.2.3.crate all-features/gamma-1.2.3.crate
if release_common_write_archive_checksums python3 "$PWD/directory-record.sha256" "$PWD/package" "$PWD/all-features" 1.2.3 alpha beta gamma >directory.stdout 2>directory.stderr; then
    die 'writer must fail when an archive path is a directory'
fi
[[ "$(<directory.stderr)" == 'release archive parity: gamma-1.2.3.crate is not a regular file' ]] ||
    die "directory archive must report only the regular-file diagnostic: $(<directory.stderr)"
[[ ! -e directory-record.sha256 ]] || die 'directory archive must not produce a checksum record'
alpha="$(sed -n 1p <<<"$expected")"
beta="$(sed -n 2p <<<"$expected")"
reject() {
    local reason="$1"
    shift
    printf '%s\n' "$@" > rejected.sha256
    if release_common_read_verified_checksums "$PWD/rejected.sha256" 1.2.3 alpha beta >/dev/null 2>&1; then
        die "reader must reject ${reason}"
    fi
}
reject 'a missing package' "$alpha"
reject 'an extra package' "$alpha" "$beta" "$beta"
reject 'reordered packages' "$beta" "$alpha"
reject 'another version' "${alpha/1.2.3/1.2.4}" "$beta"
reject 'an uppercase digest' "${alpha^^}" "$beta"
reject 'a short digest' "${alpha:1}" "$beta"
reject 'a path in the archive name' "${alpha/alpha/..\/alpha}" "$beta"
: > rejected.sha256
if release_common_read_verified_checksums "$PWD/rejected.sha256" 1.2.3 alpha beta >/dev/null 2>&1; then
    die 'reader must reject an empty file'
fi
if release_common_read_verified_checksums "$PWD/absent.sha256" 1.2.3 alpha beta >/dev/null 2>&1; then
    die 'reader must reject a missing file'
fi
ln -s verified.sha256 linked.sha256
if release_common_read_verified_checksums "$PWD/linked.sha256" 1.2.3 alpha beta >/dev/null 2>&1; then
    die 'reader must reject a symlink'
fi
"#,
        )
        .output()
        .expect("verified checksum subprocess should run");
    assert!(
        output.status.success(),
        "verified checksums must round-trip and reject any other package list\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn release_token_runner_exposes_the_token_to_one_reduced_environment() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseTagFixture::new();
    let output = fixture
        .bash(
            &root,
            r#"set -Eeuo pipefail
source "$RELEASE_COMMON"
die() { printf '%s\n' "$*" >&2; exit 1; }
export HOME="$PWD" CARGO_HOME="$PWD/cargo" RUSTUP_HOME="$PWD/rustup" RUSTUP_AUTO_INSTALL=0
export RUSTC_WRAPPER=/hostile/wrapper CARGO_BUILD_RUSTC_WRAPPER=/hostile/wrapper
export RUSTFLAGS=--hostile CARGO_ENCODED_RUSTFLAGS=--hostile LD_PRELOAD= CARGO_TARGET_DIR="$PWD/target"
export token=caller-exported-local-name name=caller-exported-loop-name
readonly PINNED_EXPORT=readonly-and-exported
export PINNED_EXPORT
cat > probe <<'PROBE'
#!/bin/bash
tr '\0' ' ' < "/proc/$$/cmdline"
printf '\n'
/usr/bin/env | LC_ALL=C sort
PROBE
chmod 700 probe
observed="$(release_common_exec_with_registry_token secret-marker "$PWD/probe" publish --no-verify)"
argv="$(sed -n 1p <<<"$observed")"
[[ "$argv" == *'probe publish --no-verify '* ]] || die "arguments were not forwarded: ${argv}"
[[ "$argv" != *secret-marker* ]] || die 'the token reached a command line'
names="$(sed 1d <<<"$observed" | cut -d= -f1 | grep -v -x -e _ -e PWD -e SHLVL -e OLDPWD | tr '\n' ' ')"
[[ "$names" == 'CARGO_HOME CARGO_REGISTRY_TOKEN HOME PATH RUSTUP_AUTO_INSTALL RUSTUP_HOME ' ]] ||
    die "unexpected environment for the token-bearing command: ${names}"
grep -q -x 'CARGO_REGISTRY_TOKEN=secret-marker' <<<"$observed" || die 'the token did not reach the command'
[[ ! -v CARGO_REGISTRY_TOKEN ]] || die 'the token leaked into the calling shell'
[[ "$(/usr/bin/env)" != *secret-marker* ]] || die 'the token leaked to a later child'
[[ "$(/usr/bin/env)" == *RUSTC_WRAPPER=/hostile/wrapper* ]] || die 'the calling environment must be unchanged'
if release_common_exec_with_registry_token secret-marker /bin/false; then
    die 'the command status must be returned'
fi
if release_common_exec_with_registry_token '' "$PWD/probe" >/dev/null 2>&1; then
    die 'an empty token must be refused'
fi
"#,
        )
        .output()
        .expect("token runner subprocess should run");
    assert!(
        output.status.success(),
        "the token-bearing command must see only the allowlisted environment\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn release_metadata_rejects_field_delimiters() {
    let Some(root) = workspace_root() else {
        return;
    };
    let fixture = ReleaseCheckFixture::new();
    for (field, variable) in [
        ("version", "RELEASE_TEST_METADATA_VERSION"),
        ("target_directory", "CARGO_TARGET_DIR"),
        ("repository", "RELEASE_TEST_METADATA_REPOSITORY"),
    ] {
        for delimiter in ['\t', '\r', '\n'] {
            let output = fixture
                .preflight(&root)
                .env(variable, format!("before{delimiter}after"))
                .output()
                .expect("metadata delimiter check should run");
            assert!(
                !output.status.success()
                    && String::from_utf8_lossy(&output.stderr).contains(&format!(
                        "release metadata field {field} contains a tab, carriage return, or newline"
                    )),
                "preflight must reject {delimiter:?} in metadata field {field}\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn rust_setup_selects_the_requested_toolchain_and_persists_it() {
    use owned_temp::TempDir;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let Some(root) = workspace_root() else {
        return;
    };
    let source = fs::read_to_string(root.join(".github/actions/setup-rust/action.yml"))
        .expect("Rust setup composite should be readable");
    assert_actions_are_sha_pinned("setup-rust", &source);
    let action = parse_yaml("Rust setup composite", &source);
    let steps = action["runs"]["steps"]
        .as_vec()
        .expect("Rust setup composite should define steps");
    let install = steps
        .iter()
        .find(|step| step["name"].as_str() == Some("Install selected Rust toolchain"))
        .expect("shared pinned Rust toolchain installer should remain present");
    assert!(
        install["uses"].as_str()
            == Some("dtolnay/rust-toolchain@b725eda525362e7cf34af9a7243cac1e3f01a7ec")
            && install["with"]["toolchain"].as_str() == Some("${{ inputs.toolchain }}")
            && install["with"]["targets"].as_str() == Some("${{ inputs.targets }}")
            && install["with"]["components"].as_str() == Some("${{ inputs.components }}"),
        "the pinned Rust installer must receive the requested toolchain, targets, and components"
    );
    let select = steps
        .iter()
        .find(|step| step["name"].as_str() == Some("Verify and select Rust toolchain"))
        .expect("setup must verify and select the installed toolchain");
    assert!(
        select["shell"].as_str() == Some("bash")
            && select["env"]["RUST_TOOLCHAIN"].as_str() == Some("${{ inputs.toolchain }}"),
        "toolchain selection must use the requested input in a Bash step"
    );
    let run = select["run"]
        .as_str()
        .expect("toolchain selection should run a verification script");
    let fixture = TempDir::create("toolchain_select");
    fs::create_dir(fixture.join("bin")).expect("toolchain fixture bin should be creatable");
    let bin = fixture.join("bin");
    for (name, script) in [
        (
            "rustup",
            "#!/bin/sh\ncase \"$*\" in\n  'run 1.100.0 cargo --version') echo 'cargo 1.100.0 (fixture)' ;;\n  'run 1.100.0 rustc --version') echo 'rustc 1.100.0 (fixture)' ;;\n  *) exit 97 ;;\nesac\n",
        ),
        (
            "cargo",
            "#!/bin/sh\n[ \"${FIXTURE_WRONG_CARGO:-0}\" = 0 ] && echo 'cargo 1.100.0 (fixture)' || echo 'cargo 9.9.9 (wrong fixture)'\n",
        ),
        (
            "rustc",
            "#!/bin/sh\n[ \"${FIXTURE_WRONG_RUSTC:-0}\" = 0 ] && echo 'rustc 1.100.0 (fixture)' || echo 'rustc 9.9.9 (wrong fixture)'\n",
        ),
    ] {
        let path = bin.join(name);
        fs::write(&path, script).expect("toolchain fixture command should be writable");
        let mut permissions = fs::metadata(&path)
            .expect("toolchain fixture metadata should be readable")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(path, permissions)
            .expect("toolchain fixture command should be executable");
    }
    let github_env = fixture.join("github-env");
    fs::write(&github_env, "").expect("GITHUB_ENV fixture should be writable");
    let run_script = |wrong_cargo: bool, wrong_rustc: bool| {
        Command::new("bash")
            .arg("-c")
            .arg(run)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default()),
            )
            .env("RUST_TOOLCHAIN", "1.100.0")
            .env("GITHUB_ENV", &github_env)
            .env("FIXTURE_WRONG_CARGO", if wrong_cargo { "1" } else { "0" })
            .env("FIXTURE_WRONG_RUSTC", if wrong_rustc { "1" } else { "0" })
            .output()
            .expect("selected toolchain verification should run")
    };
    let selected = run_script(false, false);
    assert!(
        selected.status.success(),
        "matching rustup and proxy versions should pass\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&selected.stdout),
        String::from_utf8_lossy(&selected.stderr)
    );
    assert_eq!(
        fs::read_to_string(&github_env).expect("successful verification should persist toolchain"),
        "RUSTUP_TOOLCHAIN=1.100.0\n",
        "the verified toolchain should be persisted for later workflow steps"
    );
    fs::write(&github_env, "").expect("GITHUB_ENV fixture should be resettable");
    for (wrong_cargo, wrong_rustc, message) in [
        (true, false, "cargo selected the wrong toolchain"),
        (false, true, "rustc selected the wrong toolchain"),
    ] {
        let mismatch = run_script(wrong_cargo, wrong_rustc);
        assert!(
            !mismatch.status.success()
                && String::from_utf8_lossy(&mismatch.stderr).contains(message),
            "a {message} mismatch must fail the step\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&mismatch.stdout),
            String::from_utf8_lossy(&mismatch.stderr)
        );
        assert!(
            fs::read_to_string(&github_env)
                .expect("failed verification should leave GITHUB_ENV readable")
                .is_empty(),
            "a failed selection must not persist an unverified toolchain"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn embedded_python_action_validates_runtime_and_exports_setup_output() {
    use owned_temp::TempDir;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    let Some(root) = workspace_root() else {
        return;
    };
    let source = fs::read_to_string(root.join(".github/actions/setup-embedded-python/action.yml"))
        .expect("embedded Python action should be readable");
    let action = parse_yaml("embedded Python action", &source);
    let steps = action["runs"]["steps"]
        .as_vec()
        .expect("embedded Python action should define steps");
    let validate = steps
        .iter()
        .find(|step| step["name"].as_str() == Some("Validate embedded CPython"))
        .expect("embedded Python action should validate its interpreter");
    let script = validate["run"]
        .as_str()
        .expect("embedded Python validation step should run Bash");

    let python = env::var_os("PYO3_PYTHON").unwrap_or_else(|| "python3".into());
    let facts = Command::new(python)
        .args([
            "-c",
            "import sys, sysconfig; print('.'.join(map(str, sys.version_info[:3]))); print(int(bool(sysconfig.get_config_var('Py_GIL_DISABLED')))); print(sys.executable); print(sysconfig.get_config_var('LIBDIR')); print(sysconfig.get_config_var('LDLIBRARY'))",
        ])
        .output()
        .expect("a CPython interpreter should be available for the action fixture");
    assert!(facts.status.success(), "CPython facts should be readable");
    let facts = String::from_utf8(facts.stdout).expect("CPython facts should be UTF-8");
    let mut facts = facts.lines();
    let version = facts.next().expect("CPython should report its version");
    let free_threaded = facts.next().expect("CPython should report its GIL mode") == "1";
    let executable = PathBuf::from(facts.next().expect("CPython should report its executable"));
    assert!(
        executable.is_absolute(),
        "selected Python should report an absolute setup-python executable"
    );
    let libdir = PathBuf::from(
        facts
            .next()
            .expect("CPython should report its library directory"),
    );
    let library = facts
        .next()
        .expect("CPython should report its shared library");
    assert!(
        libdir.join(library).is_file(),
        "the selected CPython fixture must have a shared library"
    );
    let requested = if free_threaded {
        format!("{version}t")
    } else {
        version.to_owned()
    };

    let fixture = TempDir::create("embedded_python");
    fs::create_dir(fixture.join("bin")).expect("embedded Python fixture bin should be creatable");
    let bin = fixture.join("bin");
    symlink(&executable, bin.join("python"))
        .expect("selected interpreter should be exposed through the Python alias");
    let wrong_executable = fixture.join("python-wrapper");
    fs::write(
        &wrong_executable,
        "#!/bin/sh\nexec \"${PYO3_BINDGEN_TEST_PYTHON:?}\" \"$@\"\n",
    )
    .expect("alternate interpreter wrapper should be writable");
    let mut permissions = fs::metadata(&wrong_executable)
        .expect("alternate interpreter metadata should be readable")
        .permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&wrong_executable, permissions)
        .expect("alternate interpreter wrapper should be executable");
    let github_env = fixture.join("github-env");
    fs::write(&github_env, "").expect("GITHUB_ENV fixture should be writable");
    let run = |requested: &str, python_executable: &Path, library_path: &str| {
        Command::new("bash")
            .arg("-c")
            .arg(script)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default()),
            )
            .env("REQUESTED_PYTHON", requested)
            .env("PYTHON_EXECUTABLE", python_executable)
            .env("LD_LIBRARY_PATH", library_path)
            .env("PYO3_BINDGEN_TEST_PYTHON", &executable)
            .env("GITHUB_ENV", &github_env)
            .output()
            .expect("embedded Python validation should run")
    };
    let selected = run(&requested, &executable, &libdir.to_string_lossy());
    assert!(
        selected.status.success(),
        "matching CPython selection should validate\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&selected.stdout),
        String::from_utf8_lossy(&selected.stderr)
    );
    assert_eq!(
        fs::read_to_string(&github_env).expect("successful validation should export Python"),
        format!("PYO3_PYTHON={}\n", executable.display()),
        "PYO3_PYTHON must be the exact setup-python output"
    );

    let mut wrong_version = version.split('.').map(str::to_owned).collect::<Vec<_>>();
    wrong_version[2] = (wrong_version[2].parse::<u32>().unwrap() + 1).to_string();
    let wrong_version = format!(
        "{}{}",
        wrong_version.join("."),
        if free_threaded { "t" } else { "" }
    );
    let wrong_gil = if free_threaded {
        version.to_owned()
    } else {
        format!("{version}t")
    };
    let mismatch_cases = [
        (
            wrong_version.as_str(),
            executable.as_path(),
            libdir.to_string_lossy().to_string(),
        ),
        (
            wrong_gil.as_str(),
            executable.as_path(),
            libdir.to_string_lossy().to_string(),
        ),
        (
            requested.as_str(),
            wrong_executable.as_path(),
            libdir.to_string_lossy().to_string(),
        ),
        (requested.as_str(), executable.as_path(), String::new()),
    ];
    for (requested, python_executable, library_path) in mismatch_cases {
        fs::write(&github_env, "").expect("GITHUB_ENV fixture should be resettable");
        let mismatch = run(requested, python_executable, &library_path);
        assert!(
            !mismatch.status.success(),
            "runtime identity, GIL, and shared-library mismatches must fail validation"
        );
        assert!(
            fs::read_to_string(&github_env)
                .expect("failed validation should leave GITHUB_ENV readable")
                .is_empty(),
            "failed validation must not export PYO3_PYTHON"
        );
    }
}

/// The local doc checks deny rustdoc warnings exactly as CI's `cargo doc` steps do.
#[test]
fn local_doc_checks_deny_rustdoc_warnings_like_ci() {
    let Some(root) = workspace_root() else {
        return;
    };
    let command =
        "cargo doc --workspace --all-features --locked --no-deps --document-private-items";

    let config = fs::read_to_string(root.join(".pre-commit-config.yaml"))
        .expect("pre-commit configuration should exist");
    let config = parse_yaml("pre-commit configuration", &config);
    let hooks = config["repos"]
        .as_vec()
        .expect("pre-commit configuration should list repositories")
        .iter()
        .filter_map(|repo| repo["hooks"].as_vec())
        .flatten()
        .filter(|hook| hook["id"].as_str() == Some("cargo-doc"))
        .collect::<Vec<_>>();
    assert_eq!(
        hooks.len(),
        1,
        "pre-commit should define one cargo-doc hook"
    );
    assert_eq!(
        hooks[0]["entry"].as_str(),
        Some("env RUSTDOCFLAGS='-D warnings' cargo doc"),
        "the cargo-doc hook should deny rustdoc warnings"
    );
    let args = hooks[0]["args"]
        .as_vec()
        .expect("the cargo-doc hook should pass arguments")
        .iter()
        .map(|arg| arg.as_str().expect("hook arguments should be strings"))
        .collect::<Vec<_>>();
    assert_eq!(
        format!("cargo doc {}", args.join(" ")),
        command,
        "the cargo-doc hook should run the CI doc command"
    );
}

#[test]
fn publisher_checks_exit_status_of_each_sha256_tool() {
    let Some(root) = workspace_root() else {
        return;
    };
    let publisher = fs::read_to_string(root.join("scripts/publish-workspace.sh"))
        .expect("workspace publisher should be readable");
    let sha256_file = normalize_whitespace(bounded_section(
        &publisher,
        "sha256_file() {",
        "verify_release_identity() {",
        "workspace publisher",
    ));
    for (tool, arguments) in [
        ("sha256sum", "--"),
        ("shasum", "-a 256 --"),
        ("openssl", "dgst -sha256 -r --"),
    ] {
        assert!(
            sha256_file.contains(&format!(
                r#"{tool}) checksum="$("$SHA256_BIN" {arguments} "$file")" || die "could not compute SHA-256 for ${{file}} with ${{SHA256_TOOL}}""#
            )),
            "publisher must fail when {tool} exits nonzero, even if it printed a digest"
        );
    }
}

#[test]
fn publisher_requires_checksum_response_tempfile_before_curl() {
    let Some(root) = workspace_root() else {
        return;
    };
    let publisher = fs::read_to_string(root.join("scripts/publish-workspace.sh"))
        .expect("workspace publisher should be readable");
    let before_curl = normalize_whitespace(bounded_section(
        &publisher,
        "fetch_remote_checksum() {",
        r#"if ! http_status="$("$CURL_BIN""#,
        "workspace publisher",
    ));
    assert!(
        before_curl.contains(
            r#"body_file="$(mktemp)" || die "could not create temporary file for crates.io checksum: ${package} ${version}" TEMP_FILES+=("$body_file")"#
        ),
        "publisher must fail on mktemp error before tracking the path or invoking curl"
    );
}

#[test]
fn release_workflows_are_pinned_read_only_and_fail_closed() {
    let Some(root) = workspace_root() else {
        return;
    };
    let rust_workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("rust workflow should exist");
    let embedded_python_action =
        fs::read_to_string(root.join(".github/actions/setup-embedded-python/action.yml"))
            .expect("embedded Python composite action should exist");
    let pre_commit_workflow = fs::read_to_string(root.join(".github/workflows/pre-commit.yml"))
        .expect("pre-commit workflow should exist");
    let security_workflow = fs::read_to_string(root.join(".github/workflows/security.yml"))
        .expect("scheduled security workflow should exist");
    let cargo_deny_workflow = fs::read_to_string(root.join(".github/workflows/cargo-deny.yml"))
        .expect("reusable cargo-deny workflow should exist");
    let publish_workflow = fs::read_to_string(root.join(".github/workflows/publish.yml"))
        .expect("manual publish workflow should exist");
    let publish_yaml = parse_yaml("publish workflow", &publish_workflow);
    for job_name in ["verify", "publish"] {
        assert_eq!(
            workflow_job(&publish_yaml, job_name)["runs-on"].as_str(),
            Some("ubuntu-24.04"),
            "publish {job_name} must run on a hosted Linux runner"
        );
    }
    let security_policy = fs::read_to_string(root.join("SECURITY.md"))
        .expect("repository security policy should exist");
    let deny_config =
        fs::read_to_string(root.join("deny.toml")).expect("cargo-deny config should exist");
    let pre_commit_config = fs::read_to_string(root.join(".pre-commit-config.yaml"))
        .expect("pre-commit configuration should exist");
    let dependabot_config = fs::read_to_string(root.join(".github/dependabot.yml"))
        .expect("Dependabot configuration should exist");
    let release_preflight = fs::read_to_string(root.join("scripts/release-preflight.sh"))
        .expect("release preflight should exist");
    let workspace_publisher = fs::read_to_string(root.join("scripts/publish-workspace.sh"))
        .expect("workspace publisher should exist");
    let release_common = fs::read_to_string(root.join("scripts/release-common.sh"))
        .expect("shared release policy should exist");
    let rust_yaml = parse_yaml("Rust workflow", &rust_workflow);
    let pre_commit_yaml = parse_yaml("pre-commit workflow", &pre_commit_workflow);
    let cargo_deny_yaml = parse_yaml("cargo-deny workflow", &cargo_deny_workflow);
    assert!(rust_yaml["jobs"]["cargo"]["steps"].as_vec().is_some());

    let pypy_ir_run = workflow_step(
        &rust_yaml,
        "pypy-external-ir",
        "Exercise Python-free external IR path",
    )["run"]
        .as_str()
        .expect("PyPy external-IR step should run a shell script");
    assert!(
        pypy_ir_run.contains("test -s pypy-bindings.rs")
            && pypy_ir_run.contains("grep -Fq 'pub mod mymod'")
            && pypy_ir_run.contains("grep -Fq 'greet'"),
        "PyPy external-IR run must assert nonempty output with fixture module and item names"
    );

    let msrv_steps = ["MSRV | cargo clippy", "MSRV | cargo doc"];
    for name in msrv_steps {
        let step = workflow_step(&rust_yaml, "cargo", name);
        assert_eq!(
            step["if"].as_str(),
            Some("${{ matrix.toolchain == 'MSRV' }}")
        );
        assert!(
            step["run"].as_str().is_some(),
            "{name} should run its check"
        );
    }
    let msrv_clippy = workflow_step(&rust_yaml, "cargo", "MSRV | cargo clippy");
    assert!(
        msrv_clippy["run"]
            .as_str()
            .is_some_and(|run| run.contains("cargo clippy --workspace --all-targets --all-features --locked --no-deps --verbose -- --deny warnings")),
        "MSRV Clippy should cover the workspace with warnings denied"
    );
    let msrv_doc = workflow_step(&rust_yaml, "cargo", "MSRV | cargo doc");
    assert_eq!(
        msrv_doc["env"]["RUSTDOCFLAGS"].as_str(),
        Some("-D warnings"),
        "MSRV docs should deny rustdoc warnings"
    );
    assert!(
        msrv_doc["run"].as_str().is_some_and(|run| run.contains(
            "cargo doc --workspace --all-features --locked --no-deps --document-private-items"
        )),
        "MSRV docs should cover the workspace private items"
    );

    let coverage_job = workflow_job(&rust_yaml, "coverage");
    let coverage_steps = workflow_job_steps(coverage_job);
    let dogfood_install = coverage_steps.iter().position(|step| {
        step["run"]
            .as_str()
            .is_some_and(|run| run.contains("gymnasium==1.3.0"))
    });
    let coverage_generation = coverage_steps.iter().position(|step| {
        step["run"].as_str().is_some_and(|run| {
            run.contains(
                "cargo llvm-cov --workspace --all-features --locked --lcov --output-path lcov.info",
            )
        })
    });
    assert!(
        coverage_job["runs-on"].as_str() == Some("ubuntu-24.04")
            && coverage_job["needs"].as_str() == Some("rustfmt")
            && coverage_job["strategy"].is_badvalue()
            && rust_yaml["env"]["PYTHON_VERSION"].as_str() == Some("3.10")
            && coverage_job["env"]["PYO3_BINDGEN_REQUIRE_GYMNASIUM"].as_str() == Some("1"),
        "coverage must use an independent hosted stable job with required Gymnasium"
    );
    let coverage_upload = coverage_steps
        .iter()
        .find(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("codecov/codecov-action@"))
        })
        .expect("coverage job should retain conditional Codecov upload");
    assert_eq!(
        coverage_upload["if"].as_str(),
        Some("${{ env.CODECOV_TOKEN != '' }}")
    );
    assert_eq!(
        coverage_upload["env"]["CODECOV_TOKEN"].as_str(),
        Some("${{ secrets.CODECOV_TOKEN }}")
    );
    assert_eq!(
        coverage_upload["with"]["token"].as_str(),
        Some("${{ env.CODECOV_TOKEN }}")
    );
    assert_eq!(
        coverage_upload["with"]["fail_ci_if_error"].as_bool(),
        Some(true)
    );
    assert!(
        workflow_job_steps(coverage_job).iter().any(|step| {
            step["uses"].as_str() == Some("./.github/actions/setup-rust")
                && step["with"]["toolchain"].as_str() == Some("stable")
        }) && workflow_job_steps(coverage_job).iter().any(|step| {
            step["uses"].as_str() == Some("./.github/actions/setup-embedded-python")
                && step["with"]["python-version"].as_str() == Some("${{ env.PYTHON_VERSION }}")
        }) && dogfood_install
            .zip(coverage_generation)
            .is_some_and(|(install, generate)| install < generate),
        "coverage job must install stable Rust and the pinned Python, require Gymnasium 1.3.0, and generate workspace coverage"
    );
    assert!(
        coverage_job["permissions"].is_badvalue()
            && rust_yaml["permissions"]["contents"].as_str() == Some("read")
            && rust_yaml["permissions"]["id-token"].is_badvalue(),
        "coverage must inherit workflow read-only permissions without OIDC token access"
    );
    assert_cache_follows_toolchain("coverage", coverage_job);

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
        release_preflight.starts_with("#!/bin/bash -p\ncase $- in\n")
            && workspace_publisher.starts_with("#!/bin/bash -p\ncase $- in\n")
            && release_common.contains("release_common_require_privileged_mode")
            && release_common.contains("release_common_sanitize_environment")
            && release_common.contains("/usr/bin/env -0")
            && release_common.contains("BASH_FUNC_*")
            && release_preflight.contains(
                "release_common_sanitize_environment \"${SCRIPT_DIR}/${SCRIPT_SOURCE##*/}\" \"$@\""
            )
            && workspace_publisher.contains(
                "release_common_sanitize_environment \"${SCRIPT_DIR}/${SCRIPT_SOURCE##*/}\" \"$@\""
            ),
        "release entrypoints must scrub Bash startup exports before child helpers"
    );
    assert!(
        release_common.contains("metadata = json.load(sys.stdin)")
            && release_preflight.contains(
                "release_common_workspace_metadata \"$CARGO_BIN\" \"$PYTHON_BIN\" \"$RUST_TOOLCHAIN\" sorted \"$RUSTUP_BIN\""
            )
            && workspace_publisher.contains(
                "release_common_workspace_metadata \"$CARGO_BIN\" \"$PYTHON_BIN\" \"$RUST_TOOLCHAIN\" release \"$RUSTUP_BIN\""
            ),
        "both release entrypoints should use the shared manifest validator"
    );
    assert!(
        !release_common.contains("awk")
            && !workspace_publisher.contains("awk")
            && release_common.contains("while IFS= read -r line")
            && release_common.contains("duplicate direct refs")
            && release_common.contains("duplicate peeled refs")
            && release_common.contains("unexpected ref")
            && release_common.contains("invalid SHA row")
            && release_common.contains("${sha,,}"),
        "remote tag resolution must be strict pure Bash with Bash lowercase conversion"
    );
    assert!(
        release_common.contains("builtin type -P")
            && workspace_publisher.contains("builtin type -P -- \"$checksum_tool\"")
            && workspace_publisher
                .contains("release_common_resolve_executable \"$checksum_candidate\" SHA256_BIN")
            && workspace_publisher.contains("\"$SHA256_BIN\"")
            && workspace_publisher.contains("${checksum,,}")
            && !workspace_publisher.contains("| tr "),
        "checksum helper must be resolved absolutely and invoked through its stored path"
    );
    assert!(
        release_common.contains(
            "\"$cargo_bin\" \"+${rust_toolchain}\" metadata --format-version 1 --no-deps --locked --offline"
        ),
        "shared workspace metadata must use Cargo --offline for both check modes"
    );
    assert!(
        release_common.contains("release_common_validate_local_rust_toolchain")
            && release_common.contains("toolchain list --verbose")
            && release_preflight.contains("RUSTUP_BIN")
            && workspace_publisher.contains("RUSTUP_BIN")
            && release_preflight.contains("export RUSTUP_AUTO_INSTALL=0")
            && workspace_publisher.contains("export RUSTUP_AUTO_INSTALL=0"),
        "both release check modes must prove the exact local Rust toolchain before Cargo"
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
    assert_actions_are_sha_pinned("setup-embedded-python", &embedded_python_action);
    let embedded_python = parse_yaml("embedded Python action", &embedded_python_action);
    let embedded_python_steps = embedded_python["runs"]["steps"]
        .as_vec()
        .expect("embedded Python composite should define steps");
    let python_setup = embedded_python_steps
        .iter()
        .find(|step| step["id"].as_str() == Some("setup-python"))
        .expect("embedded Python composite should expose setup-python output");
    assert!(
        embedded_python["runs"]["using"].as_str() == Some("composite")
            && python_setup["uses"].as_str()
                == Some("actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0")
            && python_setup["with"]["python-version"].as_str()
                == Some("${{ inputs.python-version }}")
            && python_setup["with"]["architecture"].as_str() == Some("x64")
            && python_setup["with"]["cache"].is_badvalue(),
        "embedded CPython must use the pinned official setup-python action with the exact requested version and no package cache"
    );
    let validate = embedded_python_steps
        .iter()
        .find(|step| step["name"].as_str() == Some("Validate embedded CPython"))
        .expect("embedded Python composite should validate the selected runtime");
    assert!(
        validate["shell"].as_str() == Some("bash")
            && validate["env"]["REQUESTED_PYTHON"].as_str() == Some("${{ inputs.python-version }}")
            && validate["env"]["PYTHON_EXECUTABLE"].as_str()
                == Some("${{ steps.setup-python.outputs.python-path }}"),
        "runtime validation must use the requested version and setup-python's exact interpreter output"
    );
    let cpython_jobs = [
        "cargo",
        "coverage",
        "compile-sweep",
        "python-compatibility",
        "abi3",
    ];
    for job_name in cpython_jobs {
        let job = workflow_job(&rust_yaml, job_name);
        assert_eq!(
            workflow_job_use_count(job, "./.github/actions/setup-embedded-python"),
            1,
            "Rust {job_name} should use the embedded Python composite action exactly once"
        );
        assert!(
            !workflow_job_uses(job, "actions/setup-python@"),
            "Rust {job_name} should not use the hosted setup-python action"
        );
    }
    let pypy_job = workflow_job(&rust_yaml, "pypy-external-ir");
    let pypy_setup = workflow_job_steps(pypy_job)
        .iter()
        .find(|step| {
            step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/setup-python@"))
        })
        .expect("PyPy job should use hosted setup-python");
    assert!(
        pypy_setup["uses"].as_str()
            == Some("actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0")
            && pypy_setup["with"]["python-version"].as_str() == Some("pypy3.11")
            && !workflow_job_uses(pypy_job, "./.github/actions/setup-embedded-python"),
        "PyPy must retain the pinned hosted setup-python action"
    );
    assert_eq!(
        rust_yaml["jobs"]
            .as_hash()
            .expect("workflow jobs should be a mapping")
            .values()
            .flat_map(workflow_job_steps)
            .filter(|step| {
                step["uses"]
                    .as_str()
                    .is_some_and(|uses| uses.starts_with("actions/setup-python@"))
            })
            .count(),
        1,
        "Rust workflow should retain hosted setup-python only for PyPy"
    );
    assert!(
        workflow_job_use_count(
            workflow_job(&pre_commit_yaml, "pre-commit"),
            "actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0"
        ) == 1
            && !workflow_job_uses(
                workflow_job(&pre_commit_yaml, "pre-commit"),
                "./.github/actions/setup-embedded-python"
            ),
        "pre-commit must retain the pinned hosted setup-python action"
    );
    for job_name in [
        "cargo",
        "compile-sweep",
        "windows-msrv-cross-check",
        "windows-msvc-cross-check",
        "apple-cross-check",
        "python-compatibility",
        "abi3",
        "pypy-external-ir",
        "graalpy-cross-check",
    ] {
        assert_cache_follows_toolchain(job_name, workflow_job(&rust_yaml, job_name));
    }
    let cargo_deny_job = workflow_job(&cargo_deny_yaml, "cargo-deny");
    assert!(
        workflow_job_steps(cargo_deny_job).iter().any(|step| {
            step["uses"].as_str() == Some("./.github/actions/setup-rust")
                && step["with"]["toolchain"].as_str() == Some("stable")
        }),
        "cargo-deny must use the same isolated stable Rust setup before native checks"
    );
    assert!(
        workflow_job_steps(cargo_deny_job).iter().any(|step| {
            step["uses"].as_str()
                == Some("taiki-e/install-action@1e29709c0ec63babbe8f266397a465f29a825f91")
                && step["with"]["tool"].as_str() == Some("cargo-deny@0.22.1")
        }),
        "cargo-deny must use the existing pinned native installer and version"
    );
    assert!(
        !workflow_job_uses(cargo_deny_job, "EmbarkStudios/cargo-deny-action@"),
        "cargo-deny must use its native CLI instead of a Docker-based action"
    );
    let cargo_deny_runs = workflow_job_runs(cargo_deny_job);
    assert_eq!(
        cargo_deny_runs
            .iter()
            .map(|run| run.matches("cargo deny --manifest-path ").count())
            .sum::<usize>(),
        1,
        "cargo-deny should have exactly one native invocation"
    );
    assert!(
        normalize_whitespace(&cargo_deny_runs.join("\n")).contains(
            r#"cargo deny --manifest-path "${{ matrix.manifest }}" --locked --all-features --config deny.toml check --allow license-exception-not-encountered advisories bans licenses sources"#
        ),
        "native cargo-deny invocation must preserve the checked CLI ordering and policy, and fail rather than re-resolve a drifted lock"
    );
    for manifest in [
        "Cargo.toml",
        "examples/ir_service/Cargo.toml",
        "crates/pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml",
        "crates/pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml",
        "examples/playground/Cargo.toml",
        "examples/playground/compiler/Cargo.toml",
        "examples/playground/curated/Cargo.toml",
    ] {
        assert!(
            cargo_deny_job["strategy"]["matrix"]["include"]
                .as_vec()
                .is_some_and(|entries| entries
                    .iter()
                    .any(|entry| entry["manifest"].as_str() == Some(manifest))),
            "cargo-deny matrix must retain manifest {manifest}"
        );
    }
    // The curated starter manifest exists only inside each shipped archive, so the
    // gate must write it from the generator rather than from a drifting copy.
    assert!(
        cargo_deny_job["strategy"]["matrix"]["include"]
            .as_vec()
            .is_some_and(|entries| entries.iter().any(|entry| {
                entry["manifest"].as_str() == Some("examples/playground/curated/Cargo.toml")
                    && entry["curated_starter"].as_bool() == Some(true)
            })),
        "cargo-deny must check the curated starter lock with the generated manifest"
    );
    let cargo_deny_steps = workflow_job_steps(cargo_deny_job);
    let curated_python = cargo_deny_steps.iter().position(|step| {
        step["uses"].as_str()
            == Some("actions/setup-python@6d4fd22b20465ccc0f7354476588e8df7c9ca0e0")
            && step["if"].as_str() == Some("${{ matrix.curated_starter }}")
            && step["with"]["python-version"].as_str() == Some("3.10")
    });
    let curated_materialize = cargo_deny_steps.iter().position(|step| {
        step["name"].as_str() == Some("Materialize curated starter manifest")
            && step["if"].as_str() == Some("${{ matrix.curated_starter }}")
            && step["env"]["MANIFEST"].as_str() == Some("${{ matrix.manifest }}")
            && step["run"].as_str().is_some_and(|run| {
                run.contains(r#"runpy.run_path(sys.argv[1])["cargo_toml"]()"#)
                    && run.contains("examples/playground/build-curated.py")
                    && run.contains(r#"> "$MANIFEST""#)
            })
    });
    assert!(
        curated_materialize.is_some(),
        "the curated starter manifest must come from build-curated.py's cargo_toml()"
    );
    assert!(
        curated_python.is_some_and(|python| curated_materialize.is_some_and(|step| python < step)),
        "the curated starter materialization must run on the pinned setup-python, not a runner's system Python"
    );
    assert_pre_commit_revisions_are_sha_pinned(&pre_commit_config);
    assert!(
        !dependabot_config.to_lowercase().contains("auto-merge")
            && !dependabot_config.to_lowercase().contains("automerge"),
        "Dependabot configuration must not enable auto-merge, bypassing human review"
    );
    let dependency_policy = workflow_job(&rust_yaml, "dependency-policy");
    let deny_aggregate = workflow_job(&rust_yaml, "deny");
    let deny_requirement = workflow_step(&rust_yaml, "deny", "Require dependency policy success");
    assert!(
        dependency_policy["uses"].as_str() == Some("./.github/workflows/cargo-deny.yml")
            && dependency_policy["runs-on"].is_badvalue(),
        "dependency-policy must call the reusable policy workflow without claiming a runner"
    );
    assert!(
        deny_aggregate["name"].as_str() == Some("deny")
            && deny_aggregate["needs"].as_str() == Some("dependency-policy")
            && deny_aggregate["if"].as_str() == Some("${{ always() }}")
            && deny_requirement["env"]["DEPENDENCY_POLICY_RESULT"].as_str()
                == Some("${{ needs['dependency-policy'].result }}")
            && workflow_job_runs(deny_aggregate)
                .iter()
                .any(|run| run.contains("test \"$DEPENDENCY_POLICY_RESULT\" = success"))
            && deny_aggregate["timeout-minutes"].as_i64() == Some(5),
        "deny aggregate must always run the required check and reject non-success results"
    );
    assert_eq!(
        workflow_job(&rust_yaml, "windows-msvc-cross-check")["runs-on"].as_str(),
        Some("windows-2025"),
        "Windows MSVC cross-check must run on hosted Windows"
    );
    for job in [
        workflow_job(&rust_yaml, "cargo"),
        dependency_policy,
        deny_aggregate,
        workflow_job(&cargo_deny_yaml, "cargo-deny"),
    ] {
        assert!(
            !workflow_job_has_continued_step(job),
            "CI matrix, reusable caller, and deny aggregate must not mask failures"
        );
    }
    for job_name in [
        "cargo",
        "compile-sweep",
        "windows-msrv-cross-check",
        "windows-msvc-cross-check",
        "apple-cross-check",
        "python-compatibility",
        "abi3",
        "pypy-external-ir",
        "graalpy-cross-check",
    ] {
        assert!(
            workflow_job(&rust_yaml, job_name)["needs"].as_str() == Some("rustfmt"),
            "Rust {job_name} must stay behind the rustfmt job"
        );
    }
    assert!(
        rust_yaml["env"]["CARGO_INCREMENTAL"].as_str() == Some("0")
            && rust_yaml["env"]["CARGO_PROFILE_DEV_DEBUG"].as_str() == Some("0")
            && rust_yaml["env"]["CARGO_PROFILE_TEST_DEBUG"].as_str() == Some("0")
            && workflow_job(&rust_yaml, "coverage")["needs"].as_str() == Some("rustfmt")
            && workflow_job(&rust_yaml, "cargo")["needs"].as_str() == Some("rustfmt"),
        "Rust CI should limit Cargo artifact size and keep coverage independent of matrix artifacts"
    );
    for job_name in ["cargo", "python-compatibility", "abi3"] {
        let job = workflow_job(&rust_yaml, job_name);
        assert!(
            workflow_job_runs(job)
                .iter()
                .any(|run| run.contains("cargo test --workspace --lib --bins --tests --examples")),
            "Rust {job_name} runtime tests must enumerate non-benchmark targets explicitly"
        );
    }
    let jobs = rust_yaml["jobs"]
        .as_hash()
        .expect("jobs should be a mapping");
    for (job_name, job) in jobs {
        for run in workflow_job_runs(job) {
            for command in run.lines().map(str::trim) {
                if command.starts_with("cargo test ") {
                    assert!(
                        !command.contains("--all-targets"),
                        "Rust {} test commands must not execute benchmark targets: {command}",
                        job_name.as_str().unwrap_or("unknown job")
                    );
                }
            }
        }
    }
    assert!(
        rust_yaml["jobs"]["platform-runtime"].is_badvalue()
            && rust_yaml["jobs"]["native-platforms"].is_badvalue(),
        "Rust workflow must not define duplicate Linux or free-threaded runtime jobs"
    );
    let cargo_job = workflow_job(&rust_yaml, "cargo");
    let cargo_runs = workflow_job_runs(cargo_job);
    assert!(
        workflow_job_steps(cargo_job).iter().any(|step| {
                step["uses"].as_str() == Some("./.github/actions/setup-embedded-python")
                    && step["with"]["python-version"].as_str()
                        == Some("${{ env.PYTHON_VERSION }}")
            })
            && cargo_runs.iter().any(|run| run.contains(
                "cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose"
            ))
            && cargo_job["strategy"]["matrix"]["toolchain"]
                .as_vec()
                .is_some_and(|toolchains| {
                    toolchains.iter().filter_map(Yaml::as_str).collect::<Vec<_>>()
                        == ["MSRV", "stable", "beta"]
                }),
        "Cargo matrix must retain CPython 3.10 all-feature runtime coverage across MSRV, stable, and beta"
    );
    for required in [
        "cargo check --workspace --all-targets --locked --verbose",
        "cargo check --workspace --all-targets --all-features --locked --verbose",
        "cargo test --workspace --lib --bins --tests --examples --locked --verbose",
        "cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose",
        "cargo test --workspace --doc --locked --verbose",
        "cargo test --workspace --doc --all-features --locked --verbose",
        "cargo test -p pyo3_bindgen_engine --test feature_bindings --features num-complex",
        "cargo test -p pyo3_bindgen_engine --test feature_bindings --features numpy",
    ] {
        assert!(
            cargo_runs.iter().any(|run| run.contains(required)),
            "consolidated Cargo matrix must preserve {required}"
        );
    }
    let python_compatibility_job = workflow_job(&rust_yaml, "python-compatibility");
    let python_compatibility_runs = workflow_job_runs(python_compatibility_job);
    assert!(
        python_compatibility_job["strategy"]["matrix"]["python"]
            .as_vec()
            .is_some_and(|versions| {
                ["3.9", "3.14", "3.14t"].iter().all(|required| {
                    versions
                        .iter()
                        .any(|version| version.as_str() == Some(required))
                })
            })
            && workflow_job_steps(python_compatibility_job).iter().any(|step| {
                step["uses"].as_str() == Some("./.github/actions/setup-embedded-python")
                    && step["with"]["python-version"].as_str()
                        == Some("${{ matrix.python }}")
            })
            && python_compatibility_runs.iter().any(|run| run.contains(
                "cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose"
            )),
        "Python compatibility matrix must own full-suite CPython 3.9 (the PyO3 floor), 3.14, and free-threaded 3.14t runtime coverage"
    );
    let apple_cross_check_job = workflow_job(&rust_yaml, "apple-cross-check");
    let apple_cross_check_runs = workflow_job_runs(apple_cross_check_job);
    let normalized_apple_cross_check_runs =
        normalize_whitespace(&apple_cross_check_runs.join("\n"));
    assert!(
        apple_cross_check_job["strategy"]["matrix"]["target"]
            .as_vec()
            .is_some_and(|targets| {
                targets.iter().filter_map(Yaml::as_str).collect::<Vec<_>>()
                    == ["aarch64-apple-darwin", "x86_64-apple-darwin"]
            })
            && apple_cross_check_job["steps"]
                .as_vec()
                .is_some_and(|steps| steps
                    .iter()
                    .all(|step| step["continue-on-error"].is_badvalue()))
            && !workflow_job_runs(apple_cross_check_job)
                .iter()
                .any(|run| run.contains("cargo test "))
            && !workflow_job_uses(apple_cross_check_job, "actions/setup-python@")
            && !workflow_job_has_continued_step(apple_cross_check_job)
            && apple_cross_check_runs
                .iter()
                .map(|run| run.matches("cargo check ").count())
                .sum::<usize>()
                == 3,
        "Apple cross-check must be explicit compile-only assurance"
    );
    for required in [
        "cargo check -p pyo3_bindgen_engine --all-targets --all-features --locked --verbose --target ${{ matrix.target }}",
        "cargo check -p pyo3_bindgen --all-targets --features numpy,num-complex --locked --verbose --target ${{ matrix.target }}",
        "cargo check -p pyo3_bindgen_cli --all-targets --all-features --locked --verbose --target ${{ matrix.target }}",
        // Target-dependent lints such as `result_large_err` fire only where a type's layout
        // differs, so the Linux Clippy lane cannot stand in for this one.
        "cargo clippy -p pyo3_bindgen_engine -p pyo3_bindgen_cli --all-targets --all-features --locked --no-deps --target ${{ matrix.target }} -- --deny warnings",
    ] {
        assert!(
            normalized_apple_cross_check_runs.contains(required),
            "Apple cross-check should contain {required}"
        );
    }
    assert!(
        !rust_workflow.contains("release:") && !rust_workflow.contains("cargo publish"),
        "publishing must not be coupled to publishing GitHub release metadata"
    );
    for required in [
        "x86_64-pc-windows-gnu",
        "x86_64-pc-windows-msvc",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "\"3.9\"",
        "\"3.14\"",
        "\"3.14t\"",
        "pypy3.11",
        "graalpy-cross-check:",
        "PYO3_CROSS_PYTHON_IMPLEMENTATION: \"GraalVM\"",
        "PYO3_CROSS_PYTHON_VERSION: \"3.13\"",
        "cargo check --locked --all-features --lib -p pyo3_bindgen_engine",
        "cargo check --locked --features numpy,num-complex --lib -p pyo3_bindgen",
        "cargo check --locked --all-features --bin pyo3_bindgen -p pyo3_bindgen_cli",
        "pyo3/abi3-py310",
        "cargo-hack@0.6.46",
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
            r#"cp "${fixture}/Cargo.toml.fixture" "${RUNNER_TEMP}/sweep-warm/Cargo.toml""#
        ) && rust_workflow.contains(
            r#"cp "${fixture}/Cargo.lock.fixture" "${RUNNER_TEMP}/sweep-warm/Cargo.lock""#
        ) && rust_workflow.contains(
            r#"CARGO_TARGET_DIR="${PYO3_BINDGEN_SWEEP_TARGET_DIR}" cargo check --quiet --locked"#
        ),
        "the compile-sweep warmup must build the committed locked sweep consumer"
    );
    let windows_msrv_job = workflow_job(&rust_yaml, "windows-msrv-cross-check");
    let windows_msrv_runs = workflow_job_runs(windows_msrv_job);
    let normalized_windows_msrv_runs = normalize_whitespace(&windows_msrv_runs.join("\n"));
    assert!(
        windows_msrv_job["env"]["PYO3_CROSS"].as_str() == Some("1")
            && windows_msrv_job["env"]["PYO3_CROSS_PYTHON_VERSION"].as_str() == Some("3.10")
            && windows_msrv_job["env"]["RUSTFLAGS"].as_str() == Some("-D warnings")
            && workflow_job_steps(windows_msrv_job).iter().any(|step| {
                step["uses"].as_str() == Some("./.github/actions/setup-rust")
                    && step["with"]["toolchain"].as_str() == Some("${{ env.MSRV }}")
                    && step["with"]["targets"].as_str() == Some("x86_64-pc-windows-gnu")
            }),
        "Windows MSRV cross-check should configure the expected cross target and toolchain"
    );
    assert_eq!(
        windows_msrv_runs
            .iter()
            .map(|run| run.matches("cargo check ").count())
            .sum::<usize>(),
        3,
        "Windows MSRV cross-check should run exactly three scoped cargo checks"
    );
    for required in [
        "cargo check -p pyo3_bindgen_engine --all-targets --all-features --locked --verbose --target x86_64-pc-windows-gnu",
        "cargo check -p pyo3_bindgen --all-targets --features numpy,num-complex --locked --verbose --target x86_64-pc-windows-gnu",
        "cargo check -p pyo3_bindgen_cli --all-targets --all-features --locked --verbose --target x86_64-pc-windows-gnu",
    ] {
        assert!(
            normalized_windows_msrv_runs.contains(required),
            "Windows MSRV cross-check should contain {required}"
        );
    }
    assert!(
        !windows_msrv_runs
            .iter()
            .any(|run| { run.contains("--workspace") || run.contains("pyo3_bindgen_macros") }),
        "Windows MSRV cross-check must exclude host-built proc macros"
    );
    let windows_msvc_job = workflow_job(&rust_yaml, "windows-msvc-cross-check");
    let windows_msvc_runs = workflow_job_runs(windows_msvc_job);
    let normalized_windows_msvc_runs = normalize_whitespace(&windows_msvc_runs.join("\n"));
    assert!(
        windows_msvc_job["env"]["PYO3_CROSS"].as_str() == Some("1")
            && windows_msvc_job["if"].is_badvalue()
            && windows_msvc_job["env"]["PYO3_CROSS_PYTHON_VERSION"].as_str() == Some("3.10")
            && windows_msvc_job["env"]["RUSTFLAGS"].as_str() == Some("-D warnings")
            && workflow_job_steps(windows_msvc_job).iter().any(|step| {
                step["uses"].as_str() == Some("./.github/actions/setup-rust")
                    && step["with"]["toolchain"].as_str() == Some("stable")
                    && step["with"]["targets"].as_str() == Some("x86_64-pc-windows-msvc")
            }),
        "Windows MSVC cross-check should configure the expected cross target and toolchain"
    );
    assert_eq!(
        windows_msvc_runs
            .iter()
            .map(|run| run.matches("cargo check ").count())
            .sum::<usize>(),
        3,
        "Windows MSVC cross-check should run exactly three scoped cargo checks"
    );
    for required in [
        "cargo check -p pyo3_bindgen_engine --all-targets --all-features --locked --verbose --target x86_64-pc-windows-msvc",
        "cargo check -p pyo3_bindgen --all-targets --features numpy,num-complex --locked --verbose --target x86_64-pc-windows-msvc",
        "cargo check -p pyo3_bindgen_cli --all-targets --all-features --locked --verbose --target x86_64-pc-windows-msvc",
    ] {
        assert!(
            normalized_windows_msvc_runs.contains(required),
            "Windows MSVC cross-check should contain {required}"
        );
    }
    assert!(
        workflow_job_steps(windows_msvc_job).iter().any(|step| {
            step["name"]
                .as_str()
                .is_some_and(|name| name.contains("compile-only") || name.contains("compile only"))
        }) || windows_msvc_runs
            .iter()
            .any(|run| run.contains("compile-only") || run.contains("compile-only assurance")),
        "Windows MSVC cross-check should identify compile-only assurance"
    );
    assert!(
        !windows_msvc_runs
            .iter()
            .any(|run| run.contains("cargo test ") || run.contains("cargo run "))
            && !workflow_job_has_continued_step(windows_msvc_job)
            && !windows_msvc_runs
                .iter()
                .any(|run| { run.contains("--workspace") || run.contains("pyo3_bindgen_macros") }),
        "Windows MSVC cross-check must remain scoped compile-only assurance"
    );
    let graalpy_job = workflow_job(&rust_yaml, "graalpy-cross-check");
    let graalpy_runs = workflow_job_runs(graalpy_job);
    let normalized_graalpy_runs = normalize_whitespace(&graalpy_runs.join("\n"));
    assert!(
        graalpy_job["env"]["PYO3_CROSS"].as_str() == Some("1")
            && graalpy_job["env"]["PYO3_CROSS_PYTHON_VERSION"].as_str() == Some("3.13")
            && graalpy_job["env"]["PYO3_CROSS_PYTHON_IMPLEMENTATION"].as_str() == Some("GraalVM")
            && graalpy_job["env"]["RUSTFLAGS"].as_str() == Some("-D warnings"),
        "GraalPy job should configure the expected cross environment"
    );
    assert_eq!(
        graalpy_runs
            .iter()
            .map(|run| run.matches("cargo check ").count())
            .sum::<usize>(),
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
            normalized_graalpy_runs.contains(required),
            "GraalPy job should contain {required}"
        );
    }
    assert!(
        publish_workflow.contains("RELEASE_RUST_TOOLCHAIN: \"1.100.0\"")
            && release_common.contains("PINNED_RUST_TOOLCHAIN=\"1.100.0\"")
            && release_preflight.contains("RELEASE_RUST_TOOLCHAIN:-${PINNED_RUST_TOOLCHAIN}")
            && workspace_publisher.contains("RELEASE_RUST_TOOLCHAIN:-${PINNED_RUST_TOOLCHAIN}")
            && release_preflight.contains("release_common_validate_release_versions")
            && workspace_publisher.contains("release_common_validate_release_versions")
            && !release_preflight.contains("+stable")
            && !workspace_publisher.contains("+stable"),
        "release packaging and publication should use one exact Rust toolchain"
    );
    assert!(
        publish_workflow.contains("RELEASE_PYTHON_VERSION: \"3.10.22\"")
            && release_common.contains("PINNED_PYTHON_VERSION=\"3.10.22\"")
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
    // Verification (a build, so dependency code) lives only in the tokenless preflight.
    // The publisher holds the token and must never build: both of its Cargo mutations
    // carry --no-verify, and the verified checksum record replaces the build it skips.
    assert!(
        release_preflight.contains("--locked")
            && !release_preflight.contains("--no-verify")
            && workspace_publisher.matches("--no-verify").count() == 4
            && workspace_publisher.contains("`cargo publish --no-verify` in a reduced environment")
            && workspace_publisher.contains(
                "package --workspace --exclude pyo3_bindgen_examples --locked --no-verify\n"
            )
            && workspace_publisher.contains(
                "publish --package \"$package\" --registry crates-io --locked --no-verify; then"
            )
            && workspace_publisher.contains("release_common_read_verified_checksums")
            && workspace_publisher.contains("[[ \"$local_checksum\" == \"$verified_checksum\" ]]")
            && release_preflight.contains("release_common_write_archive_checksums"),
        "the preflight must verify packages and the token-holding publisher must never build"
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
    let token_flag_position = release_preflight
        .find("REGISTRY_TOKEN_WAS_PRESENT=false")
        .expect("release preflight should record token presence");
    let token_unset_position = release_preflight
        .find("unset CARGO_REGISTRY_TOKEN")
        .expect("release preflight should discard the crates.io token before helper commands");
    let package_position = release_preflight
        .find("package --workspace --exclude pyo3_bindgen_examples --locked")
        .expect("release preflight should package the workspace");
    let token_refusal_position = release_preflight
        .find("if [[ \"$CHECK_ONLY\" == false && \"$REGISTRY_TOKEN_WAS_PRESENT\" == true ]]")
        .expect("release preflight should refuse to verify while a token is present");
    let tool_resolution_position = release_preflight
        .find("release_common_resolve_executable \"$CARGO_BIN\" CARGO_BIN")
        .expect("release preflight should resolve Cargo");
    assert!(
        token_flag_position < token_unset_position
            && token_unset_position < token_refusal_position
            && token_refusal_position < tool_resolution_position
            && tool_resolution_position < package_position
            && release_preflight.contains("unset RELEASE_REGISTRY_TOKEN")
            && !release_preflight.contains("CARGO_REGISTRY_TOKEN is required")
            && release_preflight.contains("export -n REGISTRY_TOKEN_WAS_PRESENT"),
        "release preflight must refuse a registry token before it resolves or runs any tool"
    );
    assert!(
        workspace_publisher.contains("unset RELEASE_REGISTRY_TOKEN")
            && workspace_publisher.contains("export -n RELEASE_REGISTRY_TOKEN")
            && !workspace_publisher.contains("CARGO_REGISTRY_TOKEN=\"$RELEASE_REGISTRY_TOKEN\"")
            && workspace_publisher.contains(
                "if ! release_common_exec_with_registry_token \"$RELEASE_REGISTRY_TOKEN\" \\\n        \"$CARGO_BIN\" \"+${RUST_TOOLCHAIN}\" publish"
            )
            && workspace_publisher.matches("\"$RELEASE_REGISTRY_TOKEN\"").count() == 2
            && workspace_publisher.contains("[[ -n \"$RELEASE_REGISTRY_TOKEN\" ]] || die")
            && workspace_publisher.matches("\"$PREFLIGHT\"").count() == 2
            && workspace_publisher.contains(
                "preflight_args=(--check)\n    if [[ -n \"$REQUESTED_TAG\" ]]; then\n        preflight_args+=(--tag \"$REQUESTED_TAG\")\n    fi\n    \"$PREFLIGHT\" \"${preflight_args[@]}\""
            )
            && !workspace_publisher.contains("export CARGO_REGISTRY_TOKEN"),
        "publisher must pass the token only to the reduced-environment upload and run the preflight only in check mode"
    );
    let token_runner = bounded_section(
        &release_common,
        "release_common_exec_with_registry_token() {",
        "\n}\n",
        "shared release policy",
    );
    for required in [
        "PATH|HOME|CARGO_HOME|RUSTUP_HOME|RUSTUP_AUTO_INSTALL) ;;",
        "*) export -n \"${exported_name?}\" ;;",
        "done < <(compgen -e)",
        "CARGO_REGISTRY_TOKEN=\"$registry_token\" exec \"$@\"",
    ] {
        assert!(
            token_runner.contains(required),
            "the token runner should contain {required}"
        );
    }
    for (name, script) in [
        ("release preflight", release_preflight.as_str()),
        ("workspace publisher", workspace_publisher.as_str()),
    ] {
        assert!(
            !script.contains(r#"rev-parse --verify "refs/tags/"#),
            "{name} must not resolve local tags with an ambiguous rev-parse lookup"
        );
    }
    assert!(
        release_preflight.contains(
            "\ntag_commit=\"$(release_common_resolve_local_tag_commit \"$GIT_BIN\" \"$expected_tag\")\" ||"
        ) && release_preflight.contains(
            r#"final_tag_commit="$(release_common_resolve_local_tag_commit "$GIT_BIN" "$expected_tag")" ||"#
        ) && release_preflight.contains("[[ \"$final_tag_commit\" == \"$head_commit\" ]]")
            && release_preflight
                .contains("local tag ${expected_tag} changed during package verification"),
        "release preflight must check exact local tag identity before and after packaging"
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
        r#"current_tag="$(release_common_resolve_local_tag_commit "$GIT_BIN" "$expected_tag")" ||"#,
        "[[ \"$current_tag\" == \"$release_head\" ]]",
        "unset CARGO_REGISTRY_TOKEN",
        "release_common_resolve_remote_tag_commit",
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
            .find("verify_release_identity \"before packaging workspace ${workspace_version}\"")
            .zip(workspace_publisher.find("package --workspace --exclude pyo3_bindgen_examples"))
            .is_some_and(|(identity, package)| identity < package)
            && workspace_publisher.contains("repository_url")
            && workspace_publisher.contains("public_remote"),
        "publisher must pin repository identity before it packages"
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
        "sha:",
        "required: true",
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
        publish_workflow.contains("description: Exact release tag present in the public repository (vX.Y.Z)")
            && publish_workflow.contains("ref: ${{ inputs.sha }}")
            && publish_workflow.contains("EVENT_REPOSITORY: ${{ github.repository }}")
            && publish_workflow
                .contains("EVENT_REPOSITORY_OWNER_ID: ${{ github.repository_owner_id }}")
            && publish_workflow.contains("EVENT_REPOSITORY_ID: ${{ github.repository_id }}")
            && publish_workflow
                .contains("EVENT_REPOSITORY_VISIBILITY: ${{ github.repository_visibility }}")
            && publish_workflow.contains("EVENT_REF: ${{ github.ref }}")
            && publish_workflow.contains("EVENT_REF_PROTECTED: ${{ github.ref_protected }}")
            && publish_workflow.contains("EVENT_SHA: ${{ github.sha }}")
            && publish_workflow.contains("EVENT_WORKFLOW_REF: ${{ github.workflow_ref }}")
            && publish_workflow.contains("EVENT_WORKFLOW_SHA: ${{ github.workflow_sha }}")
            && publish_workflow.contains(
                "PYO3_BINDGEN_CRATES_IO_POLICY_SHA: ${{ vars.PYO3_BINDGEN_CRATES_IO_POLICY_SHA }}"
            )
            && publish_workflow.contains(
                "[[ \"$PYO3_BINDGEN_CRATES_IO_POLICY_SHA\" == \"$CANDIDATE_SHA\" ]]"
            )
            && publish_workflow.contains("expected_repository='AndrejOrsula/pyo3_bindgen'")
            && publish_workflow.contains("expected_repository_owner_id='22929099'")
            && publish_workflow.contains("expected_repository_id='745882942'")
            && publish_workflow.contains("expected_repository_visibility='public'")
            && publish_workflow.contains(
                "[[ \"$EVENT_REPOSITORY\" == \"$expected_repository\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_REPOSITORY_OWNER_ID\" == \"$expected_repository_owner_id\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_REPOSITORY_ID\" == \"$expected_repository_id\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_REPOSITORY_VISIBILITY\" == \"$expected_repository_visibility\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_REF\" == \"refs/tags/${CANDIDATE_TAG}\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_REF_TYPE\" == tag && \"$EVENT_REF_PROTECTED\" == true ]]"
            )
            && publish_workflow.contains("[[ \"$EVENT_SHA\" == \"$CANDIDATE_SHA\" ]]")
            && publish_workflow.contains(
                "expected_workflow_ref=\"${expected_repository}/.github/workflows/publish.yml@refs/tags/${CANDIDATE_TAG}\""
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_WORKFLOW_REF\" == \"$expected_workflow_ref\" ]]"
            )
            && publish_workflow.contains(
                "[[ \"$EVENT_WORKFLOW_SHA\" == \"$CANDIDATE_SHA\" ]]"
            )
            && publish_workflow.contains("checked_out_head=\"$(git rev-parse --verify 'HEAD^{commit}')\"")
            && publish_workflow.contains("peeled_tag=\"$(git rev-parse --verify \"refs/tags/${CANDIDATE_TAG}^{commit}\")\"")
            && publish_workflow.contains("Validate immutable release identity")
            && !publish_workflow.contains("expected_repository_visibility='private'"),
        "publish handoff should require the public candidate tag and reject private identities"
    );
    let identity_position = publish_workflow
        .find("Validate immutable release identity")
        .expect("publish workflow should validate identity");
    let auth_position = publish_workflow
        .find("rust-lang/crates-io-auth-action@")
        .expect("publish workflow should acquire OIDC credentials");
    let publish_position = publish_workflow
        .find("scripts/publish-workspace.sh")
        .expect("publish workflow should invoke the workspace publisher");
    assert!(
        identity_position < auth_position && auth_position < publish_position,
        "workflow identity gate must precede OIDC authentication and publication"
    );
    let publish_yaml = parse_yaml("publish workflow", &publish_workflow);
    let verify_job = workflow_job(&publish_yaml, "verify");
    let publish_job = workflow_job(&publish_yaml, "publish");
    let verify_runs = workflow_job_runs(verify_job).join("\n");
    let publish_runs = workflow_job_runs(publish_job).join("\n");
    assert!(
        permission_names(&publish_yaml["permissions"]) == Some(vec![("contents", "read")])
            && permission_names(&verify_job["permissions"]) == Some(vec![("contents", "read")])
            && verify_job["environment"].is_badvalue()
            && !workflow_job_uses(verify_job, "rust-lang/crates-io-auth-action@")
            && !verify_runs.contains("publish-workspace.sh")
            && !format!("{verify_job:?}").contains("CARGO_REGISTRY_TOKEN")
            && verify_runs.contains(
                "scripts/release-preflight.sh --tag \"$RELEASE_TAG\" --checksums \"$checksums\""
            )
            && verify_job["outputs"]["checksums"].as_str()
                == Some("${{ steps.verify.outputs.checksums }}"),
        "package verification must run in a job with no environment, OIDC permission or credential"
    );
    assert!(
        permission_names(&publish_job["permissions"])
            == Some(vec![("contents", "read"), ("id-token", "write")])
            && publish_job["needs"].as_str() == Some("verify")
            && publish_job["environment"].as_str() == Some("crates-io")
            && workflow_job_use_count(publish_job, "rust-lang/crates-io-auth-action@") == 1
            && publish_runs.matches("scripts/release-preflight.sh").count() == 1
            && publish_runs.contains("scripts/release-preflight.sh --check --tag \"$RELEASE_TAG\"")
            && publish_runs.contains(
                "scripts/publish-workspace.sh --tag \"$RELEASE_TAG\" --verified-checksums \"${RUNNER_TEMP}/verified-archives.sha256\""
            )
            && !publish_runs.contains("cargo ")
            && publish_workflow
                .contains("VERIFIED_ARCHIVE_CHECKSUMS: ${{ needs.verify.outputs.checksums }}"),
        "the credential-holding job must depend on verification and never build"
    );
    assert!(
        security_workflow.contains("schedule:")
            && cargo_deny_workflow
                .contains("taiki-e/install-action@1e29709c0ec63babbe8f266397a465f29a825f91",)
            && !cargo_deny_workflow.contains("cargo-deny-action@"),
        "security workflow should refresh advisory evidence on a schedule"
    );
    for required in [
        "crates/pyo3_bindgen_engine/tests/fixtures/num_complex_consumer/Cargo.toml",
        "crates/pyo3_bindgen_engine/tests/fixtures/numpy_consumer/Cargo.toml",
        "Cargo.toml.fixture",
        "Cargo.lock.fixture",
        "taiki-e/install-action@1e29709c0ec63babbe8f266397a465f29a825f91 # v2.87.31",
        "tool: cargo-deny@0.22.1",
        "--all-features --config deny.toml",
        "check --allow license-exception-not-encountered advisories bans licenses sources",
    ] {
        assert!(
            cargo_deny_workflow.contains(required),
            "reusable dependency checks should cover {required}"
        );
    }
    assert!(
        deny_config.contains(r#"{ allow = ["BSD-2-Clause"], crate = "numpy" }"#),
        "the license policy should permit the locked NumPy consumer fixture dependency"
    );
    assert!(
        security_policy.contains("security/advisories/new")
            && security_policy.contains("Do not open a public issue"),
        "security policy should provide a private disclosure route"
    );
    assert!(
        !publish_workflow.contains("--no-verify")
            && !publish_workflow.contains("CARGO_REGISTRY_TOKEN: ${{ secrets."),
        "publishing should leave verification to the scripts and use short-lived trusted credentials"
    );
    let workflow_input_lines = publish_workflow
        .lines()
        .filter(|line| line.contains("${{ inputs."));
    for line in workflow_input_lines {
        assert!(
            matches!(
                line.trim(),
                "ref: ${{ inputs.sha }}"
                    | "CANDIDATE_TAG: ${{ inputs.tag }}"
                    | "CANDIDATE_SHA: ${{ inputs.sha }}"
                    | "RELEASE_TAG: ${{ inputs.tag }}"
                    | "RELEASE_SHA: ${{ inputs.sha }}"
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

    let readme = fs::read_to_string(root.join("README.md")).expect("README.md should exist");
    let usage = fs::read_to_string(root.join("docs/USAGE.md")).expect("docs/USAGE.md should exist");
    let public_docs = fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");
    let notes = release_notes(&root, &release_minor_version(&root));

    let api_snippet = format!("targets the `pyo3` `{pyo3_minor_version}` API");
    let release_notes_snippet = format!("PyO3 `{pyo3_minor_version}`");

    assert!(
        readme.contains(&api_snippet),
        "README API compatibility note should track workspace pyo3 minor version"
    );
    let dependency_snippet = format!("pyo3 = {{ version = \"{pyo3_minor_version}\"");
    assert!(
        public_docs.contains(&dependency_snippet),
        "public crate docs dependency example should track workspace pyo3 minor version"
    );
    assert!(
        notes.contains(&release_notes_snippet),
        "release notes should name the workspace pyo3 minor version"
    );
    for (name, tutorial) in usage_build_tutorials(&usage) {
        assert!(
            tutorial.contains(&format!(r#"pyo3 = {{ version = "={pyo3_version}""#)),
            "usage guide {name} tutorial should pin the workspace pyo3 patch version"
        );
    }
}

#[test]
fn public_dependency_guidance_matches_generated_code_requirements() {
    let Some(root) = workspace_root() else {
        return;
    };
    let pyo3_version = workspace_pyo3_version(&root);
    let pyo3_minor_version = minor_version(&pyo3_version);
    let release_minor_version = release_minor_version(&root);
    let pyo3_dependency = format!("pyo3 = {{ version = \"{pyo3_minor_version}\"");
    let pinned_pyo3_dependency = format!("pyo3 = {{ version = \"={pyo3_version}\"");
    let facade_dependency = format!(
        "pyo3_bindgen = {{ version = \"{release_minor_version}\", features = [\"macros\"] }}"
    );

    let usage = fs::read_to_string(root.join("docs/USAGE.md")).expect("docs/USAGE.md should exist");
    let public_docs = fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
        .expect("pyo3_bindgen public docs should exist");

    for (name, document, build_dependency) in [
        (
            "usage guide",
            usage.as_str(),
            pinned_pyo3_dependency.as_str(),
        ),
        (
            "public docs",
            public_docs.as_str(),
            pyo3_dependency.as_str(),
        ),
    ] {
        let build_script = bounded_section(document, "Option 1: Build script", "Option 2:", name);
        let macros = bounded_section(document, "Option 2: Procedural macros", "Option 3:", name);

        assert!(
            build_script.contains(build_dependency),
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
