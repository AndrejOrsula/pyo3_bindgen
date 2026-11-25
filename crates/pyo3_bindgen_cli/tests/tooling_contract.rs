use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use std::env;
use yaml_rust2::{Yaml, YamlLoader};

#[cfg(unix)]
#[path = "support/owned_temp.rs"]
mod owned_temp;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .expect("CLI crate should be nested below the workspace root")
        .to_path_buf()
}

fn parse_workflow(path: &Path) -> Yaml {
    let source = fs::read_to_string(path).expect("workflow should be readable");
    YamlLoader::load_from_str(&source)
        .expect("workflow should be valid YAML")
        .into_iter()
        .next()
        .expect("workflow should contain a YAML document")
}

fn yaml_get<'a>(value: &'a Yaml, key: &str) -> &'a Yaml {
    yaml_get_opt(value, key).unwrap_or_else(|| panic!("YAML mapping should contain `{key}`"))
}

fn yaml_get_opt<'a>(value: &'a Yaml, key: &str) -> Option<&'a Yaml> {
    value
        .as_hash()
        .and_then(|mapping| mapping.get(&Yaml::String(key.to_owned())))
}

fn yaml_string<'a>(value: &'a Yaml, context: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{context} should be a string"))
}

fn workflow_step_by_name<'a>(steps: &'a Yaml, name: &str) -> (&'a Yaml, usize) {
    steps
        .as_vec()
        .unwrap_or_else(|| panic!("workflow steps for `{name}` should be a sequence"))
        .iter()
        .enumerate()
        .find(|(_, step)| {
            step.as_hash()
                .and_then(|mapping| mapping.get(&Yaml::String("name".to_owned())))
                .and_then(Yaml::as_str)
                == Some(name)
        })
        .map_or_else(
            || panic!("workflow should define the `{name}` step"),
            |(index, step)| (step, index),
        )
}

fn workflow_step_by_field<'a>(steps: &'a Yaml, field: &str, expected: &str) -> (&'a Yaml, usize) {
    steps
        .as_vec()
        .unwrap_or_else(|| panic!("workflow steps should be a sequence"))
        .iter()
        .enumerate()
        .find(|(_, step)| {
            step.as_hash()
                .and_then(|mapping| mapping.get(&Yaml::String(field.to_owned())))
                .and_then(Yaml::as_str)
                == Some(expected)
        })
        .map_or_else(
            || panic!("workflow should contain `{field}: {expected}"),
            |(index, step)| (step, index),
        )
}

fn workflow_step_run<'a>(step: &'a Yaml, label: &str) -> &'a str {
    yaml_string(yaml_get(step, "run"), label)
}

#[test]
fn cli_analysis_run_span_fields_are_cataloged() {
    let root = workspace_root();
    let source = fs::read_to_string(root.join("crates/pyo3_bindgen_cli/src/analysis_run.rs"))
        .expect("CLI analysis runner should exist");
    let span = source
        .split_once("let span = tracing::info_span!(")
        .map(|(_, span)| span.split_once(");").expect("run span should close").0)
        .expect("CLI analysis runner should define its run span");
    let contract = fs::read_to_string(root.join("docs/OBSERVABILITY_CONTRACT.md"))
        .expect("observability contract should exist");

    let span_fields = span.lines().filter_map(|line| {
        let line = line.trim();
        let (name, _) = line.split_once('=')?;
        let name = name.trim();
        (!name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(name)
    });
    for field in span_fields {
        assert!(
            contract.contains(&format!("`{field}`")),
            "CLI analysis_run span field `{field}` is missing from the observability catalog"
        );
    }
}

#[test]
fn rust_2024_edition_and_msrv_are_consistent() {
    let root = workspace_root();
    let manifest = fs::read_to_string(root.join("Cargo.toml"))
        .expect("workspace Cargo.toml must be readable for tooling contract checks");
    let workspace_msrv = manifest
        .split_once("rust-version = \"")
        .and_then(|(_, version)| version.split_once('"'))
        .map(|(version, _)| version)
        .expect("workspace rust-version should be declared");
    for required in ["edition = \"2024\"", "resolver = \"3\""] {
        assert!(
            manifest.contains(required),
            "workspace must declare {required}"
        );
    }
    for package in [
        "crates/pyo3_bindgen",
        "crates/pyo3_bindgen_engine",
        "crates/pyo3_bindgen_cli",
        "crates/pyo3_bindgen_macros",
        "examples",
    ] {
        let manifest = fs::read_to_string(root.join(package).join("Cargo.toml"))
            .expect("package Cargo.toml must be readable for tooling contract checks");
        assert!(manifest.contains("edition.workspace = true"), "{package}");
        assert!(
            manifest.contains("rust-version.workspace = true"),
            "{package}"
        );
    }
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    assert_eq!(
        yaml_string(
            yaml_get(yaml_get(&workflow, "env"), "MSRV"),
            "rust.yml MSRV"
        ),
        workspace_msrv
    );
    let ir_service = parse_workflow(&root.join(".github/workflows/ir-service.yml"));
    let steps = yaml_get(yaml_get(yaml_get(&ir_service, "jobs"), "portable"), "steps");
    let rust_setup = workflow_step_by_field(steps, "uses", "./.github/actions/setup-rust").0;
    let toolchain = yaml_get(yaml_get(rust_setup, "with"), "toolchain");
    assert_eq!(
        yaml_string(toolchain, "IR service Rust toolchain"),
        workspace_msrv
    );
}

#[test]
fn workspace_dependencies_follow_the_recorded_architecture() {
    let root = workspace_root();
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--no-deps",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .current_dir(&root)
        .output()
        .expect("cargo metadata should start");
    assert!(
        output.status.success(),
        "cargo metadata failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value =
        serde_json::from_slice(&output.stdout).expect("cargo metadata should return valid JSON");
    let packages = metadata["packages"]
        .as_array()
        .expect("metadata should list workspace packages");
    let expected = [
        ("pyo3_bindgen_cli", "pyo3_bindgen", "normal"),
        ("pyo3_bindgen_cli", "pyo3_bindgen", "dev"),
        ("pyo3_bindgen", "pyo3_bindgen_engine", "normal"),
        ("pyo3_bindgen", "pyo3_bindgen_macros", "normal"),
        ("pyo3_bindgen_macros", "pyo3_bindgen_engine", "normal"),
        ("pyo3_bindgen_examples", "pyo3_bindgen", "normal"),
        ("pyo3_bindgen_examples", "pyo3_bindgen", "build"),
    ];
    let workspace_names = [
        "pyo3_bindgen_cli",
        "pyo3_bindgen",
        "pyo3_bindgen_engine",
        "pyo3_bindgen_macros",
        "pyo3_bindgen_examples",
    ];
    let mut actual = Vec::new();
    for package in packages {
        let from = package["name"]
            .as_str()
            .expect("workspace package should have a name");
        assert!(
            workspace_names.contains(&from),
            "unexpected workspace package {from}"
        );
        let dependencies = package["dependencies"]
            .as_array()
            .expect("package dependencies should be an array");
        for dependency in dependencies {
            let to = dependency["name"]
                .as_str()
                .expect("dependency should have a name");
            if workspace_names.contains(&to) {
                actual.push((from, to, dependency["kind"].as_str().unwrap_or("normal")));
            }
        }
    }
    actual.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(actual, expected, "workspace dependency direction changed");
}

/// A source-responsibility gate, not a restriction on public direct-writer capabilities.
#[test]
fn artifact_values_and_production_delivery_keep_separate_responsibilities() {
    let root = workspace_root();
    let values = fs::read_to_string(root.join("crates/pyo3_bindgen_engine/src/artifact/value.rs"))
        .expect("the private artifact value module must exist");
    let compact_values: String = values.chars().filter(|c| !c.is_whitespace()).collect();
    for forbidden in [
        "std::fs",
        "std::path",
        "std::io",
        "write_atomically",
        "write_detailed",
        "PublicationSession",
        "PublicationPlan",
    ] {
        assert!(
            !compact_values.contains(forbidden),
            "pure artifact methods gained publication mechanics: {forbidden}"
        );
    }

    let codegen_root = fs::read_to_string(root.join("crates/pyo3_bindgen_engine/src/codegen.rs"))
        .expect("the Codegen root module must exist");
    assert!(
        codegen_root
            .lines()
            .any(|line| line.trim() == "mod output;"),
        "Codegen must wire its output implementation module"
    );

    for relative in [
        "crates/pyo3_bindgen_engine/src/codegen.rs",
        "crates/pyo3_bindgen_engine/src/codegen/output.rs",
        "crates/pyo3_bindgen_cli/src/generation.rs",
        "crates/pyo3_bindgen_cli/src/analysis_run.rs",
    ] {
        let source =
            fs::read_to_string(root.join(relative)).expect("source contract file must be readable");
        let production = source
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(source.as_str(), |(production, _)| production);
        let compact: String = production.chars().filter(|c| !c.is_whitespace()).collect();
        for forbidden in [
            "write_atomically",
            "write_detailed",
            "fs::write(",
            "artifact.write(",
        ] {
            assert!(
                !compact.contains(forbidden),
                "{relative} regained direct artifact publication: {forbidden}"
            );
        }
    }

    let output = fs::read_to_string(root.join("crates/pyo3_bindgen_engine/src/codegen/output.rs"))
        .expect("Codegen output implementation must exist");
    assert!(
        output.contains("impl Codegen {")
            && output.contains("publication.publish_output(&emitted.artifact)")
            && output.contains("publication.publish_output_if_changed(&emitted.artifact)"),
        "Codegen output methods must delegate both delivery modes through the publication session"
    );
}

#[test]
fn production_cli_leaves_delivery_state_inside_the_facade_session() {
    let root = workspace_root();
    let public_root = fs::read_to_string(root.join("crates/pyo3_bindgen_cli/src/lib.rs"))
        .expect("CLI public root must be readable for re-export contract checks");
    assert!(
        public_root.contains("pub use generation::run;"),
        "CLI root must retain the public generation entry point"
    );
    let outcome_exports = public_root
        .split_once("pub use outcome::{")
        .and_then(|(_, exports)| exports.split_once("};"))
        .map(|(exports, _)| {
            exports
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .collect::<Vec<_>>()
        })
        .expect("CLI root must re-export outcome types from `outcome`");
    for export in ["DeliveryReceipt", "DeliveryState", "RunOutcome", "RunState"] {
        assert!(
            outcome_exports.contains(&export),
            "CLI root must retain the public outcome re-export `{export}`"
        );
    }

    for relative in [
        "crates/pyo3_bindgen_cli/src/generation.rs",
        "crates/pyo3_bindgen_cli/src/analysis_run.rs",
    ] {
        let source = fs::read_to_string(root.join(relative))
            .expect("delivery contract file must be readable");
        // The generation module keeps a test-only import for its unit tests; the ownership gate
        // applies to production code.
        let source = source.replace(
            "#[cfg(test)]\nuse pyo3_bindgen::{PublicationPlan, PublicationPolicy};\n",
            "",
        );
        // Compatibility root reexports remain public. Check command orchestration,
        // including the opt-in adapter; read-only outcome conversion is a separate module.
        let operations = source
            .split_once("pub fn run(")
            .map_or(source.as_str(), |(_, rest)| rest);
        let production = operations
            .split_once("#[cfg(test)]\nmod tests")
            .map_or(operations, |(production, _)| production);
        for forbidden in [
            "PublicationPlan",
            "PublicationPolicy",
            "RunState",
            "DeliveryState",
            "DeliveryReceipt",
            "ReportWriteAttempt",
            ".delivery",
            "set_operation_id",
            "output_delivery_receipt",
        ] {
            assert!(
                !production.contains(forbidden),
                "{relative} regained delivery ownership: {forbidden}"
            );
        }
        for required in ["Request::new", ".finish(", ".write_stdout("] {
            assert!(
                production.contains(required),
                "{relative} lost facade delegation: {required}"
            );
        }
    }
}

fn pre_commit_ci_version(workflow: &Yaml) -> &str {
    let steps = yaml_get(workflow_job(workflow, "pre-commit"), "steps");
    steps
        .as_vec()
        .expect("pre-commit job steps should be a sequence")
        .iter()
        .filter_map(|step| {
            step.as_hash()?
                .get(&Yaml::String("run".to_owned()))?
                .as_str()
        })
        .find_map(|run| {
            run.strip_prefix("python -m pip install \"pre-commit==")
                .and_then(|version| version.strip_suffix('\"'))
        })
        .expect("pre-commit workflow should install a pinned version")
}

fn workflow_job<'a>(workflow: &'a Yaml, name: &str) -> &'a Yaml {
    yaml_get(yaml_get(workflow, "jobs"), name)
}

fn workflow_step<'a>(job: &'a Yaml, name: &str) -> &'a Yaml {
    let steps = yaml_get(job, "steps");
    workflow_step_by_name(steps, name).0
}

fn workflow_dispatch_input<'a>(workflow: &'a Yaml, name: &str) -> &'a Yaml {
    yaml_get(
        yaml_get(
            yaml_get(yaml_get(workflow, "on"), "workflow_dispatch"),
            "inputs",
        ),
        name,
    )
}

fn workflow_job_steps(job: &Yaml) -> &[Yaml] {
    yaml_get(job, "steps")
        .as_vec()
        .expect("workflow job steps should be a sequence")
}

fn yaml_has_field(value: &Yaml, field: &str) -> bool {
    value
        .as_hash()
        .is_some_and(|mapping| mapping.contains_key(&Yaml::String(field.to_owned())))
}

fn yaml_value_string<'a>(value: &'a Yaml, field: &str, context: &str) -> &'a str {
    yaml_string(yaml_get(value, field), context)
}

fn workflow_run<'a>(step: &'a Yaml, context: &str) -> &'a str {
    yaml_value_string(step, "run", context)
}

fn workflow_run_strings(workflow: &Yaml) -> Vec<&str> {
    yaml_get(workflow, "jobs")
        .as_hash()
        .expect("workflow jobs should be a mapping")
        .values()
        .filter_map(|job| yaml_get_opt(job, "steps").and_then(Yaml::as_vec))
        .flat_map(|steps| steps.iter())
        .filter_map(|step| yaml_get_opt(step, "run").and_then(Yaml::as_str))
        .collect()
}

fn yaml_contains_key_recursive(value: &Yaml, key: &str) -> bool {
    match value {
        Yaml::Hash(mapping) => {
            mapping.contains_key(&Yaml::String(key.to_owned()))
                || mapping
                    .values()
                    .any(|value| yaml_contains_key_recursive(value, key))
        }
        Yaml::Array(values) => values
            .iter()
            .any(|value| yaml_contains_key_recursive(value, key)),
        _ => false,
    }
}

#[test]
fn playground_stages_the_curated_root_before_browser_tests_and_keeps_delivery_guards() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let steps = yaml_get(build, "steps");
    let (_, build_index) = workflow_step_by_name(steps, "Build the playground");
    let (stage_root, root_index) = workflow_step_by_name(steps, "Stage the curated site root");
    let (_, corpus_index) = workflow_step_by_name(steps, "Test the corpus on Pyodide");
    let (_, ui_index) = workflow_step_by_name(steps, "Test the page in a browser");
    let (_, curated_index) = workflow_step_by_name(steps, "Test the curated page in a browser");
    assert!(build_index < root_index && root_index < corpus_index);
    assert!(root_index < ui_index && root_index < curated_index);
    assert_eq!(
        workflow_run(stage_root, "site root staging"),
        "cp examples/playground/site/root.html \"${PLAYGROUND_WORK}/pages/index.html\""
    );
    assert!(!workflow_job_steps(build).iter().any(|step| {
        step.as_hash()
            .and_then(|mapping| mapping.get(&Yaml::String("name".to_owned())))
            .and_then(Yaml::as_str)
            == Some("Add the site root")
    }));
    let runner = yaml_string(yaml_get(build, "runs-on"), "playground runner");
    // The VM recipe executes amd64 host tools and builds i386 with native
    // GCC/binutils. Keep X64 until that recipe has an ARM64 cross-build port.
    assert_eq!(
        runner,
        HOSTED_LINUX_RUNNER.replace(
            "[\"GitHub-hosted runner\", \"Linux\"]",
            "[\"GitHub-hosted runner\", \"Linux\", \"X64\"]"
        ),
        "the VM build needs X64 while preserving the repository guards"
    );

    let workflow_source = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should be readable");
    for rationale in [
        "X64 is required by examples/playground/compiler/prepare-vm.py",
        "amd64 host tools and builds i386 SeaBIOS/Linux with native GCC/binutils",
    ] {
        assert!(
            workflow_source.contains(rationale),
            "the runner selector must explain its architecture requirement: {rationale}"
        );
    }
    assert_eq!(
        yaml_string(
            yaml_get(workflow_job(&workflow, "deploy"), "runs-on"),
            "Pages deployment runner"
        ),
        runner,
        "Pages deployment must share the build job's guarded hosted runner behavior"
    );
    assert_eq!(
        yaml_string(
            yaml_get(
                workflow_step(build, "Enforce public main Pages source"),
                "name"
            ),
            "Pages source guard name"
        ),
        "Enforce public main Pages source"
    );
    assert_eq!(
        yaml_string(
            yaml_get(
                workflow_step(
                    workflow_job(&workflow, "deploy"),
                    "Enforce public main Pages deployment"
                ),
                "name"
            ),
            "Pages deployment guard name"
        ),
        "Enforce public main Pages deployment"
    );
    assert_eq!(
        yaml_string(
            yaml_get(
                yaml_get(workflow_job(&workflow, "deploy"), "environment"),
                "name"
            ),
            "Pages environment"
        ),
        "github-pages"
    );
    let permissions = yaml_get(&workflow, "permissions");
    assert_eq!(
        yaml_string(yaml_get(permissions, "contents"), "contents permission"),
        "read"
    );
    let deploy_permissions = yaml_get(workflow_job(&workflow, "deploy"), "permissions");
    assert_eq!(
        yaml_string(
            yaml_get(deploy_permissions, "actions"),
            "actions permission"
        ),
        "read"
    );
    assert_eq!(
        yaml_string(yaml_get(deploy_permissions, "pages"), "Pages permission"),
        "write"
    );
    assert_eq!(
        yaml_string(yaml_get(deploy_permissions, "id-token"), "OIDC permission"),
        "write"
    );
}

#[test]
fn playground_requires_the_real_rust_runner_and_state_suites() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let build_step = workflow_step(build, "Build the playground");
    let steps = yaml_get(build, "steps");
    let (runner, runner_index) = workflow_step_by_name(steps, "Test the Rust runner in a browser");
    let (runner_state, state_index) =
        workflow_step_by_name(steps, "Test Rust runner state in a browser");

    assert!(
        yaml_get(build, "timeout-minutes").as_i64() == Some(150),
        "the bounded build job must allow the real compiler suite to finish"
    );
    assert!(
        workflow_run(build_step, "playground build").contains("examples/playground/build.sh")
            && fs::read_to_string(root.join("examples/playground/build.sh"))
                .expect("playground build script should exist")
                .contains("build-compiler.py"),
        "the CI build must prepare compiler assets before required browser tests"
    );
    for (name, step, script) in [
        ("runner", runner, "test:runner"),
        ("runner state", runner_state, "test:runner-state"),
    ] {
        let env = yaml_get(step, "env");
        assert!(
            yaml_string(
                yaml_get(env, "PLAYGROUND_REQUIRE_COMPILER"),
                "required compiler flag"
            ) == "1"
                && yaml_string(yaml_get(env, "PLAYGROUND_SITE"), "playground test site")
                    == "${{ env.PLAYGROUND_WORK }}/pages/playground"
                && workflow_run(step, "playground browser suite") == format!("npm run {script}"),
            "the required {name} suite must target the built site with compiler assets"
        );
        assert!(
            !yaml_has_field(step, "continue-on-error"),
            "the required {name} suite must fail CI on a missing asset or test failure"
        );
    }
    let (_, build_index) = workflow_step_by_name(steps, "Build the playground");
    assert!(build_index < runner_index && runner_index < state_index);
}

#[test]
fn playground_browser_install_uses_scoped_ipv4_first_and_is_required() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let install = workflow_step(build, "Install test dependencies");
    let install_run = workflow_run(install, "browser test dependency install");
    let workflow_text = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should be readable");

    assert!(
        install_run.contains("if browser=\"$(command -v google-chrome)\"; then")
            && install_run.contains("echo \"PLAYGROUND_BROWSER=${browser}\" >> \"${GITHUB_ENV}\""),
        "the installed Chrome path should keep setting PLAYGROUND_BROWSER"
    );
    assert!(
        install_run.contains(
            "NODE_OPTIONS=--dns-result-order=ipv4first node ./node_modules/playwright-core/cli.js install --no-progress chromium-headless-shell"
        ),
        "the pinned Playwright installer should use Node's scoped IPv4-first option"
    );
    assert!(
        install_run.contains("npm ci --ignore-scripts --no-audit --no-fund")
            && install_run.contains("set -euo pipefail")
            && !yaml_has_field(install, "continue-on-error")
            && !install_run.contains("|| true"),
        "dependency install and browser fallback must remain required"
    );
    assert!(
        install_run.matches("NODE_OPTIONS=").count() == 1
            && workflow_text.matches("NODE_OPTIONS").count() == 1
            && !install_run.contains("--require"),
        "the Node option must be limited to this downloader command without a preload"
    );
}

#[test]
fn playground_test_dependencies_pass_a_required_npm_audit() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let steps = yaml_get(build, "steps");
    let (_, install_index) = workflow_step_by_name(steps, "Install test dependencies");
    let (audit, audit_index) = workflow_step_by_name(steps, "Audit test dependencies");
    let (_, first_test_index) = workflow_step_by_name(steps, "Test the corpus on Pyodide");
    let audit_run = workflow_run(audit, "test dependency audit");

    assert!(
        install_index < audit_index && audit_index < first_test_index,
        "the audit must check the installed tree before any suite runs it"
    );
    assert!(
        yaml_string(
            yaml_get(audit, "working-directory"),
            "audit working directory"
        ) == "examples/playground",
        "the audit must read the playground lockfile and installed tree"
    );
    // Every playground package is a devDependency that runs on the CI runner, so
    // `--omit=dev` would audit nothing and still pass.
    assert!(
        audit_run.contains("set -euo pipefail")
            && audit_run.contains("npm audit --include=dev\n")
            && audit_run.contains(
                "npm audit signatures | awk '{ print } /^audited [1-9][0-9]* packages? / { audited = 1 } END { exit !audited }'"
            )
            && !audit_run.contains("--omit")
            && !audit_run.contains("--audit-level")
            && !audit_run.contains("|| true")
            && !yaml_has_field(audit, "continue-on-error"),
        "the npm advisory and signature audit must cover every installed package and stay required"
    );
}

#[test]
fn playground_checks_its_process_exit_reporter_before_the_suites_use_it() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let steps = yaml_get(build, "steps");
    let (reporter, reporter_index) = workflow_step_by_name(steps, "Test the process exit reporter");
    let (_, first_suite_index) = workflow_step_by_name(steps, "Test the corpus on Pyodide");

    // A suite whose test process dies prints only 'test failed' under the spec reporter;
    // every suite script also runs this reporter, which names the signal or exit code.
    assert!(
        reporter_index < first_suite_index
            && workflow_run(reporter, "process exit reporter test") == "npm run test:reporter"
            && yaml_string(
                yaml_get(reporter, "working-directory"),
                "reporter working directory"
            ) == "examples/playground"
            && !yaml_has_field(reporter, "continue-on-error"),
        "the process exit reporter must be tested, and required, before the suites rely on it"
    );
}

fn test_events(mode: &[&str], input: &str) -> (bool, String, String) {
    use std::io::Write as _;
    use std::process::Stdio;

    let python = env::var_os("PYO3_PYTHON").unwrap_or_else(|| "python3".into());
    let mut child = Command::new(python)
        .arg("-I")
        .arg(workspace_root().join("scripts/test-events.py"))
        .args(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("test events script should start");
    child
        .stdin
        .take()
        .expect("test events stdin should be piped")
        .write_all(input.as_bytes())
        .expect("test events input should be written");
    let output = child
        .wait_with_output()
        .expect("test events script should finish");
    (
        output.status.success(),
        String::from_utf8(output.stdout).expect("test events stdout should be UTF-8"),
        String::from_utf8(output.stderr).expect("test events stderr should be UTF-8"),
    )
}

#[test]
fn test_events_report_names_the_tests_a_dead_binary_left_running() {
    let (success, stdout, _) = test_events(
        &["report"],
        concat!(
            r#"{ "type": "suite", "event": "started", "test_count": 4 }"#,
            "\n",
            r#"{ "type": "test", "event": "started", "name": "a" }"#,
            "\n",
            r#"{ "type": "test", "event": "started", "name": "c" }"#,
            "\n",
            "plain line from a child process\n",
            r#"{ "type": "test", "name": "a", "event": "ok" }"#,
            "\n",
            r#"{ "type": "test", "event": "started", "name": "b" }"#,
            "\n",
            r#"{ "type": "test", "event": "timeout", "name": "c" }"#,
            "\n",
        ),
    );

    assert!(!success, "a suite without its summary event must fail");
    assert_eq!(
        stdout,
        concat!(
            "running 4 tests\n",
            "plain line from a child process\n",
            "test a ... ok\n",
            "test c has been running for over 60 seconds\n",
            "test binary ended before its suite finished; 2 tests were still running:\n",
            "    b\n",
            "    c\n",
        )
    );
}

#[test]
fn test_events_report_prints_failed_tests_with_their_output() {
    let (success, stdout, _) = test_events(
        &["report"],
        concat!(
            r#"{ "type": "suite", "event": "started", "test_count": 2 }"#,
            "\n",
            r#"{ "type": "test", "event": "started", "name": "x" }"#,
            "\n",
            r#"{ "type": "test", "event": "started", "name": "y" }"#,
            "\n",
            r#"{ "type": "test", "name": "x", "event": "failed", "stdout": "boom\n" }"#,
            "\n",
            r#"{ "type": "test", "name": "y", "event": "ignored" }"#,
            "\n",
            r#"{ "type": "suite", "event": "failed", "passed": 0, "failed": 1, "ignored": 1, "measured": 0, "filtered_out": 0, "exec_time": 0.25 }"#,
            "\n",
        ),
    );

    assert!(!success, "a failed suite must fail");
    assert_eq!(
        stdout,
        concat!(
            "running 2 tests\n",
            "test x ... FAILED\n",
            "test y ... ignored\n",
            "\nfailures:\n\n---- x stdout ----\nboom\n\n",
            "test result: FAILED. 0 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.25s\n",
        )
    );
}

#[test]
fn test_events_report_passes_only_completed_suites_that_ran_tests() {
    let passing = concat!(
        r#"{ "type": "suite", "event": "started", "test_count": 1 }"#,
        "\n",
        r#"{ "type": "test", "event": "started", "name": "z" }"#,
        "\n",
        r#"{ "type": "test", "name": "z", "event": "ok" }"#,
        "\n",
        r#"{ "type": "suite", "event": "ok", "passed": 1, "failed": 0, "ignored": 0, "measured": 0, "filtered_out": 0, "exec_time": 0.5 }"#,
        "\n",
    );
    let (success, stdout, _) = test_events(&["report"], passing);
    assert!(success, "a completed passing suite must pass: {stdout}");
    assert!(stdout.ends_with(
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.50s\n"
    ));

    // A binary that printed nothing, or filtered every test out, checked nothing.
    let (success, stdout, _) = test_events(&["report"], "child output without a newline");
    assert!(
        !success && stdout == "child output without a newline\nno test suite ran\n",
        "{stdout}"
    );
    let (success, stdout, _) = test_events(
        &["report"],
        concat!(
            r#"{ "type": "suite", "event": "started", "test_count": 0 }"#,
            "\n",
            r#"{ "type": "suite", "event": "ok", "passed": 0, "failed": 0, "ignored": 0, "measured": 0, "filtered_out": 3, "exec_time": 0.0 }"#,
            "\n",
        ),
    );
    assert!(!success && stdout.ends_with("no test passed\n"), "{stdout}");
}

#[test]
fn test_events_executable_selects_exactly_one_library_test_binary() {
    let artifact = |name: &str, kind: &str, test: bool, executable: &str| {
        serde_json::json!({
            "reason": "compiler-artifact",
            "target": { "name": name, "kind": [kind] },
            "profile": { "test": test },
            "executable": executable,
        })
        .to_string()
            + "\n"
    };
    let messages = [
        artifact("pyo3_bindgen_engine", "lib", false, ""),
        artifact(
            "pyo3_bindgen_engine",
            "lib",
            true,
            "/target/debug/deps/engine-1",
        ),
        artifact(
            "gymnasium_dogfood",
            "test",
            true,
            "/target/debug/deps/dogfood-2",
        ),
        artifact("pyo3_bindgen", "lib", true, "/target/debug/deps/facade-3"),
        r#"{ "reason": "build-finished", "success": true }"#.to_owned() + "\n",
    ]
    .concat();

    let (success, stdout, stderr) = test_events(&["executable", "pyo3_bindgen_engine"], &messages);
    assert!(success, "{stderr}");
    assert_eq!(stdout, "/target/debug/deps/engine-1\n");

    let (success, stdout, stderr) = test_events(&["executable", "pyo3_bindgen_cli"], &messages);
    assert!(
        !success
            && stdout.is_empty()
            && stderr == "expected one library test binary of pyo3_bindgen_cli: []\n",
        "a missing binary must fail: {stderr}"
    );
    let twice = messages + &artifact("pyo3_bindgen_engine", "lib", true, "/other/engine-4");
    let (success, stdout, _) = test_events(&["executable", "pyo3_bindgen_engine"], &twice);
    assert!(
        !success && stdout.is_empty(),
        "an ambiguous binary must fail"
    );

    let (success, _, stderr) = test_events(&["report", "pyo3_bindgen_engine"], "");
    assert!(!success && stderr.starts_with("usage: "), "{stderr}");
}

#[test]
fn cpython_matrix_names_the_engine_tests_in_flight_before_the_full_suite() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let steps = yaml_get(workflow_job(&workflow, "python-compatibility"), "steps");
    let (events, events_index) =
        workflow_step_by_name(steps, "Test the engine library with test events");
    let (boundary, boundary_index) = workflow_step_by_name(steps, "Test interpreter boundary");
    let full_suite = workflow_run(boundary, "interpreter boundary test");
    let run = workflow_run(events, "engine test events");

    // The engine library's test binary died by SIGSEGV with no test named. Its
    // libtest JSON events name the tests still running; they need `RUSTC_BOOTSTRAP` at run
    // time only, so the build stays the cached one the full suite reuses.
    let build = format!(
        "{full_suite} --no-run --message-format=json-render-diagnostics | \
         \"${{PYO3_PYTHON}}\" -I scripts/test-events.py executable pyo3_bindgen_engine"
    );
    let test = "(cd crates/pyo3_bindgen_engine && RUSTC_BOOTSTRAP=1 \"${binary}\" \
                -Z unstable-options --format json) | \
                \"${PYO3_PYTHON}\" -I scripts/test-events.py report";
    assert!(
        events_index + 1 == boundary_index
            && run.starts_with("set -euo pipefail\n")
            && run.contains(&format!("binary=\"$({build})\"\n"))
            && run
                .lines()
                .filter(|line| !line.starts_with('#') && line.contains("RUSTC_BOOTSTRAP"))
                .eq([test])
            && !yaml_has_field(events, "env")
            && !yaml_has_field(events, "continue-on-error"),
        "the CPython matrix must run the engine library with test events right before the full suite"
    );
}

#[test]
fn playground_artifact_uploads_are_opt_in_best_effort_and_deploy_required() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/playground.yml"));
    let build = workflow_job(&workflow, "build");
    let deploy = workflow_job(&workflow, "deploy");

    let deploy_input = workflow_dispatch_input(&workflow, "deploy");
    assert!(
        yaml_string(yaml_get(deploy_input, "type"), "deploy input type") == "boolean"
            && yaml_get(deploy_input, "default").as_bool() == Some(false),
        "Pages deployment must remain an opt-in manual input"
    );
    assert!(
        yaml_string(yaml_get(deploy, "if"), "deploy job condition")
            == "${{ github.event_name == 'workflow_dispatch' && inputs.deploy == true }}"
            && !yaml_has_field(deploy, "continue-on-error"),
        "Pages deployment must require explicit dispatch and propagate job failure"
    );

    let upload_artifacts = workflow_dispatch_input(&workflow, "upload_artifacts");
    assert!(
        yaml_string(
            yaml_get(upload_artifacts, "type"),
            "upload artifacts input type"
        ) == "boolean"
            && yaml_get(upload_artifacts, "default").as_bool() == Some(false),
        "review artifact uploads must be an opt-in manual input"
    );

    let screenshots = workflow_step(build, "Upload screenshots");
    assert_eq!(
        yaml_string(yaml_get(screenshots, "id"), "screenshots step id"),
        "screenshots"
    );
    assert_eq!(
        yaml_string(yaml_get(screenshots, "if"), "screenshots upload condition"),
        "${{ always() && github.event_name == 'workflow_dispatch' && inputs.upload_artifacts }}"
    );
    assert_eq!(
        yaml_get(screenshots, "continue-on-error").as_bool(),
        Some(true)
    );

    let site = workflow_step(build, "Upload the site");
    assert_eq!(
        yaml_string(yaml_get(site, "id"), "site upload step id"),
        "site_artifact"
    );
    assert_eq!(
        yaml_string(yaml_get(site, "if"), "site upload condition"),
        "${{ github.event_name == 'workflow_dispatch' && (inputs.deploy || inputs.upload_artifacts) }}"
    );
    assert_eq!(
        yaml_string(
            yaml_get(site, "continue-on-error"),
            "site upload failure policy"
        ),
        "${{ !inputs.deploy }}"
    );
    assert_eq!(
        yaml_string(
            yaml_get(yaml_get(site, "with"), "if-no-files-found"),
            "site artifact missing-file policy"
        ),
        "error"
    );

    let upload_report = workflow_step(build, "Report optional artifact upload failures");
    assert_eq!(
        yaml_string(
            yaml_get(upload_report, "if"),
            "artifact failure report condition"
        ),
        "${{ always() && (steps.screenshots.outcome == 'failure' || (github.event_name == 'workflow_dispatch' && inputs.upload_artifacts && !inputs.deploy && steps.site_artifact.outcome == 'failure')) }}"
    );
    assert_eq!(
        yaml_string(
            yaml_get(yaml_get(upload_report, "env"), "DEPLOY_REQUESTED"),
            "deploy requested environment"
        ),
        "${{ inputs.deploy }}"
    );
    assert!(workflow_run(upload_report, "artifact failure reporting script").contains(
        "if [[ \"${SITE_ARTIFACT_OUTCOME}\" == failure && \"${DEPLOY_REQUESTED}\" != true ]]; then"
    ));

    for name in [
        "Build the native CLI for comparison",
        "Build the playground",
        "Test the corpus on Pyodide",
        "Test the page in a browser",
        "Test the curated page in a browser",
        "Verify and reproduce curated starters",
    ] {
        assert!(
            !yaml_has_field(workflow_step(build, name), "continue-on-error"),
            "required functional step {name} must fail the build"
        );
    }
    assert!(
        !yaml_has_field(build, "continue-on-error"),
        "the required build job must not mask failures"
    );

    assert_eq!(
        yaml_string(yaml_get(deploy, "needs"), "deploy prerequisite"),
        "build"
    );
    let deployment_guard = workflow_step(deploy, "Enforce public main Pages deployment");
    assert!(workflow_run(deployment_guard, "deployment guard").contains("GITHUB_EVENT_NAME"));
    let download = workflow_job_steps(deploy)
        .iter()
        .find(|step| {
            yaml_get_opt(step, "uses")
                .and_then(Yaml::as_str)
                .is_some_and(|uses| uses.starts_with("actions/download-artifact@"))
        })
        .expect("deploy job should download the site artifact");
    assert_eq!(
        yaml_string(
            yaml_get(yaml_get(download, "with"), "name"),
            "download artifact name"
        ),
        "playground-site"
    );
}

const HOSTED_LINUX_RUNNER: &str = "ubuntu-24.04";
const DENY_ADMISSION: &str = "${{ always() }}";

#[test]
fn all_linux_ci_jobs_use_supported_hosted_runners() {
    let root = workspace_root();
    let rust_workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let pre_commit_workflow = parse_workflow(&root.join(".github/workflows/pre-commit.yml"));
    let cargo_deny_workflow = parse_workflow(&root.join(".github/workflows/cargo-deny.yml"));
    let rust_jobs = [
        "rustfmt",
        "cargo",
        "compile-sweep",
        "windows-msrv-cross-check",
        "windows-msvc-cross-check",
        "apple-cross-check",
        "python-compatibility",
        "abi3",
        "pypy-external-ir",
        "graalpy-cross-check",
        "deny",
    ];
    for job_name in rust_jobs {
        let job = workflow_job(&rust_workflow, job_name);
        if job_name == "deny" {
            assert!(
                yaml_get_opt(job, "runs-on").is_some(),
                "deny aggregate should execute its success assertion"
            );
        }
        assert!(
            yaml_string(yaml_get(job, "runs-on"), "Rust job runner") == HOSTED_LINUX_RUNNER,
            "Rust {job_name} must use the GitHub-hosted Linux runner"
        );
    }
    let dependency_policy = workflow_job(&rust_workflow, "dependency-policy");
    assert!(
        yaml_string(
            yaml_get(dependency_policy, "uses"),
            "dependency-policy workflow"
        ) == "./.github/workflows/cargo-deny.yml",
        "dependency-policy must remain the reusable cargo-deny caller"
    );
    assert!(
        yaml_get_opt(dependency_policy, "runs-on").is_none(),
        "reusable dependency-policy caller must not claim a runner"
    );

    let pre_commit_job = workflow_job(&pre_commit_workflow, "pre-commit");
    assert!(
        yaml_string(yaml_get(pre_commit_job, "runs-on"), "pre-commit runner")
            == HOSTED_LINUX_RUNNER,
        "pre-commit must use the GitHub-hosted Linux runner"
    );
    let cargo_deny_job = workflow_job(&cargo_deny_workflow, "cargo-deny");
    assert!(
        yaml_string(yaml_get(cargo_deny_job, "runs-on"), "cargo-deny runner")
            == HOSTED_LINUX_RUNNER,
        "reusable cargo-deny must use the GitHub-hosted Linux runner"
    );

    let aggregate = workflow_job(&rust_workflow, "deny");
    assert!(
        yaml_string(yaml_get(aggregate, "if"), "deny aggregate admission") == DENY_ADMISSION
            && yaml_get(aggregate, "timeout-minutes").as_i64() == Some(5),
        "deny aggregate must retain the workflow condition and bounded timeout"
    );
    for job in [
        workflow_job(&rust_workflow, "cargo"),
        dependency_policy,
        aggregate,
        cargo_deny_job,
    ] {
        assert!(
            !yaml_contains_key_recursive(job, "continue-on-error"),
            "CI matrix, reusable caller, and deny aggregate must not mask failures"
        );
    }
    for workflow in [&rust_workflow, &pre_commit_workflow, &cargo_deny_workflow] {
        let jobs = yaml_get(workflow, "jobs")
            .as_hash()
            .expect("workflow jobs should be a mapping");
        assert!(
            jobs.values().all(|job| {
                // Any literal GitHub-hosted runner label list would skip the repository guard.
                yaml_get_opt(job, "runs-on")
                    .and_then(Yaml::as_vec)
                    .is_none_or(|labels| {
                        labels
                            .iter()
                            .all(|label| label.as_str() != Some("GitHub-hosted runner"))
                    })
            }),
            "persistent runner labels must not bypass the workflow conditions"
        );
    }
}

#[test]
fn cross_compiler_zig_archives_are_pinned_for_both_linux_hosts() {
    let root = workspace_root();
    let setup_script = fs::read_to_string(root.join("scripts/setup-cross-c.sh"))
        .expect("cross compiler setup script should be readable");

    for required in [
        "readonly zig_version=\"0.17.1\"",
        "zig_host=\"x86_64-linux\"",
        "zig_sha256=\"3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a\"",
        "zig_host=\"aarch64-linux\"",
        "zig_sha256=\"a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795\"",
    ] {
        assert!(
            setup_script.contains(required),
            "cross compiler setup script must pin {required}"
        );
    }
}

#[cfg(unix)]
#[test]
fn deny_aggregate_preserves_required_context_and_rejects_non_success_results() {
    use std::process::Command;

    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let dependency_policy = workflow_job(&workflow, "dependency-policy");
    let aggregate = workflow_job(&workflow, "deny");

    assert!(
        yaml_string(
            yaml_get(dependency_policy, "uses"),
            "dependency-policy workflow"
        ) == "./.github/workflows/cargo-deny.yml"
            && yaml_string(yaml_get(&workflow, "name"), "workflow name") == "Rust"
            && yaml_string(yaml_get(aggregate, "needs"), "deny prerequisite")
                == "dependency-policy"
            && yaml_string(yaml_get(aggregate, "if"), "deny aggregate condition") == DENY_ADMISSION,
        "deny must remain a public aggregate over the reusable dependency-policy job"
    );
    assert!(
        yaml_string(
            yaml_get(
                yaml_get(
                    workflow_step(aggregate, "Require dependency policy success"),
                    "env"
                ),
                "DEPENDENCY_POLICY_RESULT",
            ),
            "dependency-policy result environment"
        ) == "${{ needs['dependency-policy'].result }}",
        "deny aggregate must pass the reusable result through an environment variable"
    );
    let run_command = workflow_job_steps(aggregate)
        .iter()
        .find_map(|step| yaml_get_opt(step, "run").and_then(Yaml::as_str))
        .expect("deny aggregate should contain a run assertion");
    assert_eq!(run_command, r#"test "$DEPENDENCY_POLICY_RESULT" = success"#);
    for result in ["success", "failure", "skipped", "cancelled", ""] {
        let output = Command::new("sh")
            .args(["-c", run_command])
            .env("DEPENDENCY_POLICY_RESULT", result)
            .output()
            .expect("deny aggregate assertion shell should start");
        assert_eq!(
            output.status.success(),
            result == "success",
            "deny aggregate must reject dependency-policy result {result:?}"
        );
    }
}

#[test]
fn local_pre_commit_version_matches_ci_and_hook_path_is_portable() {
    let root = workspace_root();
    let installer = fs::read_to_string(root.join(".git_hooks/install.bash"))
        .expect("hook installer should exist");
    let config = fs::read_to_string(root.join(".pre-commit-config.yaml"))
        .expect("pre-commit configuration should exist");
    let workflow = parse_workflow(&root.join(".github/workflows/pre-commit.yml"));
    let version = pre_commit_ci_version(&workflow);

    assert_eq!(version, "4.6.0");
    assert!(
        config.contains(&format!("minimum_pre_commit_version: \"{version}\"")),
        "local pre-commit configuration should require the CI version"
    );
    assert!(
        installer.contains(&format!("PRE_COMMIT_VERSION={version}")),
        "hook installer should select the CI pre-commit version"
    );
    assert!(
        installer.contains("-m pip install --upgrade \"pre-commit==${PRE_COMMIT_VERSION}\""),
        "hook installer should enforce the pinned version without a user-site assumption"
    );
    assert!(
        installer
            .contains("\"${PRE_COMMIT_PYTHON}\" -m pre_commit install --install-hooks --config"),
        "hook installer should invoke the installed pre-commit module through its selected environment"
    );
    assert!(
        !installer.contains("command -v pre-commit") && !installer.contains("\npre-commit install"),
        "hook installer must not accept or invoke an unrelated pre-commit executable"
    );
    assert!(
        !installer.contains("pip install --user"),
        "hook installer must work in virtualenv and externally managed Python environments"
    );
    assert!(
        !installer.contains("readlink -f"),
        "hook installer must not depend on GNU readlink -f"
    );
    assert!(
        installer.contains("dirname \"${BASH_SOURCE[0]}\"") && installer.contains("pwd -P"),
        "hook installer should resolve its directory with portable shell primitives"
    );
}

#[test]
fn dependency_audit_runs_pinned_and_scoped_before_expensive_rust_jobs() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let rustfmt = workflow_job(&workflow, "rustfmt");
    let steps = yaml_get(rustfmt, "steps");
    let (_, setup_rust) = workflow_step_by_field(steps, "uses", "./.github/actions/setup-rust");
    let (install_step, install_audit) = workflow_step_by_field(
        steps,
        "uses",
        "taiki-e/install-action@1e29709c0ec63babbe8f266397a465f29a825f91",
    );
    let (_, audit) = workflow_step_by_field(
        steps,
        "run",
        "cargo machete --skip-target-dir . examples/playground examples/playground/compiler examples/ir_service",
    );
    let (_, format) = workflow_step_by_field(steps, "run", "cargo fmt --all --check --verbose");

    assert!(
        setup_rust < install_audit && install_audit < audit && audit < format,
        "pinned dependency audit must follow Rust setup and precede formatting and dependent build jobs"
    );
    assert!(
        yaml_string(
            yaml_get(yaml_get(install_step, "with"), "tool"),
            "pinned dependency audit tool"
        ) == "cargo-machete@0.10.1"
            && workflow_run_strings(&workflow)
                .iter()
                .map(|run| run.matches("cargo machete ").count())
                .sum::<usize>()
                == 1
            && workflow_run_strings(&workflow)
                .iter()
                .all(|run| !run.contains("--fix") && !run.contains("--with-metadata"))
            && !yaml_contains_key_recursive(rustfmt, "continue-on-error"),
        "dependency audit must be pinned, read-only, and run once across the root and three standalone workspaces"
    );
}

#[test]
fn ir_service_ci_checks_ui_syntax_without_claiming_runtime_coverage() {
    let root = workspace_root();
    let workflow_path = root.join(".github/workflows/ir-service.yml");
    let workflow = parse_workflow(&workflow_path);
    let portable = yaml_get(yaml_get(&workflow, "jobs"), "portable");
    let steps = yaml_get(portable, "steps");
    let (node_setup, node_index) = workflow_step_by_field(
        steps,
        "uses",
        "actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1",
    );
    let (syntax_step, syntax_index) =
        workflow_step_by_name(steps, "Check client JavaScript syntax (syntax-only)");
    let (backend_step, backend_index) =
        workflow_step_by_name(steps, "Test portable protocol and service behavior");
    let node_version = yaml_string(
        yaml_get(yaml_get(node_setup, "with"), "node-version"),
        "IR service Node version",
    );
    let env_node_version = yaml_string(
        yaml_get(yaml_get(&workflow, "env"), "NODE_VERSION"),
        "workflow Node version",
    );
    let no_continue_on_error = steps
        .as_vec()
        .expect("portable steps should be a sequence")
        .iter()
        .all(|step| {
            step.as_hash().is_some_and(|mapping| {
                !mapping.contains_key(&Yaml::String("continue-on-error".to_owned()))
            })
        });
    assert!(
        env_node_version == "26"
            && node_version == "${{ env.NODE_VERSION }}"
            && workflow_step_run(syntax_step, "JavaScript syntax check")
                == "node --check examples/ir_service/site/app.js"
            && workflow_step_run(backend_step, "IR service backend tests")
                == "cargo test --locked --manifest-path examples/ir_service/Cargo.toml --lib --test worker_protocol"
            && node_index < syntax_index
            && syntax_index < backend_index
            && no_continue_on_error
            && workflow_run_strings(&workflow)
                .iter()
                .all(|run| !run.contains("npm run")),
        "IR service CI should use the Node 26 LTS major and limit this UI gate to syntax while preserving protocol tests"
    );
}

#[test]
fn ci_uses_the_fail_closed_compile_sweep_wrapper() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let sweep = fs::read_to_string(root.join("scripts/compile-sweep.sh"))
        .expect("compile-sweep helper should exist");
    let requirements = fs::read_to_string(root.join("scripts/compile-sweep-requirements.txt"))
        .expect("compile-sweep requirements should exist");
    let sweep_job = workflow_job(&workflow, "compile-sweep");
    let runs = workflow_run_strings(&workflow);
    assert!(
        runs.iter()
            .any(|run| run.contains("scripts/compile-sweep.sh --tier all --require-heavy")),
        "CI must use the same explicit heavy-target contract as local runs"
    );
    assert!(
        runs.iter()
            .all(|run| !run.contains("--test compile_sweep --locked --verbose")),
        "CI must not bypass the wrapper's zero-match guard"
    );
    assert_eq!(
        requirements.lines().collect::<Vec<_>>(),
        [
            "numpy==2.2.6",
            "pandas==2.3.3",
            "scipy==1.15.3",
            "PyYAML==6.0.4",
            "requests==2.34.2",
            "gymnasium==1.4.0",
        ],
        "the shared sweep requirements must pin the exact six tested packages"
    );
    assert!(
        sweep.contains("scripts/compile-sweep-requirements.txt")
            && workflow_step_run(
                workflow_step(sweep_job, "Install pinned Python sweep dependencies"),
                "compile-sweep install",
            ) == "python -m pip install -r scripts/compile-sweep-requirements.txt",
        "the helper and actual sweep CI install must use the shared requirements file"
    );
    let cargo_job = workflow_job(&workflow, "cargo");
    assert!(
        workflow_job_steps(cargo_job)
            .iter()
            .filter_map(|step| step["run"].as_str())
            .any(|run| run.contains("gymnasium==1.3.0")),
        "the qualification smoke must retain the exact Gymnasium 1.3.0 surface"
    );
}

#[test]
fn ci_runtime_lanes_preserve_cpython_and_pypy_boundaries() {
    let root = workspace_root();
    let workflow = parse_workflow(&root.join(".github/workflows/rust.yml"));
    let pypy_external_ir = workflow_job(&workflow, "pypy-external-ir");

    let cargo = workflow_job(&workflow, "cargo");
    let python_compatibility = workflow_job(&workflow, "python-compatibility");
    let cargo_all_features_test = workflow_step(cargo, "cargo test (all features)");
    let python_runs: Vec<_> = workflow_job_steps(python_compatibility)
        .iter()
        .filter_map(|step| yaml_get_opt(step, "run").and_then(Yaml::as_str))
        .collect();
    assert!(
        yaml_get_opt(yaml_get(&workflow, "jobs"), "platform-runtime").is_none()
            && yaml_get_opt(yaml_get(&workflow, "jobs"), "native-platforms").is_none()
            && yaml_string(
                yaml_get(yaml_get(cargo, "env"), "PYO3_BINDGEN_REQUIRE_GYMNASIUM"),
                "Gymnasium runtime requirement",
            ) == "1"
            && workflow_run_strings(&workflow)
                .iter()
                .any(|run| run.contains("gymnasium==1.3.0"))
            && workflow_job_steps(cargo).iter().any(|step| {
                yaml_get_opt(yaml_get_opt(step, "with").unwrap_or(&Yaml::BadValue), "python-version")
                    .and_then(Yaml::as_str)
                    == Some("${{ env.PYTHON_VERSION }}")
            })
            && workflow_job_steps(cargo).iter().any(|step| {
                yaml_get_opt(step, "if")
                    .and_then(Yaml::as_str)
                    .is_some_and(|condition| condition.contains("matrix.toolchain == 'stable'"))
            })
            && workflow_run(cargo_all_features_test, "all-features cargo test")
                .contains("cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose")
            && yaml_get(yaml_get(python_compatibility, "strategy"), "matrix")["python"]
                .as_vec()
                .is_some_and(|versions| {
                    ["3.9", "3.14", "3.14t"].iter().all(|required| {
                        versions.iter().any(|version| version.as_str() == Some(required))
                    })
                })
            && workflow_job_steps(python_compatibility).iter().any(|step| {
                yaml_get_opt(yaml_get_opt(step, "with").unwrap_or(&Yaml::BadValue), "python-version")
                    .and_then(Yaml::as_str)
                    == Some("${{ matrix.python }}")
            })
            && python_runs.iter().any(|run| {
                run.contains("cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose")
            }),
        "Cargo and Python compatibility matrices must own the Linux CPython 3.10 and CPython/free-threaded runtime lanes"
    );
    for job_name in [
        "windows-msrv-cross-check",
        "windows-msvc-cross-check",
        "apple-cross-check",
    ] {
        let cross_check = workflow_job(&workflow, job_name);
        assert!(
            yaml_string(yaml_get(cross_check, "runs-on"), "cross-check runner")
                == HOSTED_LINUX_RUNNER
                && yaml_string(
                    yaml_get(yaml_get(cross_check, "env"), "PYO3_CROSS"),
                    "cross compilation flag",
                ) == "1"
                && workflow_job_steps(cross_check).iter().any(|step| {
                    yaml_get_opt(step, "run")
                        .and_then(Yaml::as_str)
                        .is_some_and(|run| run.contains("cargo check "))
                })
                && workflow_job_steps(cross_check).iter().all(|step| {
                    yaml_get_opt(step, "run")
                        .and_then(Yaml::as_str)
                        .is_none_or(|run| !run.contains("cargo test "))
                })
                && !yaml_contains_key_recursive(cross_check, "continue-on-error"),
            "{job_name} should retain required compile-only target coverage, not claim native execution"
        );
    }
    assert!(
        workflow_job_steps(pypy_external_ir).iter().any(|step| {
            yaml_get_opt(
                yaml_get_opt(step, "with").unwrap_or(&Yaml::BadValue),
                "python-version",
            )
            .and_then(Yaml::as_str)
                == Some("pypy3.11")
        }) && workflow_job_steps(pypy_external_ir).iter().any(|step| {
            yaml_get_opt(step, "run")
                .and_then(Yaml::as_str)
                .is_some_and(|run| {
                    run.contains("crates/pyo3_bindgen_cli/tests/fixtures/minimal_ir.json")
                        && run.contains("cargo run --locked -p pyo3_bindgen_cli --")
                })
        }),
        "PyPy coverage should remain the scoped Python-free external-IR lane"
    );
    assert!(
        workflow_job_steps(pypy_external_ir).iter().all(|step| {
            yaml_get_opt(step, "run")
                .and_then(Yaml::as_str)
                .is_none_or(|run| !run.contains("cargo test --workspace"))
        }),
        "the PyPy external-IR lane must not run embedded/full workspace tests"
    );
}

#[cfg(unix)]
mod unix {
    use super::owned_temp::TempDir;
    use super::workspace_root;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::{env, fs};

    fn executable(path: &Path, body: &str) {
        fs::write(path, body).expect("test executable should be written");
        let mut permissions = fs::metadata(path)
            .expect("test executable metadata should be readable")
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).expect("test executable should be executable");
    }

    #[test]
    fn installer_works_without_readlink_from_an_unrelated_working_directory() {
        let temp = TempDir::create("tooling");
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("test bin directory should be created");
        let log = temp.path().join("pre-commit.log");

        executable(&bin.join("readlink"), "#!/bin/sh\nexit 97\n");
        executable(
            &bin.join("python"),
            "#!/bin/sh\nif [ \"$1\" = \"-c\" ]; then\n  exit 0\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pre_commit\" ]; then\n  printf '%s\\n' \"$PWD\" > \"$TOOL_LOG\"\n  shift 2\n  printf '%s\\n' \"$@\" >> \"$TOOL_LOG\"\n  exit 0\nfi\nexit 98\n",
        );
        executable(
            &bin.join("pre-commit"),
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" > \"$TOOL_LOG\"\nprintf '%s\\n' \"$@\" >> \"$TOOL_LOG\"\n",
        );

        let path = env::var_os("PATH").expect("PATH should be available");
        let path = format!("{}:{}", bin.display(), path.to_string_lossy());
        let root = workspace_root();
        let output = Command::new("bash")
            .arg(root.join(".git_hooks/install.bash"))
            .current_dir(temp.path())
            .env("PATH", path)
            .env("TOOL_LOG", &log)
            .output()
            .expect("portable hook installer should start");

        assert!(
            output.status.success(),
            "portable hook installer failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let invocation = fs::read_to_string(log).expect("fake pre-commit should be invoked");
        let mut lines = invocation.lines();
        assert_eq!(
            Path::new(lines.next().expect("fake pre-commit should log its cwd")),
            root
        );
        assert_eq!(lines.next(), Some("install"));
        assert_eq!(lines.next(), Some("--install-hooks"));
        assert_eq!(lines.next(), Some("--config"));
        let config = root.join(".pre-commit-config.yaml");
        assert_eq!(lines.next().map(Path::new), Some(config.as_path()));
    }

    #[test]
    fn installer_enforces_the_pin_and_uses_python_module_over_wrong_path_executable() {
        let temp = TempDir::create("tooling");
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("test bin directory should be created");
        let python_log = temp.path().join("python.log");
        let bare_log = temp.path().join("bare-pre-commit.log");

        executable(
            &bin.join("python"),
            "#!/bin/sh\nprintf 'python:%s\\n' \"$*\" >> \"$PYTHON_LOG\"\nif [ \"$1\" = \"-c\" ]; then\n  case \"$2\" in\n    *metadata.version*) test -f \"$PIN_MARKER\"; exit $? ;;\n    *sys.prefix*) exit 0 ;;\n  esac\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pip\" ]; then\n  touch \"$PIN_MARKER\"\n  exit 0\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pre_commit\" ]; then\n  exit 0\nfi\nexit 98\n",
        );
        executable(
            &bin.join("pre-commit"),
            "#!/bin/sh\nprintf '%s\\n' called > \"$BARE_LOG\"\nexit 97\n",
        );

        let path = env::var_os("PATH").expect("PATH should be available");
        let path = format!("{}:{}", bin.display(), path.to_string_lossy());
        let root = workspace_root();
        let output = Command::new("bash")
            .arg(root.join(".git_hooks/install.bash"))
            .current_dir(temp.path())
            .env("PATH", path)
            .env("PYTHON_LOG", &python_log)
            .env("BARE_LOG", &bare_log)
            .env("PIN_MARKER", temp.path().join("pin-installed"))
            .env("VIRTUAL_ENV", temp.path().join("venv"))
            .output()
            .expect("hook installer should start");

        assert!(
            output.status.success(),
            "hook installer failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let invocations = fs::read_to_string(python_log).expect("selected Python should be run");
        assert!(
            invocations.contains("python:-m pip install --upgrade pre-commit==4.6.0"),
            "installer should install the exact pinned package: {invocations}"
        );
        assert!(
            !invocations.contains("--user"),
            "virtualenv installation must not use the user site: {invocations}"
        );
        assert!(
            invocations.contains("python:-m pre_commit install --install-hooks --config"),
            "installer should invoke pre_commit as a module: {invocations}"
        );
        assert!(
            !bare_log.exists(),
            "installer must not invoke a pre-commit executable already found on PATH"
        );
    }

    #[test]
    fn installer_uses_a_git_local_venv_when_environment_marker_does_not_match_python() {
        let temp = TempDir::create("tooling");
        let bin = temp.path().join("bin");
        let git_dir = temp.path().join("git-dir");
        fs::create_dir(&bin).expect("test bin directory should be created");
        fs::create_dir(&git_dir).expect("fake git directory should be created");
        let python_log = temp.path().join("python.log");
        let pin_marker = temp.path().join("pin-installed");

        executable(
            &bin.join("python"),
            "#!/bin/sh\nprintf 'python:%s\\n' \"$*\" >> \"$PYTHON_LOG\"\nif [ \"$1\" = \"-c\" ]; then\n  case \"$2\" in\n    *metadata.version*) test -f \"$PIN_MARKER\"; exit $? ;;\n    *sys.prefix*) exit 1 ;;\n  esac\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"venv\" ]; then\n  mkdir -p \"$3/bin\"\n  cp \"$0\" \"$3/bin/python\"\n  chmod +x \"$3/bin/python\"\n  exit 0\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pip\" ]; then\n  touch \"$PIN_MARKER\"\n  exit 0\nfi\nif [ \"$1\" = \"-m\" ] && [ \"$2\" = \"pre_commit\" ]; then\n  exit 0\nfi\nexit 98\n",
        );
        executable(
            &bin.join("git"),
            "#!/bin/sh\nprintf '%s\\n' \"$FAKE_GIT_DIR\"\n",
        );

        let path = env::var_os("PATH").expect("PATH should be available");
        let path = format!("{}:{}", bin.display(), path.to_string_lossy());
        let root = workspace_root();
        let output = Command::new("bash")
            .arg(root.join(".git_hooks/install.bash"))
            .current_dir(temp.path())
            .env("PATH", path)
            .env("PYTHON_LOG", &python_log)
            .env("PIN_MARKER", &pin_marker)
            .env("FAKE_GIT_DIR", &git_dir)
            .env("VIRTUAL_ENV", temp.path().join("stale-venv-marker"))
            .output()
            .expect("hook installer should start");

        assert!(
            output.status.success(),
            "system-Python fallback failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let environment = git_dir.join("pyo3_bindgen-pre-commit-4.6.0");
        assert!(environment.join("bin/python").is_file());
        let invocations = fs::read_to_string(python_log).expect("selected Python should be run");
        assert!(invocations.contains(&format!("python:-m venv {}", environment.display())));
        assert!(invocations.contains("python:-m pip install --upgrade pre-commit==4.6.0"));
        assert!(!invocations.contains("--user"));
    }

    #[test]
    fn compile_sweep_rejects_unknown_and_zero_match_tiers() {
        let temp = TempDir::create("tooling");
        let root = workspace_root();
        let script = root.join("scripts/compile-sweep.sh");

        let invalid = Command::new("bash")
            .arg(&script)
            .args(["--tier", "typo"])
            .env("PYO3_BINDGEN_SWEEP_TARGET_DIR", temp.path().join("invalid"))
            .output()
            .expect("invalid-tier probe should run");
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("unknown tier: typo"));

        let fake_cargo = temp.path().join("cargo-no-match");
        executable(
            &fake_cargo,
            "#!/bin/sh\nprintf '%s\\n' 'test result: ok. 0 passed; 0 failed; 0 ignored'\n",
        );
        let no_match = Command::new("bash")
            .arg(&script)
            .args(["--tier", "heavy"])
            .env("CARGO_BIN", &fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("no-match"),
            )
            .output()
            .expect("zero-match probe should run");
        assert!(!no_match.status.success());
        assert!(
            String::from_utf8_lossy(&no_match.stderr).contains("matched no tests"),
            "zero-match sweep must fail closed: {}",
            String::from_utf8_lossy(&no_match.stderr)
        );
    }

    #[test]
    fn compile_sweep_requires_consumer_compile_evidence() {
        let temp = TempDir::create("tooling");
        let root = workspace_root();
        let script = root.join("scripts/compile-sweep.sh");
        let fake_cargo = temp.path().join("cargo-proof");

        executable(
            &fake_cargo,
            "#!/bin/sh\nprintf '%s\\n' 'test sweep_generation_is_byte_deterministic ... ok' 'test result: ok. 1 passed; 0 failed; 0 ignored'\n",
        );
        let no_compile = Command::new("bash")
            .arg(&script)
            .args(["--tier", "stdlib"])
            .env("CARGO_BIN", &fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("no-compile"),
            )
            .output()
            .expect("no-compile probe should run");
        assert!(!no_compile.status.success());
        assert!(
            String::from_utf8_lossy(&no_compile.stderr)
                .contains("ran without compiling a stdlib consumer"),
            "generation-only run must fail closed: {}",
            String::from_utf8_lossy(&no_compile.stderr)
        );

        executable(
            &fake_cargo,
            "#!/bin/sh\nprintf '%s\\n' 'test stdlib_flat_targets_generate_and_compile ... ok' 'PYO3_BINDGEN_COMPILE_SWEEP_COMPILED tier=stdlib batch=stdlib_flat' 'test result: ok. 1 passed; 0 failed; 0 ignored'\n",
        );
        let compiled = Command::new("bash")
            .arg(&script)
            .args(["--tier", "stdlib"])
            .env("CARGO_BIN", &fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("compiled"),
            )
            .output()
            .expect("compile-proof probe should run");
        assert!(
            compiled.status.success(),
            "explicit consumer compile evidence should pass\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&compiled.stdout),
            String::from_utf8_lossy(&compiled.stderr)
        );
        assert!(String::from_utf8_lossy(&compiled.stdout).contains("consumer compilation proven"));

        executable(
            &fake_cargo,
            "#!/bin/sh\nprintf '%s\\n' 'test heavy_traversed_targets_generate_and_compile ... ok' 'SKIPPED heavy target `numpy` (not importable)' 'test result: ok. 1 passed; 0 failed; 0 ignored'\n",
        );
        let skipped = Command::new("bash")
            .arg(&script)
            .args(["--tier", "heavy"])
            .env("CARGO_BIN", &fake_cargo)
            .env("PYO3_BINDGEN_SWEEP_TARGET_DIR", temp.path().join("skipped"))
            .output()
            .expect("permissive heavy skip probe should run");
        assert!(
            skipped.status.success(),
            "permissive all-skipped heavy tier should remain available\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&skipped.stdout),
            String::from_utf8_lossy(&skipped.stderr)
        );
        assert!(String::from_utf8_lossy(&skipped.stdout).contains("heavy targets)"));

        let required = Command::new("bash")
            .arg(&script)
            .args(["--tier", "heavy", "--require-heavy"])
            .env("CARGO_BIN", &fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("required"),
            )
            .output()
            .expect("required heavy compile probe should run");
        assert!(!required.status.success());
        assert!(
            String::from_utf8_lossy(&required.stderr).contains("ran without compiling a consumer"),
            "required heavy run must reject skipped-only evidence: {}",
            String::from_utf8_lossy(&required.stderr)
        );

        executable(
            &fake_cargo,
            "#!/bin/sh\nprintf '%s\\n' 'test stdlib_flat_targets_generate_and_compile ... ok' 'PYO3_BINDGEN_COMPILE_SWEEP_COMPILED tier=stdlib batch=stdlib_flat' 'test heavy_traversed_targets_generate_and_compile ... ok' 'SKIPPED heavy target `numpy` (not importable)' 'test result: ok. 2 passed; 0 failed; 0 ignored'\n",
        );
        let all_skipped = Command::new("bash")
            .arg(&script)
            .args(["--tier", "all"])
            .env("CARGO_BIN", &fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("all-skipped"),
            )
            .output()
            .expect("permissive all-tier heavy skip probe should run");
        assert!(
            all_skipped.status.success(),
            "all tier should preserve permissive heavy skips\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&all_skipped.stdout),
            String::from_utf8_lossy(&all_skipped.stderr)
        );
        assert!(String::from_utf8_lossy(&all_skipped.stdout).contains("heavy targets skipped"));

        let all_required = Command::new("bash")
            .arg(script)
            .args(["--tier", "all", "--require-heavy"])
            .env("CARGO_BIN", fake_cargo)
            .env(
                "PYO3_BINDGEN_SWEEP_TARGET_DIR",
                temp.path().join("all-required"),
            )
            .output()
            .expect("required all-tier heavy compile probe should run");
        assert!(!all_required.status.success());
        assert!(
            String::from_utf8_lossy(&all_required.stderr)
                .contains("required heavy consumers but none compiled"),
            "required all tier must reject skipped-only heavy evidence: {}",
            String::from_utf8_lossy(&all_required.stderr)
        );
    }
}

/// Every `--exclude <package>` in CI, release scripts, and the release procedure must name a real
/// workspace member. A silently stale name is not a cargo error: the exclusion simply stops
/// applying, so a package the release gate believes it skipped is built, tested, and packaged.
#[test]
fn excluded_package_names_exist_in_the_workspace() {
    let root = workspace_root();
    let manifest =
        fs::read_to_string(root.join("Cargo.toml")).expect("workspace manifest should exist");
    // `members` and `default-members` repeat the same paths, so collect the declared package names
    // through a set rather than trusting either list's length.
    let mut members = manifest
        .lines()
        .filter_map(|line| {
            let path = line.trim().trim_end_matches(',').trim_matches('"');
            (path.starts_with("crates/") || path == "examples").then_some(path)
        })
        .map(|path| {
            let member = fs::read_to_string(root.join(path).join("Cargo.toml"))
                .unwrap_or_else(|_| panic!("workspace member {path} should have a manifest"));
            member
                .lines()
                .find_map(|line| line.trim().strip_prefix("name = "))
                .map_or_else(
                    || panic!("workspace member {path} should declare a name"),
                    |name| name.trim().trim_matches('"').to_owned(),
                )
        })
        .collect::<Vec<_>>();
    members.sort();
    members.dedup();
    assert_eq!(
        members,
        [
            "pyo3_bindgen",
            "pyo3_bindgen_cli",
            "pyo3_bindgen_engine",
            "pyo3_bindgen_examples",
            "pyo3_bindgen_macros",
        ],
        "workspace membership changed; update every `--exclude` site with it"
    );

    for relative in [".github/workflows/rust.yml", "scripts/release-preflight.sh"] {
        let text = fs::read_to_string(root.join(relative))
            .unwrap_or_else(|_| panic!("{relative} should exist"));
        for (offset, _) in text.match_indices("--exclude ") {
            let excluded = text[offset + "--exclude ".len()..]
                .split_whitespace()
                .next()
                .unwrap_or_default();
            assert!(
                members.iter().any(|member| member == excluded),
                "{relative} excludes `{excluded}`, which is not a workspace member: {members:?}"
            );
        }
    }
}

/// Collect the names re-exported by `#[doc(hidden)] pub use` blocks in one crate root, skipping
/// blocks gated behind `__internal-test-hooks`. Platform-gated source blocks remain in the inventory.
fn non_test_hidden_exports(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = source;
    while let Some(offset) = rest.find("#[doc(hidden)]") {
        let preceding = &rest[..offset];
        let block_is_test_gated = preceding
            .lines()
            .rev()
            .take_while(|line| line.trim_start().starts_with("#[") || line.trim().is_empty())
            .any(|line| line.contains("__internal-test-hooks"));
        let after = &rest[offset..];
        let Some(end) = after.find(';') else { break };
        let item = &after[..end];
        rest = &after[end..];
        if block_is_test_gated || !item.contains("pub use") {
            continue;
        }
        let list = item.split_once('{').map_or_else(
            || item.rsplit("::").next().unwrap_or_default(),
            |(_, tail)| tail,
        );
        for name in list.split(',') {
            let name = name.trim().trim_end_matches('}').trim();
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                names.push(name.to_owned());
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The `#[doc(hidden)]` re-exports are a real semver surface on two published crates, so their
/// membership must change deliberately. Publication fault injection and the lock-owner counter
/// must never appear here: they are reachable only behind `__internal-test-hooks`, which no
/// published consumer enables.
#[test]
fn hidden_public_surface_is_pinned_and_excludes_test_hooks() {
    const ENGINE_EXPECTED: [&str; 24] = [
        "DeliveryDurability",
        "DeliveryKind",
        "DeliveryReceipt",
        "DeliveryState",
        "ExternalIrMetadata",
        "ExternalIrSourceContext",
        "IrArtifactOpenError",
        "MetadataFamily",
        "MetadataStatus",
        "OperationCode",
        "OperationFailure",
        "PublicationAttempt",
        "PublicationPlan",
        "PublicationPolicy",
        "PublicationSession",
        "PublicationTarget",
        "PublicationTargets",
        "ReportWriteAttempt",
        "RunFailure",
        "RunOutcome",
        "RunState",
        "StubManifestError",
        "StubManifestFacts",
        "read_stub_manifest",
    ];
    const FACADE_EXPECTED: [&str; 15] = [
        "DeliveryDurability",
        "DeliveryKind",
        "DeliveryReceipt",
        "DeliveryState",
        "ExternalIrMetadata",
        "ExternalIrSourceContext",
        "MetadataFamily",
        "MetadataStatus",
        "PublicationAttempt",
        "ReportWriteAttempt",
        "RunOutcome",
        "RunState",
        "StubManifestError",
        "StubManifestFacts",
        "read_stub_manifest",
    ];
    // Hidden items the facade defines itself rather than re-exporting from the engine. The
    // there, is reachable only as `pyo3_bindgen::publication::ExitClass`, and must not
    // reappear in the engine.
    const FACADE_OWNED: [&str; 1] = ["ExitClass"];
    const FACADE_TEST_ONLY: [&str; 3] =
        ["PublicationPlan", "PublicationPolicy", "PublicationSession"];
    const TEST_ONLY: [&str; 6] = [
        "LOCK_OWNER_COUNTER",
        "TestPublicationFailure",
        "inject_analysis_publication_failure_once",
        "inject_output_publication_failure_once",
        "inject_report_publication_failure_once",
        "inject_semantic_publication_failure_once",
    ];
    let root = workspace_root();
    let engine = fs::read_to_string(root.join("crates/pyo3_bindgen_engine/src/lib.rs"))
        .expect("engine crate root should exist");
    let facade = fs::read_to_string(root.join("crates/pyo3_bindgen/src/lib.rs"))
        .expect("facade crate root should exist");
    let facade_publication =
        fs::read_to_string(root.join("crates/pyo3_bindgen/src/publication.rs"))
            .expect("facade publication module should exist");

    let engine_hidden = non_test_hidden_exports(&engine);
    let facade_hidden = non_test_hidden_exports(&facade);
    assert_eq!(
        engine_hidden, ENGINE_EXPECTED,
        "engine hidden surface changed; review it as a public-API change: {engine_hidden:?}"
    );
    assert_eq!(
        facade_hidden, FACADE_EXPECTED,
        "facade hidden surface changed; review it as a public-API change: {facade_hidden:?}"
    );

    for name in TEST_ONLY {
        assert!(
            !engine_hidden.contains(&name.to_owned()),
            "{name} must stay behind the `__internal-test-hooks` feature in the engine"
        );
        assert!(
            !facade_hidden.contains(&name.to_owned()),
            "{name} must stay behind the `__internal-test-hooks` feature in the facade"
        );
        assert!(
            engine.contains(name) && facade.contains(name),
            "{name} should still be re-exported behind the feature"
        );
    }

    // The engine's plan and session types stay public for the facade, which wraps them; the
    // facade re-exports them only behind `__internal-test-hooks` for workspace tests.
    for name in FACADE_TEST_ONLY {
        assert!(
            engine_hidden.contains(&name.to_owned()) && !facade_hidden.contains(&name.to_owned()),
            "{name} must stay behind the `__internal-test-hooks` feature in the facade"
        );
        assert!(
            facade.contains(name),
            "{name} should still be re-exported by the facade behind the feature"
        );
    }

    for name in FACADE_OWNED {
        assert!(
            !engine_hidden.contains(&name.to_owned()),
            "{name} is facade-owned and must not be re-exported by the engine"
        );
        assert!(
            !facade_hidden.contains(&name.to_owned()),
            "{name} must be reachable only through the facade's publication module"
        );
        assert!(
            facade_publication.contains(&format!("pub use exit::{name};")),
            "{name} should be re-exported from the facade's own publication module"
        );
    }

    // Apart from its own items, the facade omits the engine-only publication target types and
    // the test-gated plan and session types, and adds no other engine re-exports.
    let facade_only: Vec<_> = facade_hidden
        .iter()
        .filter(|name| !engine_hidden.contains(name) && !FACADE_OWNED.contains(&name.as_str()))
        .collect();
    assert!(
        facade_only.is_empty(),
        "facade must not widen the hidden surface beyond the engine: {facade_only:?}"
    );
}

/// Returns the version quoted after `prefix` on the first line of `text` that contains it.
fn pinned_literal<'a>(text: &'a str, prefix: &str, context: &str) -> &'a str {
    let line = text
        .lines()
        .find(|line| line.contains(prefix))
        .unwrap_or_else(|| panic!("{context}: missing pin `{prefix}`"));
    let rest = &line[line.find(prefix).expect("line contains prefix") + prefix.len()..];
    let end = rest
        .find(['"', '\''])
        .unwrap_or_else(|| panic!("{context}: unterminated pin `{line}`"));
    &rest[..end]
}

fn locked_package_version(lockfile: &str, package: &str, context: &str) -> String {
    let marker = format!("name = \"{package}\"\nversion = \"");
    let start = lockfile
        .find(&marker)
        .unwrap_or_else(|| panic!("{context}: {package} is not locked"))
        + marker.len();
    lockfile[start..]
        .split('"')
        .next()
        .expect("lockfile version is quoted")
        .to_owned()
}

#[test]
fn pinned_literal_reads_only_the_named_pin() {
    let text = "a = \"=0.1.0\"\npyo3_version: '9.9.9',\n";
    assert_eq!(pinned_literal(text, "pyo3_version: '", "sample"), "9.9.9");
    assert_eq!(pinned_literal(text, "a = \"=", "sample"), "0.1.0");
    let lock = "[[package]]\nname = \"pyo3\"\nversion = \"0.2.0\"\n";
    assert_eq!(locked_package_version(lock, "pyo3", "sample"), "0.2.0");
}

#[test]
fn pyo3_version_literals_match_the_workspace_lockfile() {
    // These literals duplicate the locked PyO3 version, so a PyO3 bump that misses
    // one of them must fail here rather than in a playground build or a curated page.
    let root = workspace_root();
    let read = |relative: &str| {
        fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("read {relative}: {error}"))
    };
    let locked = locked_package_version(&read("Cargo.lock"), "pyo3", "Cargo.lock");
    let playground_locked = locked_package_version(
        &read("examples/playground/Cargo.lock"),
        "pyo3",
        "examples/playground/Cargo.lock",
    );
    assert_eq!(playground_locked, locked, "examples/playground/Cargo.lock");

    let pins = [
        ("Cargo.toml", "pyo3 = { version = \"="),
        ("Cargo.toml", "pyo3-build-config = { version = \"="),
        ("examples/playground/Cargo.toml", "pyo3 = { version = \"="),
        (
            "examples/playground/site/compiler-worker.js",
            "pyo3_version: '",
        ),
        (
            "examples/playground/build-compiler.py",
            "\"pyo3_version\": \"",
        ),
        ("examples/playground/build-curated.py", "PYO3_VERSION = \""),
        (
            "examples/playground/site/playground.py",
            "get(\"pyo3_version\") or \"",
        ),
    ];
    for (relative, prefix) in pins {
        let text = read(relative);
        assert_eq!(
            pinned_literal(&text, prefix, relative),
            locked,
            "{relative}: `{prefix}` must equal the locked PyO3 version"
        );
    }
}
