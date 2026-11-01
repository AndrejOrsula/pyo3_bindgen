#![allow(clippy::unwrap_used)]
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_docs_{}_{nonce}_{id}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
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
        std::fs::create_dir(fixture.0.join("scripts")).unwrap();
        std::fs::create_dir_all(fixture.0.join("docs/nested")).unwrap();
        std::fs::copy(
            workspace_root().join("scripts/check-docs.sh"),
            fixture.0.join("scripts/check-docs.sh"),
        )
        .unwrap();
        fixture.write("public-fixture.md", "# Plan\n");
        fixture.write("public-fixture.md", "# Fixture guide\n");
        fixture.write("README.md", "# Overview\n");
        fixture.write("docs/nested/contract.md", "# Contract\n");
        fixture.write(
            "docs/README.md",
            "[Plan](../public-fixture.md)\n[Guide](../public-fixture.md)\n[Overview](../README.md)\n[Contract](nested/contract.md)\n",
        );
        fixture
    }

    fn write(&self, path: &str, contents: &str) {
        std::fs::write(self.0.join(path), contents).unwrap();
    }

    fn check(&self) -> std::process::Output {
        without_git_repository_environment(&mut Command::new("bash"))
            .arg(self.0.join("scripts/check-docs.sh"))
            .current_dir(&self.0)
            .env("PYTHON_BIN", "python3")
            .output()
            .unwrap()
    }
}

impl Drop for DocumentationFixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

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
    std::fs::remove_file(fixture.0.join("docs/nested/unfinished.md")).unwrap();

    fixture.write("README.md", "[Missing](deleted-public-fixture.md)\n");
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
    let config = std::fs::read(git_dir.join("config")).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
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
        std::fs::read(git_dir.join("config")).unwrap(),
        config,
        "the fixture test should leave the caller's Git config unchanged"
    );
}

#[test]
fn concurrent_fixtures_get_distinct_directories() {
    // Tests run on parallel threads of one process, so fixtures created at the same instant
    // must still get distinct directories (`create_dir` failed with `EEXIST`).
    const THREADS: usize = 64;
    let start = std::sync::Barrier::new(THREADS);
    std::thread::scope(|scope| {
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
