#![allow(clippy::unwrap_used)]
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use std::{env, fs, process, thread, time};

/// Repository-locating variables, as `git rev-parse --local-env-vars` lists them. Git exports
/// `GIT_DIR` and `GIT_INDEX_FILE` to hooks, absolute in a linked worktree, so a `git` child that
/// inherits them acts on the caller's repository instead of the fixture: `git init` then marks
/// the shared repository bare.
const GIT_REPOSITORY_ENVIRONMENT: [&str; 16] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

fn without_git_repository_environment(command: &mut Command) -> &mut Command {
    for variable in GIT_REPOSITORY_ENVIRONMENT {
        command.env_remove(variable);
    }
    command
}

struct DocumentationFixture(PathBuf);

impl DocumentationFixture {
    fn empty() -> Self {
        // The clock alone does not separate fixtures that parallel tests create at once.
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            env::temp_dir().join(format!("pyo3_bindgen_docs_{}_{nonce}_{id}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn new() -> Self {
        let fixture = Self::empty();
        let init = without_git_repository_environment(&mut Command::new("git"))
            .args(["init", "--quiet"])
            .current_dir(&fixture.0)
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "git init should create the documentation fixture: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        fs::create_dir(fixture.0.join("scripts")).unwrap();
        fs::create_dir_all(fixture.0.join("docs/nested")).unwrap();
        fs::copy(
            workspace_root().join("scripts/check-docs.sh"),
            fixture.0.join("scripts/check-docs.sh"),
        )
        .unwrap();
        fixture.write(
            "Cargo.toml",
            "[workspace.package]\nversion = \"0.6.0\"\nrepository = \"https://github.com/AndrejOrsula/pyo3_bindgen\"\n",
        );
        fixture.write("README.md", "# Overview\n");
        fixture.write("docs/nested/contract.md", "# Contract\n");
        fixture.write(
            "docs/README.md",
            "[Overview](../README.md)\n[Contract](nested/contract.md)\n",
        );
        fixture
    }

    fn write(&self, path: &str, contents: &str) {
        fs::write(self.0.join(path), contents).unwrap();
    }

    fn check(&self) -> Output {
        without_git_repository_environment(&mut Command::new("bash"))
            .arg(self.0.join("scripts/check-docs.sh"))
            .current_dir(&self.0)
            .env("PYTHON_BIN", "python3")
            .output()
            .unwrap()
    }
}

fn assert_readme_link_fails_with(
    fixture: &DocumentationFixture,
    markdown: &str,
    expected_diagnostic: &str,
    case: &str,
) {
    fixture.write("README.md", markdown);
    let output = fixture.check();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "{case} should fail documentation validation\nstdout:\n{}\nstderr:\n{stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains(expected_diagnostic),
        "{case} should report {expected_diagnostic:?}\nstderr:\n{stderr}"
    );
}

impl Drop for DocumentationFixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("CLI crate is nested below the workspace root")
        .to_path_buf()
}

#[test]
fn active_document_index_and_local_links_are_complete() {
    let root = workspace_root();
    let output = without_git_repository_environment(&mut Command::new("bash"))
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

#[test]
fn documentation_contract_covers_nested_new_files_and_root_links() {
    let fixture = DocumentationFixture::new();
    let initial = fixture.check();
    assert!(
        initial.status.success(),
        "complete documentation fixture should pass\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&initial.stdout),
        String::from_utf8_lossy(&initial.stderr)
    );

    fixture.write("docs/nested/unfinished.md", "# Unfinished work\n");
    let orphan = fixture.check();
    assert!(
        !orphan.status.success(),
        "an unindexed nested Markdown file should fail documentation validation\nstderr:\n{}",
        String::from_utf8_lossy(&orphan.stderr)
    );
    assert!(
        String::from_utf8_lossy(&orphan.stderr).contains("docs/nested/unfinished.md"),
        "documentation error should identify the nested file\nstderr:\n{}",
        String::from_utf8_lossy(&orphan.stderr)
    );
    fs::remove_file(fixture.0.join("docs/nested/unfinished.md")).unwrap();

    fixture.write("README.md", "[Missing](deleted-guide.md)\n");
    let broken = fixture.check();
    assert!(
        !broken.status.success(),
        "a missing local Markdown target should fail documentation validation\nstderr:\n{}",
        String::from_utf8_lossy(&broken.stderr)
    );
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("missing local Markdown target"),
        "documentation error should identify the missing target\nstderr:\n{}",
        String::from_utf8_lossy(&broken.stderr)
    );

    fixture.write("README.md", "[Outside](../outside.md)\n");
    let escaped = fixture.check();
    assert!(
        !escaped.status.success(),
        "a local Markdown target outside the repository should fail validation\nstderr:\n{}",
        String::from_utf8_lossy(&escaped.stderr)
    );
    assert!(
        String::from_utf8_lossy(&escaped.stderr).contains("local link escapes repository"),
        "documentation error should report a repository escape\nstderr:\n{}",
        String::from_utf8_lossy(&escaped.stderr)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = fixture.0.with_extension("md");
        fs::write(&outside, "# Outside\n").unwrap();
        let link = fixture.0.join("external-link");
        symlink(&outside, &link).unwrap();
        fixture.write("README.md", "[Outside](external-link)\n");
        let symlink_escaped = fixture.check();
        fs::remove_file(link).unwrap();
        fs::remove_file(outside).unwrap();
        assert!(
            !symlink_escaped.status.success(),
            "a README symlink target outside the repository should fail validation\nstderr:\n{}",
            String::from_utf8_lossy(&symlink_escaped.stderr)
        );
        assert!(
            String::from_utf8_lossy(&symlink_escaped.stderr)
                .contains("local link escapes repository"),
            "documentation error should report a symlink escape\nstderr:\n{}",
            String::from_utf8_lossy(&symlink_escaped.stderr)
        );
    }
}

#[test]
fn readme_links_resolve_in_the_checkout_and_versioned_urls_keep_release_tag() {
    let fixture = DocumentationFixture::new();
    fixture.write(
        "README.md",
        "[Contract](docs/nested/contract.md#contract)\n",
    );
    let relative = fixture.check();
    assert!(
        relative.status.success(),
        "a relative README link to a same-checkout file and heading should pass\nstderr:\n{}",
        String::from_utf8_lossy(&relative.stderr)
    );

    fixture.write(
        "README.md",
        "[Contract](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/nested/contract.md#contract)\n",
    );
    let valid = fixture.check();
    assert!(
        valid.status.success(),
        "a tagged source link to an existing file and heading should pass\nstderr:\n{}",
        String::from_utf8_lossy(&valid.stderr)
    );

    fixture.write(
        "docs/nested/contract.md",
        "# Contract\n\n### Option 1: Build script\n",
    );
    fixture.write(
        "README.md",
        "[Build script](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/nested/contract.md#option-1-build-script)\n",
    );
    let section = fixture.check();
    assert!(
        section.status.success(),
        "a tagged source link to a numbered legacy heading anchor should pass\nstderr:\n{}",
        String::from_utf8_lossy(&section.stderr)
    );

    let invalid_links = [
        (
            "wrong release ref",
            "[Contract](https://github.com/AndrejOrsula/pyo3_bindgen/blob/main/docs/nested/contract.md#contract)\n",
            "workspace source link uses ref 'main'; expected v0.6.0",
        ),
        (
            "missing tagged path",
            "[Missing](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/missing.md)\n",
            "missing tagged workspace source path",
        ),
        (
            "blob URL to a directory",
            "[Directory](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/nested)\n",
            "workspace source link has the wrong path type",
        ),
        (
            "tree URL to a file",
            "[File](https://github.com/AndrejOrsula/pyo3_bindgen/tree/v0.6.0/docs/nested/contract.md)\n",
            "workspace source link has the wrong path type",
        ),
        (
            "missing heading anchor",
            "[Contract](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/nested/contract.md#missing)\n",
            "missing Markdown heading anchor",
        ),
        (
            "incomplete blob URL",
            "[Malformed](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0)\n",
            "incomplete workspace source URL",
        ),
    ];
    for (case, markdown, diagnostic) in invalid_links {
        assert_readme_link_fails_with(&fixture, markdown, diagnostic, case);
    }
}

#[test]
fn repository_root_links_resolve_from_nested_markdown() {
    let fixture = DocumentationFixture::new();
    fixture.write(
        "docs/nested/contract.md",
        "# Contract\n\n[Relative](contract.md#contract)\n[Repository root](/docs/nested/contract.md#contract)\n",
    );
    let valid = fixture.check();
    assert!(
        valid.status.success(),
        "relative and repository-root links from nested Markdown should resolve\nstderr:\n{}",
        String::from_utf8_lossy(&valid.stderr)
    );

    fixture.write(
        "docs/nested/contract.md",
        "[Missing heading](/docs/nested/contract.md#missing)\n",
    );
    let missing_heading = fixture.check();
    assert!(
        !missing_heading.status.success()
            && String::from_utf8_lossy(&missing_heading.stderr)
                .contains("missing Markdown heading anchor"),
        "repository-root links should validate heading anchors\nstderr:\n{}",
        String::from_utf8_lossy(&missing_heading.stderr)
    );

    fixture.write("docs/nested/contract.md", "[Escaped](%2F%2Foutside.md)\n");
    let authority = fixture.check();
    assert!(
        !authority.status.success()
            && String::from_utf8_lossy(&authority.stderr)
                .contains("repository-root link must not use a network-path authority"),
        "decoded multiple leading slashes should be rejected\nstderr:\n{}",
        String::from_utf8_lossy(&authority.stderr)
    );
}

#[test]
fn explicit_html_anchors_work_but_code_examples_do_not_define_anchors_or_links() {
    let fixture = DocumentationFixture::new();
    let usage_url = "https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md";
    fixture.write(
        "docs/USAGE.md",
        "<a id=\"run-a-bundled-rust-consumer\"></a>\n\n# Contract\n\nInline <a id=\"inline-bookmark\"></a> text.\n",
    );
    fixture.write(
        "docs/README.md",
        "[Overview](../README.md)\n[Contract](nested/contract.md)\n[Usage](USAGE.md)\n",
    );
    fixture.write(
        "README.md",
        &format!(
            "<a id=\"-option-3-cli-tool\"></a>[CLI](#-option-3-cli-tool)\n\n[Standalone]({usage_url}#run-a-bundled-rust-consumer)\n[Inline]({usage_url}#inline-bookmark)\n[Rendered inline]({usage_url}#user-content-inline-bookmark)\n"
        ),
    );
    let anchors = fixture.check();
    assert!(
        anchors.status.success(),
        "standalone, inline, and README-local HTML anchors should pass\nstderr:\n{}",
        String::from_utf8_lossy(&anchors.stderr)
    );

    fixture.write(
        "docs/USAGE.md",
        "# Duplicate heading\n\n# Duplicate heading\n",
    );
    fixture.write(
        "README.md",
        "[Second](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/USAGE.md#duplicate-heading-1)\n",
    );
    let duplicate = fixture.check();
    assert!(
        duplicate.status.success(),
        "generated duplicate heading slugs should keep their numbered suffix\nstderr:\n{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );

    let source_url =
        "https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.6.0/docs/nested/contract.md";
    fixture.write(
        "docs/nested/contract.md",
        "# Contract\n\n```html\n<a id=\"example-bookmark\"></a>\n# Example heading\n[Broken](missing.md)\n```\n\n`<a id=\"inline-code-bookmark\"></a>`\n\\<a id=\"escaped-bookmark\"></a>\n<!-- <a id=\"comment-bookmark\"></a> -->\n<a data-id=\"data-bookmark\"></a>\n`[Inline broken](missing-inline.md)`\n",
    );
    fixture.write("README.md", &format!("[Contract]({source_url}#contract)\n"));
    let valid = fixture.check();
    assert!(
        valid.status.success(),
        "links and anchors inside Markdown examples should be ignored\nstderr:\n{}",
        String::from_utf8_lossy(&valid.stderr)
    );

    let missing_fragments = [
        "example-bookmark",
        "example-heading",
        "inline-code-bookmark",
        "escaped-bookmark",
        "comment-bookmark",
        "data-bookmark",
    ];
    fixture.write(
        "README.md",
        &missing_fragments
            .iter()
            .map(|fragment| format!("[{fragment}]({source_url}#{fragment})"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let missing = fixture.check();
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing.status.success(),
        "bookmarks defined only by code, escaped, commented, or data-id markup should fail\nstderr:\n{stderr}"
    );
    for fragment in missing_fragments {
        assert!(
            stderr.lines().any(|line| {
                line.contains("missing Markdown heading anchor")
                    && line.contains(&format!("#{fragment}"))
            }),
            "expected missing-anchor diagnostic for #{fragment}\nstderr:\n{stderr}"
        );
    }
    assert!(
        !stderr.contains("missing local Markdown target"),
        "Markdown example links should not be checked\nstderr:\n{stderr}"
    );
}

#[test]
fn inline_code_spans_do_not_hide_links_across_blank_paragraphs() {
    let fixture = DocumentationFixture::new();
    fixture.write(
        "docs/nested/contract.md",
        "Literal tick: `\n\n[Broken](missing.md)\n\nThis paragraph ends with a literal backtick: `\n",
    );
    let output = fixture.check();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains("missing local Markdown target: missing.md"),
        "a real link after a blank paragraph must remain visible to the checker\nstderr:\n{stderr}"
    );
}

#[test]
fn historical_repository_links_in_nested_documents_remain_external() {
    let fixture = DocumentationFixture::new();
    fixture.write(
        "docs/nested/contract.md",
        "# Contract\n[Historical](https://github.com/AndrejOrsula/pyo3_bindgen/blob/v0.5.0/docs/old.md)\n",
    );
    let output = fixture.check();
    assert!(
        output.status.success(),
        "historical repository links outside the shared README should remain external\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn local_symlinks_outside_repository_still_fail() {
    use std::os::unix::fs as unix_fs;

    let fixture = DocumentationFixture::new();
    let outside = DocumentationFixture::empty();
    let outside_file = outside.0.join("outside.txt");
    fs::write(&outside_file, "outside\n").unwrap();
    unix_fs::symlink(&outside_file, fixture.0.join("escape.txt")).unwrap();
    fixture.write("README.md", "[Escape](escape.txt)\n");
    let output = fixture.check();
    assert!(
        !output.status.success(),
        "a symlink escaping the repository should fail"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("local link escapes repository"),
        "the checker should report a repository escape\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn fixture_ignores_the_callers_git_repository_environment() {
    // A linked worktree's hooks receive GIT_DIR=<repository>/.git/worktrees/<name>. With no work
    // tree set, `git init` treats a GIT_DIR not named `.git` as bare, so a separate Git directory
    // stands in for that path.
    let sentinel = DocumentationFixture::empty();
    let git_dir = sentinel.0.join("repository");
    let init = without_git_repository_environment(&mut Command::new("git"))
        .args(["init", "--quiet", "--separate-git-dir"])
        .arg(&git_dir)
        .arg(sentinel.0.join("work"))
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "git should create the separate repository fixture: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let config = fs::read(git_dir.join("config")).unwrap();

    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "documentation_contract_covers_nested_new_files_and_root_links",
        ])
        .env("GIT_DIR", &git_dir)
        .env("GIT_INDEX_FILE", git_dir.join("index"))
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "fixture test failed under an inherited Git repository\nstdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        fs::read(git_dir.join("config")).unwrap(),
        config,
        "the fixture test should leave the caller's Git config unchanged"
    );
}

#[test]
fn concurrent_fixtures_get_distinct_directories() {
    // Tests run on parallel threads of one process, so fixtures created at the same instant
    // must still get distinct directories (`create_dir` failed with `EEXIST`).
    const THREADS: usize = 64;
    let start = Barrier::new(THREADS);
    thread::scope(|scope| {
        // Every thread must start before the first join, or the barrier never opens.
        let mut creators = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            creators.push(scope.spawn(|| {
                start.wait();
                DocumentationFixture::empty()
            }));
        }
        let fixtures: Vec<_> = creators
            .into_iter()
            .map(|creator| creator.join().expect("fixture creation should not fail"))
            .collect();
        assert!(fixtures.iter().all(|fixture| fixture.0.is_dir()));
    });
}
