use std::fs;
use std::path::{Path, PathBuf};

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
        installer.contains(&format!("pre-commit=={version}")),
        "hook installer should bootstrap the CI pre-commit version"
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

#[cfg(unix)]
mod unix {
    use super::workspace_root;
    use std::env;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct TempDir(PathBuf);

    impl TempDir {
        fn create() -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after the Unix epoch")
                .as_nanos();
            let path = env::temp_dir().join(format!(
                "pyo3_bindgen_tooling_{}_{}",
                std::process::id(),
                unique
            ));
            fs::create_dir_all(&path).expect("temporary tooling directory should be created");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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
        let temp = TempDir::create();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).expect("test bin directory should be created");
        let log = temp.path().join("pre-commit.log");

        executable(&bin.join("readlink"), "#!/bin/sh\nexit 97\n");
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
    fn compile_sweep_rejects_unknown_and_zero_match_tiers() {
        let temp = TempDir::create();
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
            .arg(script)
            .args(["--tier", "heavy"])
            .env("CARGO_BIN", fake_cargo)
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
}
