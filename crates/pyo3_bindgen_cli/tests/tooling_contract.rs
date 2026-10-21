use std::fs;
use std::path::{Path, PathBuf};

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

    for field in span.lines().filter_map(|line| {
        let line = line.trim();
        let (name, _) = line.split_once('=')?;
        let name = name.trim();
        (!name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(name)
    }) {
        assert!(
            contract.contains(&format!("`{field}`")),
            "CLI analysis_run span field `{field}` is missing from the observability catalog"
        );
    }
}

#[test]
fn rust_2024_edition_and_msrv_are_consistent() {
    let root = workspace_root();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    for required in [
        "edition = \"2024\"",
        "rust-version = \"1.85\"",
        "resolver = \"3\"",
    ] {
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
        let manifest = fs::read_to_string(root.join(package).join("Cargo.toml")).unwrap();
        assert!(manifest.contains("edition.workspace = true"), "{package}");
        assert!(
            manifest.contains("rust-version.workspace = true"),
            "{package}"
        );
    }
    let workflow = fs::read_to_string(root.join(".github/workflows/rust.yml")).unwrap();
    assert!(workflow.contains("MSRV: \"1.85\""));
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

    for relative in [
        "crates/pyo3_bindgen_engine/src/codegen.rs",
        "crates/pyo3_bindgen_cli/src/lib.rs",
        "crates/pyo3_bindgen_cli/src/analysis_run.rs",
    ] {
        let source = fs::read_to_string(root.join(relative)).unwrap();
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
        assert!(
            compact.contains(".publish_output("),
            "{relative} must delegate file output through the publication session"
        );
    }
}

#[test]
fn production_cli_leaves_delivery_state_inside_the_facade_session() {
    let root = workspace_root();
    for relative in [
        "crates/pyo3_bindgen_cli/src/lib.rs",
        "crates/pyo3_bindgen_cli/src/analysis_run.rs",
    ] {
        let source = fs::read_to_string(root.join(relative)).unwrap();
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

fn pre_commit_ci_version(workflow: &str) -> &str {
    workflow
        .lines()
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("run: python -m pip install \"pre-commit==")
                .and_then(|version| version.strip_suffix('\"'))
        })
        .expect("pre-commit workflow should install a pinned version")
}

#[test]
fn playground_stages_the_curated_root_before_browser_tests_and_keeps_delivery_guards() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should exist");
    let build_position = workflow
        .find("name: Build the playground")
        .expect("playground build step should exist");
    let root_position = workflow
        .find("name: Stage the curated site root")
        .expect("site root should be staged");
    let corpus_position = workflow
        .find("name: Test the corpus on Pyodide")
        .expect("corpus test step should exist");
    let ui_position = workflow
        .find("name: Test the page in a browser")
        .expect("UI test step should exist");
    let curated_position = workflow
        .find("name: Test the curated page in a browser")
        .expect("curated test step should exist");
    assert!(build_position < root_position && root_position < corpus_position);
    assert!(root_position < ui_position && root_position < curated_position);
    assert!(workflow.contains(
        "run: cp examples/playground/site/root.html \"${PLAYGROUND_WORK}/pages/index.html\""
    ));
    assert!(workflow.contains("PLAYGROUND_PAGES_ROOT: ${{ env.PLAYGROUND_WORK }}/pages"));
    assert!(!workflow.contains("name: Add the site root"));

    assert!(workflow.contains("fromJSON('[\"GitHub-hosted runner\", \"Linux\", \"X64\"]')"));
    assert!(workflow.contains("Enforce public main Pages source"));
    assert!(workflow.contains("Enforce public main Pages deployment"));
    assert!(workflow.contains("github-pages"));
    assert!(workflow.contains("actions: read"));
    assert!(workflow.contains("pages: write"));
    assert!(workflow.contains("id-token: write"));
}

#[test]
fn playground_requires_the_real_rust_runner_and_state_suites() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should exist");
    let build = workflow_job(&workflow, "build");
    let build_step = workflow_step(build, "Build the playground");
    let runner = workflow_step(build, "Test the Rust runner in a browser");
    let runner_state = workflow_step(build, "Test Rust runner state in a browser");

    assert!(
        build.contains("timeout-minutes: 150"),
        "the bounded build job must allow the real compiler suite to finish"
    );
    assert!(
        build_step.contains("examples/playground/build.sh")
            && fs::read_to_string(root.join("examples/playground/build.sh"))
                .expect("playground build script should exist")
                .contains("build-compiler.py"),
        "the CI build must prepare compiler assets before required browser tests"
    );
    for (name, step, script) in [
        ("runner", runner, "test:runner"),
        ("runner state", runner_state, "test:runner-state"),
    ] {
        assert!(
            step.contains("PLAYGROUND_REQUIRE_COMPILER: \"1\"")
                && step.contains("PLAYGROUND_SITE: ${{ env.PLAYGROUND_WORK }}/pages/playground")
                && step.contains(&format!("run: npm run {script}")),
            "the required {name} suite must target the built site with compiler assets"
        );
        assert!(
            !step.contains("continue-on-error"),
            "the required {name} suite must fail CI on a missing asset or test failure"
        );
    }

    let build_position = build.find("name: Build the playground").unwrap();
    let runner_position = build
        .find("name: Test the Rust runner in a browser")
        .unwrap();
    let state_position = build
        .find("name: Test Rust runner state in a browser")
        .unwrap();
    assert!(build_position < runner_position && runner_position < state_position);
}

#[test]
fn playground_browser_install_ipv4_fallback_is_scoped_and_required() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should exist");
    let build = workflow_job(&workflow, "build");
    let install = workflow_step(build, "Install test dependencies");

    assert!(
        install.contains("if browser=\"$(command -v google-chrome)\"; then")
            && install.contains("echo \"PLAYGROUND_BROWSER=${browser}\" >> \"${GITHUB_ENV}\""),
        "the installed Chrome path should keep setting PLAYGROUND_BROWSER"
    );
    assert!(
        install.contains(
            "node --require ./scripts/playwright-install-ipv4.cjs ./node_modules/playwright-core/cli.js install --no-progress chromium-headless-shell"
        ),
        "the pinned Playwright CLI fallback should load the scoped IPv4 preload"
    );
    assert!(
        install.contains("npm ci --ignore-scripts --no-audit --no-fund")
            && install.contains("set -euo pipefail")
            && !install.contains("continue-on-error")
            && !install.contains("|| true"),
        "dependency install and browser fallback must remain required"
    );
    assert!(
        !workflow.contains("NODE_OPTIONS")
            && workflow.matches("playwright-install-ipv4.cjs").count() == 1,
        "the preload must not leak into browser runtime or corpus steps"
    );
}

fn workflow_line_start(source: &str, marker: &str) -> Option<usize> {
    source.match_indices(marker).find_map(|(start, _)| {
        (start == 0 || source.as_bytes().get(start - 1) == Some(&b'\n')).then_some(start)
    })
}

fn workflow_step<'a>(job: &'a str, name: &str) -> &'a str {
    let marker = format!("      - name: {name}\n");
    let start = workflow_line_start(job, &marker)
        .unwrap_or_else(|| panic!("playground build job should define the {name} step"));
    let body = &job[start + marker.len()..];
    body.match_indices("\n      - ")
        .next()
        .map_or(body, |(end, _)| &body[..end])
}

fn workflow_mapping_entry<'a>(mapping: &'a str, indent: usize, name: &str) -> &'a str {
    let marker = format!("{}{name}:\n", " ".repeat(indent));
    let start = workflow_line_start(mapping, &marker)
        .unwrap_or_else(|| panic!("workflow mapping should define {name}"));
    let body = &mapping[start + marker.len()..];
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        let leading_spaces = content.len() - content.trim_start_matches(' ').len();
        if !content.trim().is_empty() && leading_spaces <= indent {
            return &body[..offset];
        }
        offset += line.len();
    }
    body
}

fn workflow_dispatch_input<'a>(workflow: &'a str, name: &str) -> &'a str {
    let events = workflow
        .split_once("on:\n")
        .map(|(_, body)| body)
        .expect("playground workflow should define event triggers");
    let dispatch = workflow_mapping_entry(events, 2, "workflow_dispatch");
    let inputs = workflow_mapping_entry(dispatch, 4, "inputs");
    workflow_mapping_entry(inputs, 6, name)
}

#[test]
fn playground_artifact_uploads_are_opt_in_best_effort_and_deploy_required() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/playground.yml"))
        .expect("playground workflow should exist");
    let build = workflow_job(&workflow, "build");
    let deploy = workflow_job(&workflow, "deploy");

    let deploy_input = workflow_dispatch_input(&workflow, "deploy");
    assert!(
        deploy_input.contains("type: boolean") && deploy_input.contains("default: false"),
        "Pages deployment must remain an opt-in manual input"
    );
    assert!(
        deploy.contains(
            "if: ${{ github.event_name == 'workflow_dispatch' && inputs.deploy == true }}"
        ) && !deploy
            .split_once("    steps:")
            .expect("deploy job should define steps")
            .0
            .contains("continue-on-error"),
        "Pages deployment must require explicit dispatch and propagate job failure"
    );

    let upload_artifacts = workflow_dispatch_input(&workflow, "upload_artifacts");
    assert!(
        upload_artifacts.contains("type: boolean") && upload_artifacts.contains("default: false"),
        "review artifact uploads must be an opt-in manual input"
    );

    let screenshots = workflow_step(build, "Upload screenshots");
    assert!(screenshots.contains("id: screenshots"));
    assert!(screenshots.contains(
        "if: ${{ always() && github.event_name == 'workflow_dispatch' && inputs.upload_artifacts }}"
    ));
    assert!(screenshots.contains("continue-on-error: true"));

    let site = workflow_step(build, "Upload the site");
    assert!(site.contains("id: site_artifact"));
    assert!(site.contains(
        "if: ${{ github.event_name == 'workflow_dispatch' && (inputs.deploy || inputs.upload_artifacts) }}"
    ));
    assert!(site.contains("continue-on-error: ${{ !inputs.deploy }}"));
    assert!(site.contains("if-no-files-found: error"));

    let upload_report = workflow_step(build, "Report optional artifact upload failures");
    assert!(upload_report.contains(
        "if: ${{ always() && (steps.screenshots.outcome == 'failure' || (github.event_name == 'workflow_dispatch' && inputs.upload_artifacts && !inputs.deploy && steps.site_artifact.outcome == 'failure')) }}"
    ));
    assert!(upload_report.contains("DEPLOY_REQUESTED: ${{ inputs.deploy }}"));
    assert!(upload_report.contains(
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
            !workflow_step(build, name).contains("continue-on-error"),
            "required functional step {name} must fail the build"
        );
    }
    assert!(
        !build
            .split_once("    steps:")
            .expect("build job should define steps")
            .0
            .contains("continue-on-error"),
        "the required build job must not mask failures"
    );

    assert!(deploy.contains("needs: build"));
    assert!(deploy.contains("Enforce public main Pages deployment"));
    assert!(deploy.contains("name: playground-site"));
    assert!(deploy.contains("uses: actions/download-artifact@"));
}

fn workflow_job<'a>(workflow: &'a str, name: &str) -> &'a str {
    let marker = format!("  {name}:\n");
    let start = workflow_line_start(workflow, &marker)
        .unwrap_or_else(|| panic!("Rust workflow should define the {name} job"));
    let body = &workflow[start + marker.len()..];
    body.match_indices("\n  ")
        .find(|(index, _)| body.as_bytes().get(index + 3) != Some(&b' '))
        .map_or(body, |(end, _)| &body[..end])
}

const HOSTED_LINUX_RUNNER: &str = "ubuntu-24.04";
const DENY_ADMISSION: &str = "${{ always() }}";

#[test]
fn all_linux_ci_jobs_use_supported_hosted_runners() {
    let root = workspace_root();
    let rust_workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("Rust workflow should exist");
    let pre_commit_workflow = fs::read_to_string(root.join(".github/workflows/pre-commit.yml"))
        .expect("pre-commit workflow should exist");
    let cargo_deny_workflow = fs::read_to_string(root.join(".github/workflows/cargo-deny.yml"))
        .expect("cargo-deny workflow should exist");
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
                job.contains("runs-on: "),
                "deny aggregate should execute its success assertion"
            );
        }
        assert!(
            job.contains(&format!("runs-on: {HOSTED_LINUX_RUNNER}")),
            "Rust {job_name} must use the GitHub-hosted Linux runner"
        );
    }
    let dependency_policy = workflow_job(&rust_workflow, "dependency-policy");
    assert!(
        dependency_policy.contains("uses: ./.github/workflows/cargo-deny.yml"),
        "dependency-policy must remain the reusable cargo-deny caller"
    );
    assert!(
        !dependency_policy.contains("runs-on: "),
        "reusable dependency-policy caller must not claim a runner"
    );

    let pre_commit_job = workflow_job(&pre_commit_workflow, "pre-commit");
    assert!(
        pre_commit_job.contains(&format!("runs-on: {HOSTED_LINUX_RUNNER}")),
        "pre-commit must use the GitHub-hosted Linux runner"
    );
    let cargo_deny_job = workflow_job(&cargo_deny_workflow, "cargo-deny");
    assert!(
        cargo_deny_job.contains(&format!("runs-on: {HOSTED_LINUX_RUNNER}")),
        "reusable cargo-deny must use the GitHub-hosted Linux runner"
    );

    let aggregate = workflow_job(&rust_workflow, "deny");
    assert!(
        aggregate.contains(&format!("if: {DENY_ADMISSION}"))
            && aggregate.contains("timeout-minutes: 5"),
        "deny aggregate must retain the workflow condition and bounded timeout"
    );
    for job in [
        workflow_job(&rust_workflow, "cargo"),
        dependency_policy,
        aggregate,
        cargo_deny_job,
    ] {
        assert!(
            !job.contains("continue-on-error"),
            "CI matrix, reusable caller, and deny aggregate must not mask failures"
        );
    }
    for workflow in [&rust_workflow, &pre_commit_workflow, &cargo_deny_workflow] {
        assert!(
            workflow.contains("runs-on: ubuntu-24.04"),
            "Linux hosted runner behavior must require hosted runner coverage"
        );
    }
}

#[cfg(unix)]
#[test]
fn deny_aggregate_preserves_required_context_and_rejects_non_success_results() {
    use std::process::Command;

    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("Rust workflow should exist");
    let dependency_policy = workflow_job(&workflow, "dependency-policy");
    let aggregate = workflow_job(&workflow, "deny");

    assert!(
        dependency_policy.contains("uses: ./.github/workflows/cargo-deny.yml")
            && aggregate.contains("name: deny")
            && aggregate.contains("needs: dependency-policy")
            && aggregate.contains(&format!("if: {DENY_ADMISSION}")),
        "deny must remain a public aggregate over the reusable dependency-policy job"
    );
    assert!(
        aggregate.contains("DEPENDENCY_POLICY_RESULT: ${{ needs['dependency-policy'].result }}"),
        "deny aggregate must pass the reusable result through an environment variable"
    );
    let run_command = aggregate
        .lines()
        .find_map(|line| line.trim().strip_prefix("run:").map(str::trim))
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
    let workflow = fs::read_to_string(root.join(".github/workflows/pre-commit.yml"))
        .expect("pre-commit workflow should exist");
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
    let workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("Rust workflow should exist");
    let rustfmt = workflow_job(&workflow, "rustfmt");
    let setup_rust = rustfmt
        .find("uses: ./.github/actions/setup-rust")
        .expect("rustfmt should set up Rust before dependency auditing");
    let install_audit = rustfmt
        .find("uses: taiki-e/install-action@8cca0918f8471c33515202b73f56ab27f2bed283")
        .expect("rustfmt should install cargo-machete through the pinned installer");
    let audit = rustfmt
        .find("run: cargo machete --skip-target-dir . examples/playground examples/playground/compiler examples/ir_service")
        .expect("rustfmt should audit each workspace explicitly");
    let format = rustfmt
        .find("run: cargo fmt --all --check --verbose")
        .expect("rustfmt should retain its format check");

    assert!(
        setup_rust < install_audit && install_audit < audit && audit < format,
        "pinned dependency audit must follow Rust setup and precede formatting and dependent build jobs"
    );
    assert!(
        rustfmt.contains("tool: cargo-machete@0.9.2")
            && rustfmt.matches("cargo machete ").count() == 1
            && !rustfmt.contains("--fix")
            && !rustfmt.contains("--with-metadata")
            && !rustfmt.contains("continue-on-error")
            && workflow.matches("cargo machete ").count() == 1,
        "dependency audit must be pinned, read-only, and run once across the root and three standalone workspaces"
    );
}

#[test]
fn ir_service_ci_checks_ui_syntax_without_claiming_runtime_coverage() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/ir-service.yml"))
        .expect("IR service workflow should exist");
    let portable = workflow_job(&workflow, "portable");
    let setup_node = portable
        .find("uses: actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1")
        .expect("portable lane should set up the pinned Node action");
    let syntax_check = portable
        .find("run: node --check examples/ir_service/site/app.js")
        .expect("portable lane should parse the IR service browser script");
    let backend_test = portable
        .find("run: cargo test --locked --manifest-path examples/ir_service/Cargo.toml --lib --test worker_protocol")
        .expect("portable protocol tests should remain in the CI lane");

    assert!(
        workflow.contains("NODE_VERSION: \"24\"")
            && portable.contains("node-version: ${{ env.NODE_VERSION }}")
            && portable.contains("Check client JavaScript syntax (syntax-only)")
            && setup_node < syntax_check
            && syntax_check < backend_test
            && !portable.contains("continue-on-error")
            && !portable.contains("npm run"),
        "IR service CI should pin Node 24 and limit this UI gate to syntax while preserving protocol tests"
    );
}

#[test]
fn ci_uses_the_fail_closed_compile_sweep_wrapper() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("Rust workflow should exist");
    assert!(
        workflow.contains("scripts/compile-sweep.sh --tier all --require-heavy"),
        "CI must use the same explicit heavy-target contract as local runs"
    );
    assert!(
        !workflow.contains("--test compile_sweep --locked --verbose"),
        "CI must not bypass the wrapper's zero-match guard"
    );
}

#[test]
fn ci_runtime_lanes_preserve_cpython_and_pypy_boundaries() {
    let root = workspace_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/rust.yml"))
        .expect("Rust workflow should exist");
    let pypy_external_ir = workflow_job(&workflow, "pypy-external-ir");

    let cargo = workflow_job(&workflow, "cargo");
    let python_compatibility = workflow_job(&workflow, "python-compatibility");
    assert!(
        !workflow.contains("\n  platform-runtime:")
            && !workflow.contains("\n  native-platforms:")
            && cargo.contains("PYO3_BINDGEN_REQUIRE_GYMNASIUM: \"1\"")
            && cargo.contains("gymnasium==1.3.0")
            && cargo.contains("python-version: ${{ env.PYTHON_VERSION }}")
            && cargo.contains("matrix.toolchain == 'stable'")
            && cargo.contains("cargo test (all features)")
            && python_compatibility.contains("          - \"3.8\"")
            && python_compatibility.contains("          - \"3.14\"")
            && python_compatibility.contains("          - \"3.14t\"")
            && python_compatibility.contains("python-version: ${{ matrix.python }}")
            && python_compatibility.contains("cargo test --workspace --lib --bins --tests --examples --all-features --locked --verbose"),
        "Cargo and Python compatibility matrices must own the Linux CPython 3.10 and CPython/free-threaded runtime lanes"
    );
    for job_name in [
        "windows-msrv-cross-check",
        "windows-msvc-cross-check",
        "apple-cross-check",
    ] {
        let cross_check = workflow_job(&workflow, job_name);
        assert!(
            cross_check.contains(&format!("runs-on: {HOSTED_LINUX_RUNNER}"))
                && cross_check.contains("PYO3_CROSS: \"1\"")
                && cross_check.contains("cargo check ")
                && !cross_check.contains("cargo test ")
                && !cross_check.contains("continue-on-error"),
            "{job_name} should retain required compile-only target coverage, not claim native execution"
        );
    }
    assert!(
        pypy_external_ir.contains("python-version: \"pypy3.11\"")
            && pypy_external_ir.contains("crates/pyo3_bindgen_cli/tests/fixtures/minimal_ir.json")
            && pypy_external_ir.contains("cargo run --locked -p pyo3_bindgen_cli --"),
        "PyPy coverage should remain the scoped Python-free external-IR lane"
    );
    assert!(
        !pypy_external_ir.contains("cargo test --workspace"),
        "the PyPy external-IR lane must not run embedded/full workspace tests"
    );
}

#[cfg(unix)]
mod unix {
    use super::owned_temp::TempDir;
    use super::workspace_root;
    use std::env;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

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

/// Every `--exclude <package>` in CI and release scripts must name a real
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
/// blocks gated behind `internal-test-hooks`. Platform-gated source blocks remain in the inventory.
fn non_test_hidden_exports(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = source;
    while let Some(offset) = rest.find("#[doc(hidden)]") {
        let preceding = &rest[..offset];
        let block_is_test_gated = preceding
            .lines()
            .rev()
            .take_while(|line| line.trim_start().starts_with("#[") || line.trim().is_empty())
            .any(|line| line.contains("internal-test-hooks"));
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
/// must never appear here: they are reachable only behind `internal-test-hooks`, which no
/// published consumer enables.
#[test]
fn hidden_public_surface_is_pinned_and_excludes_test_hooks() {
    const ENGINE_EXPECTED: [&str; 45] = [
        "ArtifactLockSet",
        "ArtifactPath",
        "ArtifactPathKind",
        "ArtifactPaths",
        "CurrentArtifactIdentity",
        "DeliveryDurability",
        "DeliveryKind",
        "DeliveryReceipt",
        "DeliveryState",
        "ExitClass",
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
        "artifact_identity_key",
        "artifact_identity_path",
        "artifact_lock_keys",
        "artifact_lock_path",
        "artifact_revalidation_identity_matches",
        "conservative_casefold_identity_key",
        "existing_file_identity",
        "open_artifact_lock",
        "open_ir_artifact_file",
        "publish_report",
        "read_stub_manifest",
        "validate_windows_artifact_component",
        "validate_windows_artifact_path",
        "windows_file_id_identity",
        "windows_legacy_file_identity_is_sound",
        "windows_lexically_normalized_absolute_path",
    ];
    const FACADE_EXPECTED: [&str; 43] = [
        "ArtifactLockSet",
        "ArtifactPath",
        "ArtifactPathKind",
        "ArtifactPaths",
        "CurrentArtifactIdentity",
        "DeliveryDurability",
        "DeliveryKind",
        "DeliveryReceipt",
        "DeliveryState",
        "ExitClass",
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
        "ReportWriteAttempt",
        "RunFailure",
        "RunOutcome",
        "RunState",
        "StubManifestError",
        "StubManifestFacts",
        "artifact_identity_key",
        "artifact_identity_path",
        "artifact_lock_keys",
        "artifact_lock_path",
        "artifact_revalidation_identity_matches",
        "conservative_casefold_identity_key",
        "existing_file_identity",
        "open_artifact_lock",
        "open_ir_artifact_file",
        "publish_report",
        "read_stub_manifest",
        "validate_windows_artifact_component",
        "validate_windows_artifact_path",
        "windows_file_id_identity",
        "windows_legacy_file_identity_is_sound",
        "windows_lexically_normalized_absolute_path",
    ];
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
            "{name} must stay behind the `internal-test-hooks` feature in the engine"
        );
        assert!(
            !facade_hidden.contains(&name.to_owned()),
            "{name} must stay behind the `internal-test-hooks` feature in the facade"
        );
        assert!(
            engine.contains(name) && facade.contains(name),
            "{name} should still be re-exported behind the feature"
        );
    }

    // The facade omits exactly the engine-only publication target types.
    let facade_only: Vec<_> = facade_hidden
        .iter()
        .filter(|name| !engine_hidden.contains(name))
        .collect();
    assert!(
        facade_only.is_empty(),
        "facade must not widen the hidden surface beyond the engine: {facade_only:?}"
    );
}
