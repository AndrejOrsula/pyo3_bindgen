use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const PACKAGES: &[&str] = &[
    "pyo3_bindgen",
    "pyo3_bindgen_cli",
    "pyo3_bindgen_engine",
    "pyo3_bindgen_macros",
];

const INTERFACE_PACKAGES: &[&str] = &[
    "pyo3_bindgen_engine",
    "pyo3_bindgen",
    "pyo3_bindgen_macros",
    "pyo3_bindgen_cli",
];
const FACADE_PACKAGE_PATCHES: &[&str] = &["pyo3_bindgen_engine", "pyo3_bindgen_macros"];
const MACRO_PACKAGE_PATCHES: &[&str] = &["pyo3_bindgen_engine"];
const CLI_PACKAGE_PATCHES: &[&str] =
    &["pyo3_bindgen", "pyo3_bindgen_engine", "pyo3_bindgen_macros"];
// These bounds exist to catch a hung child, not to assert build performance. Each nested `cargo`
// call compiles PyO3 and the packaged crate from scratch, so a busy machine or a fresh toolchain
// can legitimately take several minutes: a tight bound turns that into a spurious failure, which
// is exactly what a 180-second version did three times on a loaded machine while passing when
// run alone. Keep them generous enough that only a real hang trips them.
const CARGO_TIMEOUT: Duration = Duration::from_secs(900);
const CONSUMER_TIMEOUT: Duration = Duration::from_secs(900);
const CLI_PROCESS_TIMEOUT: Duration = Duration::from_secs(120);
const CLI_LONG_FLAGS: &[&str] = &[
    "--blocklist-name",
    "--check",
    "--deny-warnings",
    "--enum-class-fallback",
    "--enum-string-backed",
    "--help",
    "--include-private",
    "--ir",
    "--lenient-ir",
    "--max-ir-bytes",
    "--module-name",
    "--no-deduplicate-inherited-members",
    "--no-inherent-forwarders",
    "--no-traverse-submodules",
    "--output",
    "--output-dir",
    "--report",
    "--strict-completeness",
    "--version",
    "--warning-budget",
];
// Keep these fixtures inside the CLI package: this integration test is shipped in the CLI
// archive and must not reach back into a sibling source package when that archive is unpacked.
const MACRO_PASS_SOURCE: &str = r#"
use pyo3_bindgen::import_python;

import_python!("math");

pub fn python_pi(py: ::pyo3::Python<'_>) -> ::pyo3::PyResult<f64> {
    math::pi(py)
}
"#;
const MACRO_COMPILE_FAIL_SOURCE: &str = r#"
use pyo3_bindgen::import_python;

import_python!(42);
"#;

struct PackagedArchive {
    name: &'static str,
    root: PathBuf,
}

fn workspace_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|directory| {
            std::fs::read_to_string(directory.join("Cargo.toml"))
                .is_ok_and(|manifest| manifest.contains("[workspace]"))
        })
        .map(Path::to_path_buf)
}

fn source_workspace() -> Option<(PathBuf, String)> {
    let root = workspace_root()?;
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
    manifest.contains("[workspace]").then_some((root, manifest))
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(name: &str) -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "pyo3_bindgen_{name}_{}_{}",
            std::process::id(),
            unique
        ));
        std::fs::create_dir_all(&path).expect("temporary package directory should be created");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_bounded(command: &mut Command, timeout: Duration) -> io::Result<Output> {
    let program = command.get_program().to_string_lossy().into_owned();
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .expect("bounded child should have a piped stdout");
    let stderr = child
        .stderr
        .take()
        .expect("bounded child should have a piped stderr");
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stdout = stdout;
        let result = stdout.read_to_end(&mut bytes);
        (bytes, result)
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut stderr = stderr;
        let result = stderr.read_to_end(&mut bytes);
        (bytes, result)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{program} {:?} exceeded {timeout:?}", args),
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(error);
            }
        }
    };
    let (stdout, stdout_result) = stdout_reader
        .join()
        .map_err(|_| io::Error::other("bounded stdout reader panicked"))?;
    stdout_result?;
    let (stderr, stderr_result) = stderr_reader
        .join()
        .map_err(|_| io::Error::other("bounded stderr reader panicked"))?;
    stderr_result?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn assert_command_succeeds(name: &str, output: std::process::Output) {
    assert!(
        output.status.success(),
        "{name} failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn diagnostics(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn run_or_panic(name: &str, command: &mut Command, timeout: Duration) -> Output {
    run_bounded(command, timeout)
        .unwrap_or_else(|error| panic!("{name} should run within {timeout:?}: {error}"))
}

fn package_and_extract(
    root: &Path,
    version: &str,
    temp: &TempDir,
    name: &'static str,
) -> PackagedArchive {
    let package_target = temp.0.join(format!("{name}-package-target"));
    let mut package = Command::new(env!("CARGO"));
    package
        .args([
            "package",
            "--offline",
            "--locked",
            "--allow-dirty",
            "--no-verify",
            "-p",
            name,
            "--target-dir",
        ])
        .arg(&package_target)
        .current_dir(root);
    for &dependency in package_patch_names(name) {
        let dependency_path = root.join("crates").join(dependency);
        // Release versions may not exist in the local index yet. Cargo still normalizes the
        // archived manifest to registry dependencies; this patch only lets the source workspace
        // prepare that archive without publishing sibling packages first.
        append_patch_config(&mut package, dependency, &dependency_path);
    }
    let package = run_or_panic("cargo package", &mut package, CARGO_TIMEOUT);
    assert_command_succeeds(&format!("cargo package for {name}"), package);

    let archive = package_target
        .join("package")
        .join(format!("{name}-{version}.crate"));
    assert!(
        archive.is_file(),
        "cargo package should create {}",
        archive.display()
    );
    let extracted_root = temp.0.join("archives");
    std::fs::create_dir_all(&extracted_root)
        .expect("archive extraction directory should be created");
    let mut extract = Command::new("tar");
    extract
        .args(["-xzf"])
        .arg(&archive)
        .arg("-C")
        .arg(&extracted_root);
    let extract = run_bounded(&mut extract, CARGO_TIMEOUT)
        .unwrap_or_else(|error| panic!("tar should extract packaged {name}: {error}"));
    assert_command_succeeds(&format!("extract packaged {name}"), extract);

    let extracted_package = extracted_root.join(format!("{name}-{version}"));
    assert!(
        extracted_package.join("Cargo.toml").is_file(),
        "extracted {name} archive should contain Cargo.toml"
    );
    PackagedArchive {
        name,
        root: extracted_package,
    }
}

fn package_patch_names(name: &str) -> &'static [&'static str] {
    match name {
        "pyo3_bindgen_engine" => &[],
        "pyo3_bindgen" => FACADE_PACKAGE_PATCHES,
        "pyo3_bindgen_macros" => MACRO_PACKAGE_PATCHES,
        "pyo3_bindgen_cli" => CLI_PACKAGE_PATCHES,
        other => panic!("unsupported package archive {other}"),
    }
}

fn package_interfaces(root: &Path, manifest: &str, temp: &TempDir) -> Vec<PackagedArchive> {
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let archives = INTERFACE_PACKAGES
        .iter()
        .map(|&name| package_and_extract(root, version, temp, name))
        .collect::<Vec<_>>();
    assert_eq!(
        archives.len(),
        INTERFACE_PACKAGES.len(),
        "every public package interface must be extracted"
    );
    archives
}

fn cargo_patch_section(archives: &[PackagedArchive]) -> String {
    let mut section = String::from("[patch.crates-io]\n");
    for archive in archives {
        section.push_str(&format!(
            "{} = {{ path = {:?} }}\n",
            archive.name,
            archive.root.to_string_lossy().to_string()
        ));
    }
    section
}

fn append_patch_config(command: &mut Command, name: &str, path: &Path) {
    command.arg("--config").arg(format!(
        "patch.crates-io.{name}.path={:?}",
        path.to_string_lossy().to_string()
    ));
}

fn feature_list(features: &[&str]) -> String {
    features
        .iter()
        .map(|feature| format!("\"{feature}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn dependency_spec(archive: &PackagedArchive, features: &[&str]) -> String {
    format!(
        "{} = {{ path = {:?}, features = [{}] }}",
        archive.name,
        archive.root.to_string_lossy().to_string(),
        feature_list(features)
    )
}

fn write_consumer(
    temp: &TempDir,
    name: &str,
    dependency: &PackagedArchive,
    dependency_features: &[&str],
    extra_dependencies: &str,
    source: &str,
    archives: &[PackagedArchive],
) {
    std::fs::create_dir_all(temp.0.join("src")).expect("consumer source directory writable");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n[workspace]\n\n[dependencies]\n{}\n{}\n{}",
        dependency_spec(dependency, dependency_features),
        extra_dependencies,
        cargo_patch_section(archives),
    );
    std::fs::write(temp.0.join("Cargo.toml"), manifest)
        .expect("isolated consumer manifest should be writable");
    std::fs::write(temp.0.join("src/lib.rs"), source)
        .expect("isolated consumer source should be writable");
}

fn cargo_consumer_check(name: &str, temp: &TempDir) -> Output {
    let target = temp.0.join("target");
    let mut lockfile = Command::new(env!("CARGO"));
    lockfile
        .args(["generate-lockfile", "--offline"])
        .current_dir(&temp.0)
        .env("CARGO_TARGET_DIR", &target);
    let lockfile = run_or_panic("cargo generate-lockfile", &mut lockfile, CONSUMER_TIMEOUT);
    assert_command_succeeds(&format!("{name} consumer lockfile"), lockfile);

    let mut check = Command::new(env!("CARGO"));
    check
        .args([
            "check",
            "--offline",
            "--locked",
            "--all-features",
            "--quiet",
        ])
        .current_dir(&temp.0)
        .env("CARGO_TARGET_DIR", target);
    run_or_panic("cargo check", &mut check, CONSUMER_TIMEOUT)
}

fn assert_library_consumer(archives: &[PackagedArchive], package: &str, source: &str) {
    let archive = archives
        .iter()
        .find(|archive| archive.name == package)
        .unwrap_or_else(|| panic!("packaged {package} archive must be available"));
    let consumer = TempDir::create(&format!("{package}_consumer"));
    let extra_dependencies = if matches!(package, "pyo3_bindgen" | "pyo3_bindgen_macros") {
        "pyo3 = { version = \"=0.29.0\", default-features = false, features = [\"py-clone\", \"num-complex\"] }\n"
    } else {
        ""
    };
    let features = match package {
        "pyo3_bindgen_engine" => ["numpy", "num-complex"].as_slice(),
        "pyo3_bindgen" => ["macros", "numpy", "num-complex"].as_slice(),
        "pyo3_bindgen_macros" => ["numpy", "num-complex"].as_slice(),
        other => panic!("unsupported library consumer {other}"),
    };
    write_consumer(
        &consumer,
        &format!("{package}_archive_consumer"),
        archive,
        features,
        extra_dependencies,
        source,
        archives,
    );
    let output = cargo_consumer_check(&format!("packaged {package} consumer"), &consumer);
    assert_command_succeeds(&format!("packaged {package} isolated consumer"), output);
}

fn engine_consumer_source() -> &'static str {
    r#"
use pyo3_bindgen_engine::{Codegen, Config, SchemaIr};

pub fn public_probe() {
    let _ = Codegen::default();
    let _ = Config::default();
    let _ = SchemaIr { modules: Vec::new() };
}
"#
}

fn facade_consumer_source() -> &'static str {
    r#"
use pyo3_bindgen::{import_python, Codegen, Config, SchemaIr};

import_python!("math");

pub fn public_probe(py: ::pyo3::Python<'_>) -> ::pyo3::PyResult<f64> {
    let _ = Codegen::default();
    let _ = Config::default();
    let _ = SchemaIr { modules: Vec::new() };
    math::pi(py)
}
"#
}

fn macro_consumer_source(fixture: &str) -> String {
    fixture.replace(
        "use pyo3_bindgen::import_python;",
        "use pyo3_bindgen_macros::import_python;",
    )
}

fn assert_packaged_macro_contract(archives: &[PackagedArchive]) {
    let macro_archive = archives
        .iter()
        .find(|archive| archive.name == "pyo3_bindgen_macros")
        .expect("packaged macro archive must be available");
    let extra_dependencies =
        "pyo3 = { version = \"=0.29.0\", default-features = false, features = [\"py-clone\", \"num-complex\"] }\n";
    let pass = TempDir::create("packaged_macro_pass");
    write_consumer(
        &pass,
        "packaged_macro_pass_consumer",
        macro_archive,
        &["numpy", "num-complex"],
        extra_dependencies,
        &macro_consumer_source(MACRO_PASS_SOURCE),
        archives,
    );
    let pass_output = cargo_consumer_check("packaged macro pass consumer", &pass);
    assert_command_succeeds("packaged macro pass consumer", pass_output);

    let compile_fail = TempDir::create("packaged_macro_compile_fail");
    write_consumer(
        &compile_fail,
        "packaged_macro_compile_fail_consumer",
        macro_archive,
        &["numpy", "num-complex"],
        extra_dependencies,
        &macro_consumer_source(MACRO_COMPILE_FAIL_SOURCE),
        archives,
    );
    let fail_output = cargo_consumer_check("packaged macro compile-fail consumer", &compile_fail);
    assert!(
        !fail_output.status.success(),
        "packaged macro compile-fail consumer should fail\n{}",
        diagnostics(&fail_output)
    );
    assert!(
        diagnostics(&fail_output).contains("expected string literal"),
        "packaged macro compile-fail diagnostic changed:\n{}",
        diagnostics(&fail_output)
    );
}

fn cli_executable_name() -> &'static str {
    if cfg!(windows) {
        "pyo3_bindgen.exe"
    } else {
        "pyo3_bindgen"
    }
}

fn assert_packaged_cli_contract(root: &TempDir, archives: &[PackagedArchive]) {
    let cli_archive = archives
        .iter()
        .find(|archive| archive.name == "pyo3_bindgen_cli")
        .expect("packaged CLI archive must be available");

    let build_target = root.0.join("packaged-cli-target");
    let manifest = cli_archive.root.join("Cargo.toml");
    let mut lockfile = Command::new(env!("CARGO"));
    lockfile
        .args(["generate-lockfile", "--offline", "--manifest-path"])
        .arg(&manifest)
        .current_dir(&root.0)
        .env("CARGO_TARGET_DIR", &build_target);
    for archive in archives {
        append_patch_config(&mut lockfile, archive.name, &archive.root);
    }
    let lockfile = run_or_panic(
        "packaged CLI lockfile generation",
        &mut lockfile,
        CONSUMER_TIMEOUT,
    );
    assert_command_succeeds("packaged CLI lockfile", lockfile);

    let mut build = Command::new(env!("CARGO"));
    build
        .args([
            "build",
            "--offline",
            "--locked",
            "--all-features",
            "--quiet",
            "--manifest-path",
        ])
        .arg(&manifest)
        .arg("--bin")
        .arg("pyo3_bindgen")
        .current_dir(&root.0)
        .env("CARGO_TARGET_DIR", &build_target);
    for archive in archives {
        append_patch_config(&mut build, archive.name, &archive.root);
    }
    let build = run_or_panic("packaged CLI build", &mut build, CONSUMER_TIMEOUT);
    assert_command_succeeds("packaged CLI build", build);

    let executable = build_target.join("debug").join(cli_executable_name());
    assert!(
        executable.is_file(),
        "packaged CLI build should create {}",
        executable.display()
    );
    let mut help = Command::new(&executable);
    help.arg("--help").current_dir(&root.0);
    let help = run_or_panic("packaged CLI --help", &mut help, CLI_PROCESS_TIMEOUT);
    let help_text = String::from_utf8_lossy(&help.stdout).into_owned();
    assert_command_succeeds("packaged CLI --help", help);
    assert!(help_text.contains("Usage: pyo3_bindgen"));
    let actual_long_flags = help_text
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .flat_map(|line| line.split_whitespace())
        .map(|token| token.trim_end_matches(','))
        .filter(|token| token.starts_with("--"))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        actual_long_flags,
        CLI_LONG_FLAGS.iter().copied().collect(),
        "packaged CLI help must expose the complete public long-flag contract"
    );

    let mut version = Command::new(&executable);
    version.arg("--version").current_dir(&root.0);
    let version = run_or_panic("packaged CLI --version", &mut version, CLI_PROCESS_TIMEOUT);
    let version_text = String::from_utf8_lossy(&version.stdout).into_owned();
    assert_command_succeeds("packaged CLI --version", version);
    assert!(
        version_text.contains(env!("CARGO_PKG_VERSION")),
        "packaged CLI --version should print the package version: {version_text}"
    );

    let ir = root.0.join("minimal_ir.json");
    std::fs::write(&ir, include_str!("fixtures/minimal_ir.json").as_bytes())
        .expect("packaged CLI IR fixture should be writable");
    let output_path = root.0.join("generated.rs");
    let report_path = root.0.join("generation-report.json");
    let mut generate = Command::new(&executable);
    generate
        .args(["--ir"])
        .arg(&ir)
        .args(["--output"])
        .arg(&output_path)
        .args(["--report"])
        .arg(&report_path)
        .current_dir(&root.0);
    let generate = run_or_panic(
        "packaged CLI external-IR generation",
        &mut generate,
        CLI_PROCESS_TIMEOUT,
    );
    assert_command_succeeds("packaged CLI external-IR generation", generate);
    assert!(
        std::fs::metadata(&output_path)
            .expect("packaged CLI should publish generated output")
            .len()
            > 0
    );
    assert!(
        std::fs::metadata(&report_path).is_ok(),
        "packaged CLI should publish a generation report"
    );

    let check_report_path = root.0.join("check-report.json");
    let mut check = Command::new(&executable);
    check
        .args(["--ir"])
        .arg(&ir)
        .args(["--output"])
        .arg(&output_path)
        .arg("--check")
        .args(["--report"])
        .arg(&check_report_path)
        .current_dir(&root.0);
    let check = run_or_panic(
        "packaged CLI external-IR check",
        &mut check,
        CLI_PROCESS_TIMEOUT,
    );
    assert_command_succeeds("packaged CLI external-IR check", check);
}

fn assert_packaged_engine_test(manifest: &Path, target_dir: &Path, name: &str, test_args: &[&str]) {
    let mut command = Command::new(env!("CARGO"));
    command
        .arg("test")
        .arg("--manifest-path")
        .arg(manifest)
        .args(["--all-features", "--locked"])
        .args(test_args)
        .env("CARGO_TARGET_DIR", target_dir);
    let output = run_or_panic(name, &mut command, CARGO_TIMEOUT);
    assert_command_succeeds(name, output);
}

#[test]
fn publishable_archives_contain_canonical_licenses_and_portable_readme() {
    // `cargo package` verifies the CLI from an isolated single-crate workspace.
    // Avoid recursively packaging from that extracted archive; this regression
    // belongs to the source workspace release gate.
    let Some((root, manifest)) = source_workspace() else {
        return;
    };

    let canonical_mit =
        std::fs::read(root.join("LICENSE-MIT")).expect("workspace MIT license should be readable");
    let canonical_apache = std::fs::read(root.join("LICENSE-APACHE"))
        .expect("workspace Apache license should be readable");
    let readme = std::fs::read_to_string(root.join("README.md"))
        .expect("workspace README should be readable");

    for package in PACKAGES {
        let package_dir = root.join("crates").join(package);
        assert_eq!(
            std::fs::read(package_dir.join("LICENSE-MIT"))
                .expect("package MIT license should be readable"),
            canonical_mit,
            "{package} must ship the canonical MIT license"
        );
        assert_eq!(
            std::fs::read(package_dir.join("LICENSE-APACHE"))
                .expect("package Apache license should be readable"),
            canonical_apache,
            "{package} must ship the canonical Apache license"
        );

        let mut command = Command::new(env!("CARGO"));
        command
            .args([
                "package",
                "--list",
                "--locked",
                "--allow-dirty",
                "-p",
                package,
            ])
            .current_dir(&root);
        let output = run_or_panic("cargo package --list", &mut command, CARGO_TIMEOUT);
        assert!(
            output.status.success(),
            "cargo package --list failed for {package}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let files =
            String::from_utf8(output.stdout).expect("cargo package --list output should be UTF-8");
        for required in ["LICENSE-MIT", "LICENSE-APACHE", "README.md"] {
            assert!(
                files.lines().any(|file| file == required),
                "{package} archive is missing {required}:\n{files}"
            );
        }
        if *package == "pyo3_bindgen_engine" {
            for fixture in ["num_complex_consumer", "numpy_consumer"] {
                for template in ["Cargo.toml.fixture", "Cargo.lock.fixture"] {
                    let required = format!("tests/fixtures/{fixture}/{template}");
                    assert!(
                        files.lines().any(|file| file == required.as_str()),
                        "{package} archive is missing {required}:\n{files}"
                    );
                }
            }
        }
    }

    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let release_root = format!("https://github.com/AndrejOrsula/pyo3_bindgen/blob/v{version}/");
    assert!(readme.contains(&format!("{release_root}LICENSE-MIT")));
    assert!(readme.contains(&format!("{release_root}LICENSE-APACHE")));
    assert!(!readme.contains("](LICENSE-MIT)"));
    assert!(!readme.contains("](LICENSE-APACHE)"));
    assert!(!readme.contains("](./crates/pyo3_bindgen_engine/"));
}

#[test]
fn packaged_engine_feature_consumers_are_self_contained() {
    let Some((root, manifest)) = source_workspace() else {
        return;
    };
    let version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .expect("workspace package version should be present");
    let temp = TempDir::create("packaged_engine_test");
    let package_target = temp.0.join("package-target");

    let mut package_command = Command::new(env!("CARGO"));
    package_command
        .args([
            "package",
            "--locked",
            "--allow-dirty",
            "--no-verify",
            "-p",
            "pyo3_bindgen_engine",
            "--target-dir",
        ])
        .arg(&package_target)
        .current_dir(&root);
    let package = run_or_panic(
        "cargo package for extracted engine test",
        &mut package_command,
        CARGO_TIMEOUT,
    );
    assert_command_succeeds("cargo package for extracted engine test", package);

    let archive = package_target
        .join("package")
        .join(format!("pyo3_bindgen_engine-{version}.crate"));
    let extracted_root = temp.0.join("extracted");
    std::fs::create_dir_all(&extracted_root).expect("archive extraction directory should exist");
    let mut extract_command = Command::new("tar");
    extract_command
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&extracted_root);
    let extract = run_or_panic(
        "extract packaged engine",
        &mut extract_command,
        CARGO_TIMEOUT,
    );
    assert_command_succeeds("extract packaged engine", extract);

    let extracted_package = extracted_root.join(format!("pyo3_bindgen_engine-{version}"));
    let extracted_manifest = extracted_package.join("Cargo.toml");
    let extracted_lock = extracted_package.join("Cargo.lock");
    if !extracted_lock.exists() {
        // Cargo 1.83 does not include a lockfile in library crate archives. Seed
        // its standalone graph from the checked-in workspace lock, then let the
        // same Cargo prune unrelated workspace packages before the locked test.
        std::fs::copy(root.join("Cargo.lock"), &extracted_lock)
            .expect("workspace lockfile should seed legacy Cargo package tests");
        let mut prepare_lock = Command::new(env!("CARGO"));
        prepare_lock
            .args(["metadata", "--manifest-path"])
            .arg(&extracted_manifest)
            .args(["--format-version", "1", "--all-features"])
            .env("CARGO_TARGET_DIR", temp.0.join("metadata-target"));
        let prepare_lock = run_or_panic(
            "prepare standalone engine lockfile",
            &mut prepare_lock,
            CARGO_TIMEOUT,
        );
        assert_command_succeeds("prepare standalone engine lockfile", prepare_lock);
    }
    let test_target = temp.0.join("test-target");
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine build metadata test",
        &["--test", "build_metadata"],
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine report provenance test",
        &[
            "--test",
            "bindgen",
            "bindgen_report_tracks_modules_outputs_and_warnings",
            "--",
            "--exact",
        ],
    );
    assert_packaged_engine_test(
        &extracted_manifest,
        &test_target,
        "packaged engine feature test",
        &["--test", "feature_bindings"],
    );
}

#[test]
fn packaged_public_interfaces_are_exercised_without_recursive_packaging() {
    let Some((root, manifest)) = source_workspace() else {
        eprintln!("SKIP packaged public interfaces: workspace root is unavailable");
        return;
    };
    let archive_temp = TempDir::create("public_interface_archives");
    let archives = package_interfaces(&root, &manifest, &archive_temp);

    // These consumers are separate workspaces and depend only on extracted archive roots.
    // No cargo package/test command is ever run from an extracted archive, so this test cannot
    // recursively package itself through the archived test sources.
    assert_library_consumer(&archives, "pyo3_bindgen_engine", engine_consumer_source());
    assert_library_consumer(&archives, "pyo3_bindgen", facade_consumer_source());
    assert_packaged_macro_contract(&archives);
    assert_packaged_cli_contract(&archive_temp, &archives);
}
