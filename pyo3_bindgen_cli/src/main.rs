//! CLI tool for automatic generation of Rust FFI bindings to Python modules.

use clap::Parser;
use pyo3_bindgen::{DiagnosticSeverity, GenerationReport, OutputMetadata};
use std::{
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn main() -> ExitCode {
    // Parse the CLI arguments
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ERROR: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let output_target = args.output_target()?;
    if args.check && output_target.is_none() {
        return Err("--check requires --output or --output-dir".to_owned());
    }
    validate_artifact_paths(output_target.as_deref(), args.report.as_deref())?;
    let _artifact_locks =
        ArtifactLockSet::acquire(output_target.as_deref(), args.report.as_deref())?;

    let mut cfg = pyo3_bindgen::Config::default();
    if args.include_private {
        cfg.include_private = true;
    }
    if args.no_traverse_submodules {
        cfg.traverse_submodules = false;
    }
    if !args.blocklist_names.is_empty() {
        cfg.blocklist_names = args.blocklist_names.clone();
    }

    // Generate the bindings either from a pre-built IR file (`--ir`) or by live
    // introspection of the modules specified by `--module-name`.
    let mut codegen = pyo3_bindgen::Codegen::new(cfg);
    if let Some(ir_path) = &args.ir {
        let json = std::fs::read_to_string(ir_path).map_err(|err| {
            let message = format!("Failed to read IR file {}: {err}", ir_path.display());
            failure_with_report(&args.report, "ir_read_failed", None, message)
        })?;
        let schema: pyo3_bindgen::SchemaIr = serde_json::from_str(&json).map_err(|err| {
            let message = format!("Failed to parse IR file {}: {err}", ir_path.display());
            failure_with_report(&args.report, "ir_parse_failed", None, message)
        })?;
        codegen = match codegen.modules_from_ir(schema) {
            Ok(codegen) => codegen,
            Err(err) => {
                let message = format!(
                    "Failed to build bindings from IR file {}:\n{err}",
                    ir_path.display()
                );
                return Err(failure_with_report(
                    &args.report,
                    "ir_build_failed",
                    None,
                    message,
                ));
            }
        };
    } else {
        for module_name in &args.module_names {
            codegen = match codegen.module_name(module_name) {
                Ok(codegen) => codegen,
                Err(err) => {
                    let message = format!(
                        "Failed to parse the content of '{module_name}' Python module:\n{err}"
                    );
                    return Err(failure_with_report(
                        &args.report,
                        "module_parse_failed",
                        Some(module_name.clone()),
                        message,
                    ));
                }
            };
        }
    }
    let generated = match codegen.generate_with_report() {
        Ok(generated) => generated,
        Err(err) => {
            let message = format!("Failed to generate bindings for Python modules:\n{err}");
            return Err(failure_with_report(
                &args.report,
                "generation_failed",
                None,
                message,
            ));
        }
    };

    // Format the bindings with prettyplease
    let mut report = generated.report;
    let parsed_bindings = match syn::parse2(generated.tokens) {
        Ok(parsed_bindings) => parsed_bindings,
        Err(err) => {
            let message = format!("Failed to parse generated Rust bindings:\n{err}");
            report.push_error("generated_rust_parse_failed", None, message.clone());
            if let Some(report_path) = &args.report {
                if let Err(report_error) = write_report(report_path, &report) {
                    return Err(format!("{message}\nAdditionally, {report_error}"));
                }
            }
            return Err(message);
        }
    };
    let bindings = prettyplease::unparse(&parsed_bindings);
    report.outputs = vec![OutputMetadata {
        kind: output_target
            .as_ref()
            .map(|_| "file")
            .unwrap_or("stdout")
            .to_owned(),
        path: output_target
            .as_ref()
            .map(|path| path.display().to_string()),
        hash: pyo3_bindgen::stable_hash(bindings.as_bytes()),
        bytes: bindings.len(),
    }];

    let mut failed = false;
    apply_warning_policy(&args, &mut report, &mut failed);

    if args.check {
        check_output(
            output_target.as_ref().unwrap(),
            &bindings,
            &mut report,
            &mut failed,
        );
    }

    if !args.check && !failed {
        // Write the bindings to a file if the `--output` argument is provided
        if let Some(output) = &output_target {
            write_file_atomically(output, bindings.as_bytes())
                .map_err(|err| format!("Failed to write to file {}: {err}", output.display()))?;
        } else {
            // Otherwise, print the bindings to STDOUT
            std::io::stdout()
                .write_all(bindings.as_bytes())
                .map_err(|err| format!("Failed to write generated bindings to stdout: {err}"))?;
        }
    }

    let primary_error = failed.then(|| {
        report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; ")
    });

    if let Some(report_path) = &args.report {
        if let Err(report_error) = write_report(report_path, &report) {
            return Err(match primary_error {
                Some(primary_error) => {
                    format!("{primary_error}\nAdditionally, {report_error}")
                }
                None => report_error,
            });
        }
    }

    if let Some(primary_error) = primary_error {
        return Err(primary_error);
    }

    Ok(())
}

fn validate_artifact_paths(output: Option<&Path>, report: Option<&Path>) -> Result<(), String> {
    for path in [output, report].into_iter().flatten() {
        reject_final_symlink(path)?;
    }

    let (Some(output), Some(report)) = (output, report) else {
        return Ok(());
    };

    let output_identity = artifact_identity_path(output)?;
    let report_identity = artifact_identity_path(report)?;
    if artifact_identity_key(&output_identity) == artifact_identity_key(&report_identity) {
        return Err(format!(
            "--output/--output-dir and --report must refer to different files (both resolve to {})",
            output_identity.display()
        ));
    }

    Ok(())
}

fn artifact_identity_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    {
        path.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.into_owned()
    }
}

struct ArtifactLockSet {
    _locks: Vec<ArtifactLock>,
}

impl ArtifactLockSet {
    fn acquire(output: Option<&Path>, report: Option<&Path>) -> Result<Self, String> {
        let mut identities = [output, report]
            .into_iter()
            .flatten()
            .map(artifact_identity_path)
            .collect::<Result<Vec<_>, _>>()?;
        identities.sort_by_key(|identity| artifact_identity_key(identity));
        identities
            .dedup_by(|left, right| artifact_identity_key(left) == artifact_identity_key(right));

        let mut locks = Vec::with_capacity(identities.len());
        for identity in identities {
            locks.push(ArtifactLock::acquire(&identity)?);
        }
        Ok(Self { _locks: locks })
    }
}

struct ArtifactLock {
    _file: File,
}

impl ArtifactLock {
    fn acquire(identity: &Path) -> Result<Self, String> {
        let path = artifact_lock_path(identity)?;
        let owner = format!(
            "pid={}\ncreated_unix_ms={}\ntoken={}\nidentity={}\n",
            std::process::id(),
            unix_time_millis(),
            ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed),
            artifact_identity_key(identity)
        );

        let mut file = open_artifact_lock(&path).map_err(|err| {
            if lock_is_contended(&err) {
                let process = lock_owner_pid(&path)
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "with unknown owner".to_owned());
                format!(
                    "artifact {} is locked by active process {process} ({})",
                    identity.display(),
                    path.display()
                )
            } else {
                format!("Failed to acquire artifact lock {}: {err}", path.display())
            }
        })?;
        file.set_len(0)
            .and_then(|()| file.seek(SeekFrom::Start(0)).map(|_| ()))
            .and_then(|()| file.write_all(owner.as_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(|err| {
                format!(
                    "Failed to initialize artifact lock {}: {err}",
                    path.display()
                )
            })?;
        Ok(Self { _file: file })
    }
}

fn artifact_lock_path(identity: &Path) -> Result<PathBuf, String> {
    let directory = artifact_lock_directory();
    std::fs::create_dir_all(&directory).map_err(|err| {
        format!(
            "Failed to create artifact lock directory {}: {err}",
            directory.display()
        )
    })?;
    if std::fs::symlink_metadata(&directory)
        .map_err(|err| {
            format!(
                "Failed to inspect artifact lock directory {}: {err}",
                directory.display()
            )
        })?
        .file_type()
        .is_symlink()
    {
        return Err(format!(
            "artifact lock directory {} must not be a symbolic link",
            directory.display()
        ));
    }
    secure_lock_directory(&directory)?;

    let hash = pyo3_bindgen::stable_hash(artifact_identity_key(identity));
    Ok(directory.join(format!("{hash}.lock")))
}

#[cfg(unix)]
fn artifact_lock_directory() -> PathBuf {
    // The user-specific suffix plus mode/ownership checks below prevent another
    // account from planting lock-file symlinks in a shared temporary directory.
    std::env::temp_dir().join(format!("pyo3-bindgen-artifact-locks-{}", unsafe {
        libc::geteuid()
    }))
}

#[cfg(not(unix))]
fn artifact_lock_directory() -> PathBuf {
    std::env::temp_dir().join("pyo3-bindgen-artifact-locks")
}

#[cfg(unix)]
fn secure_lock_directory(directory: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let effective_uid = unsafe { libc::geteuid() };
    let metadata = std::fs::symlink_metadata(directory).map_err(|err| {
        format!(
            "Failed to inspect artifact lock directory {}: {err}",
            directory.display()
        )
    })?;
    if metadata.uid() != effective_uid {
        return Err(format!(
            "artifact lock directory {} is not owned by the current user",
            directory.display()
        ));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(
            |err| {
                format!(
                    "Failed to secure artifact lock directory {}: {err}",
                    directory.display()
                )
            },
        )?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn secure_lock_directory(_directory: &Path) -> Result<(), String> {
    Ok(())
}

fn lock_owner_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("pid="))?
        .parse()
        .ok()
}

#[cfg(unix)]
fn open_artifact_lock(path: &Path) -> io::Result<File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(file)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn open_artifact_lock(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
fn open_artifact_lock(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
fn lock_is_contended(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
}

#[cfg(windows)]
fn lock_is_contended(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(32 | 33))
}

#[cfg(not(any(unix, windows)))]
fn lock_is_contended(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::AlreadyExists
}

fn unix_time_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
}

fn reject_final_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "artifact path {} must not be a symbolic link destination",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!(
            "Failed to inspect artifact path {}: {err}",
            path.display()
        )),
    }
}

fn artifact_identity_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()
            .map_err(|err| format!("Failed to resolve artifact paths: {err}"))?
            .join(path)
    };

    if let Ok(canonical) = std::fs::canonicalize(&absolute) {
        return Ok(canonical);
    }

    // Canonicalize the nearest existing ancestor so symlinked directories are
    // resolved even when the artifact itself has not been created yet.
    let mut ancestor = absolute.as_path();
    let mut missing_components = Vec::new();
    while let Some(file_name) = ancestor.file_name() {
        missing_components.push(file_name.to_owned());
        let Some(parent) = ancestor.parent() else {
            break;
        };
        ancestor = parent;
        if let Ok(mut canonical) = std::fs::canonicalize(ancestor) {
            for component in missing_components.iter().rev() {
                canonical.push(component);
            }
            return Ok(canonical);
        }
    }

    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component.as_os_str()),
        }
    }
    Ok(normalized)
}

fn write_file_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    let destination_permissions = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "artifact path {} must not be a symbolic link destination",
                    path.display()
                ),
            ));
        }
        Ok(metadata) => Some(metadata.permissions()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;

    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("artifact path {} has no file name", path.display()),
        )
    })?;
    let (temp_path, mut temp_file) = loop {
        let nonce = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(
            ".{}.{}.{}.tmp",
            file_name.to_string_lossy(),
            std::process::id(),
            nonce
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(temp_file) => break (temp_path, temp_file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };

    let staged = temp_file.write_all(contents).and_then(|()| {
        if let Some(permissions) = destination_permissions {
            std::fs::set_permissions(&temp_path, permissions)?;
        }
        temp_file.sync_all()
    });
    if let Err(err) = staged {
        drop(temp_file);
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }
    drop(temp_file);

    if let Err(err) = replace_file(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }
    sync_parent_directory(parent)?;
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(staged: &Path, destination: &Path) -> io::Result<()> {
    std::fs::rename(staged, destination)
}

#[cfg(windows)]
fn replace_file(staged: &Path, destination: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "Kernel32")]
    extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    let staged = staged
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let moved = unsafe {
        MoveFileExW(
            staged.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    std::fs::File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> io::Result<()> {
    Ok(())
}

fn apply_warning_policy(args: &Args, report: &mut GenerationReport, failed: &mut bool) {
    let warning_count = report.warning_count();
    if args.deny_warnings && warning_count > 0 {
        report.push_error(
            "warning_policy",
            None,
            format!("generation produced {warning_count} warning(s), but --deny-warnings is set"),
        );
        *failed = true;
    }
    if let Some(warning_budget) = args.warning_budget {
        if warning_count > warning_budget {
            report.push_error(
                "warning_budget_exceeded",
                None,
                format!(
                    "generation produced {warning_count} warning(s), exceeding warning budget {warning_budget}"
                ),
            );
            *failed = true;
        }
    }
}

fn write_failure_report(
    report_path: &Option<std::path::PathBuf>,
    code: impl Into<String>,
    path: Option<String>,
    message: &str,
) -> Result<(), String> {
    if let Some(report_path) = report_path {
        let mut report = GenerationReport::empty();
        report.push_error(code, path, message.to_owned());
        write_report(report_path, &report)?;
    }
    Ok(())
}

fn failure_with_report(
    report_path: &Option<std::path::PathBuf>,
    code: impl Into<String>,
    path: Option<String>,
    message: String,
) -> String {
    match write_failure_report(report_path, code, path, &message) {
        Ok(()) => message,
        Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
    }
}

fn check_output(
    output: &std::path::Path,
    bindings: &str,
    report: &mut GenerationReport,
    failed: &mut bool,
) {
    match std::fs::read_to_string(output) {
        Ok(existing) if existing == bindings => {}
        Ok(_) => {
            report.push_error(
                "output_drift",
                Some(output.display().to_string()),
                format!("generated output drift detected for {}", output.display()),
            );
            *failed = true;
        }
        Err(err) => {
            report.push_error(
                "output_missing",
                Some(output.display().to_string()),
                format!(
                    "failed to read existing generated output {}: {err}",
                    output.display()
                ),
            );
            *failed = true;
        }
    }
}

fn write_report(path: &std::path::Path, report: &GenerationReport) -> Result<(), String> {
    let report_json = serde_json::to_string_pretty(report)
        .map_err(|err| format!("Failed to serialize generation report: {err}"))?;
    write_file_atomically(path, report_json.as_bytes())
        .map_err(|err| format!("Failed to write report {}: {err}", path.display()))
}

/// Arguments for the CLI tool
#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    #[arg(short='m', long="module-name", required_unless_present="ir", num_args=1..)]
    /// Name of the Python module for which to generate the bindings
    pub module_names: Vec<String>,
    #[arg(long, conflicts_with = "module_names")]
    /// Path to a JSON SchemaIr file to drive generation instead of live introspection
    pub ir: Option<std::path::PathBuf>,
    #[arg(short, long, conflicts_with = "output_dir")]
    /// Name of the output file to which to write the bindings [default: STDOUT]
    pub output: Option<std::path::PathBuf>,
    #[arg(long, conflicts_with = "output")]
    /// Directory in which to write bindings.rs
    pub output_dir: Option<std::path::PathBuf>,
    #[arg(long)]
    /// Name of the JSON report file to write
    pub report: Option<std::path::PathBuf>,
    #[arg(long)]
    /// Fail if generated output differs from the existing output file
    pub check: bool,
    #[arg(long)]
    /// Fail if generation emits any warning
    pub deny_warnings: bool,
    #[arg(long)]
    /// Fail if generation emits more warnings than this budget
    pub warning_budget: Option<usize>,
    #[arg(long)]
    /// Include private Python attributes during introspection
    pub include_private: bool,
    #[arg(long = "no-traverse-submodules")]
    /// Do not recursively traverse Python submodules
    pub no_traverse_submodules: bool,
    #[arg(long = "blocklist-name")]
    /// Replace the default blocklisted Python attribute names
    pub blocklist_names: Vec<String>,
}

impl Args {
    fn output_target(&self) -> Result<Option<std::path::PathBuf>, String> {
        match (&self.output, &self.output_dir) {
            (Some(output), None) => Ok(Some(output.clone())),
            (None, Some(output_dir)) => Ok(Some(output_dir.join("bindings.rs"))),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => {
                Err("--output and --output-dir cannot be used together".to_owned())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parser_all() {
        // Arrange
        let input = ["", "-m", "os", "--output", "bindings.rs"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["os"]);
        assert_eq!(args.output, Some("bindings.rs".into()));
    }

    #[test]
    fn test_parser_short() {
        // Arrange
        let input = ["", "-m", "sys"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["sys"]);
    }

    #[test]
    fn test_parser_long() {
        // Arrange
        let input = ["", "--module-name", "io"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["io"]);
    }

    #[test]
    fn test_parser_multiple() {
        // Arrange
        let input = ["", "-m", "os", "sys", "--module-name", "io"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.module_names, ["os", "sys", "io"]);
    }

    #[test]
    fn test_parser_ir_only() {
        // Arrange
        let input = ["", "--ir", "schema.json", "--output", "bindings.rs"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert_eq!(args.ir, Some("schema.json".into()));
        assert!(args.module_names.is_empty());
    }

    #[test]
    fn test_parser_ir_and_module_conflict() {
        // Arrange
        let input = ["", "--ir", "schema.json", "-m", "os"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert (`--ir` and `-m` are mutually exclusive)
        assert!(result.is_err());
    }

    #[test]
    fn test_parser_neither_ir_nor_module_errors() {
        // Arrange
        let input = ["", "--output", "bindings.rs"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert (one of `--ir` / `-m` is required)
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn artifact_lock_refuses_symlink_files() {
        use std::os::unix::fs::symlink;

        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_lock_symlink_test_{}_{}",
            std::process::id(),
            ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let target = directory.join("target");
        let lock = directory.join("lock");
        std::fs::write(&target, "must stay unchanged").unwrap();
        symlink(&target, &lock).unwrap();

        assert!(open_artifact_lock(&lock).is_err());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "must stay unchanged",
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}
