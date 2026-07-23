//! CLI tool for automatic generation of Rust FFI bindings to Python modules.

use clap::Parser;
use pyo3_bindgen::{
    ArtifactStatus, DiagnosticSeverity, GenerationReport, OutputMetadata, RustArtifact,
    TextArtifact,
};
use std::{
    fs::{File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static LOCK_OWNER_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    if args.no_deduplicate_inherited_members {
        cfg.deduplicate_inherited_members = false;
    }
    if args.no_inherent_forwarders {
        cfg.generate_inherent_forwarders = false;
    }
    if args.lenient_ir {
        cfg.lenient_external_ir = true;
    }
    if args.enum_class_fallback {
        cfg.enum_ir_class_fallback = true;
    }
    if args.enum_string_backed {
        cfg.enum_ir_string_backed = true;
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

    let mut report = generated.report;
    // CLI reports describe delivered artifacts, not internal generation stages.
    // Clear token-stream metadata before canonicalization so every later failure
    // report remains explicit that nothing reached its destination.
    report.outputs.clear();
    let artifact = match RustArtifact::from_tokens(generated.tokens) {
        Ok(artifact) => artifact,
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
    let delivered_output = || {
        OutputMetadata::from_path_bytes(
            output_target.as_ref().map(|_| "file").unwrap_or("stdout"),
            output_target.as_deref(),
            artifact.bytes(),
        )
    };

    let mut failed = false;
    apply_warning_policy(&args, &mut report, &mut failed);

    if args.check {
        check_output(
            output_target.as_ref().unwrap(),
            &artifact,
            &mut report,
            &mut failed,
        );
        if !failed {
            report.outputs.push(delivered_output());
        }
    }

    if !args.check && !failed {
        // Write the bindings to a file if the `--output` argument is provided
        let write_result: Result<(), String> = if let Some(output) = &output_target {
            artifact
                .write(output)
                .map_err(|err| format!("Failed to write to file {}: {err}", output.display()))
        } else {
            // Otherwise, print the bindings to STDOUT
            std::io::stdout()
                .write_all(artifact.bytes())
                .map_err(|err| format!("Failed to write generated bindings to stdout: {err}"))
        };
        match write_result {
            Ok(()) => report.outputs.push(delivered_output()),
            Err(message) => {
                let path = output_target
                    .as_ref()
                    .map(|output| output.display().to_string());
                report.push_error("output_write_failed", path, message.clone());
                if let Some(report_path) = &args.report {
                    if let Err(report_error) = write_report(report_path, &report) {
                        return Err(format!("{message}\nAdditionally, {report_error}"));
                    }
                }
                return Err(message);
            }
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
        #[cfg(windows)]
        validate_windows_artifact_path(path)?;
        reject_final_symlink(path)?;
    }

    let (Some(output), Some(report)) = (output, report) else {
        return Ok(());
    };

    let output_identity = artifact_identity_path(output)?;
    let report_identity = artifact_identity_path(report)?;
    if artifact_identity_key(&output_identity)? == artifact_identity_key(&report_identity)? {
        return Err(format!(
            "--output/--output-dir and --report must refer to different files (both resolve to {})",
            output_identity.display()
        ));
    }

    Ok(())
}

#[cfg(windows)]
fn validate_windows_artifact_path(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Prefix;

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) if path.has_root() => {}
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {
                    return Err(format!(
                        "artifact path prefix {:?} is drive-relative; use an absolute drive path",
                        prefix.as_os_str()
                    ));
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    for (kind, value) in [("server", server), ("share", share)] {
                        let value_units = value.encode_wide().collect::<Vec<_>>();
                        validate_windows_component_syntax(&value_units).map_err(|reason| {
                            format!(
                                "UNC {kind} component {value:?} is not valid on Windows: {reason}"
                            )
                        })?;
                    }
                }
                Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                    return Err(format!(
                        "artifact path prefix {:?} uses an unsupported Windows path namespace",
                        prefix.as_os_str()
                    ));
                }
            },
            Component::Normal(component) => {
                let component_units = component.encode_wide().collect::<Vec<_>>();
                validate_windows_artifact_component(&component_units).map_err(|reason| {
                    format!(
                        "artifact path component {component:?} is not valid on Windows: {reason}"
                    )
                })?;
            }
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
        }
    }

    Ok(())
}

#[cfg(any(windows, test))]
fn validate_windows_artifact_component(component: &[u16]) -> Result<(), &'static str> {
    validate_windows_component_syntax(component)?;
    let stem = component
        .split(|unit| *unit == 0x2e)
        .next()
        .unwrap_or(component);
    if windows_reserved_device_name(stem) {
        return Err("uses a reserved DOS device name");
    }

    Ok(())
}

#[cfg(any(windows, test))]
fn validate_windows_component_syntax(component: &[u16]) -> Result<(), &'static str> {
    if component.is_empty() {
        return Err("is empty");
    }
    if component.iter().any(|unit| *unit <= 0x1f) {
        return Err("contains a control character");
    }
    if component
        .iter()
        .any(|unit| matches!(*unit, 0x3c | 0x3e | 0x3a | 0x22 | 0x7c | 0x3f | 0x2a))
    {
        return Err("contains a Win32-forbidden character");
    }
    if matches!(component.last(), Some(0x2e | 0x20)) {
        return Err("ends in a dot or space");
    }

    Ok(())
}

#[cfg(any(windows, test))]
fn windows_reserved_device_name(stem: &[u16]) -> bool {
    [
        &b"CON"[..],
        &b"PRN"[..],
        &b"AUX"[..],
        &b"NUL"[..],
        &b"CONIN$"[..],
        &b"CONOUT$"[..],
    ]
    .iter()
    .any(|reserved| wide_eq_ignore_ascii_case(stem, reserved))
        || (stem.len() == 4
            && (wide_eq_ignore_ascii_case(&stem[..3], b"COM")
                || wide_eq_ignore_ascii_case(&stem[..3], b"LPT"))
            && matches!(stem[3], 0x31..=0x39 | 0x00b9 | 0x00b2 | 0x00b3))
}

#[cfg(any(windows, test))]
fn wide_eq_ignore_ascii_case(value: &[u16], expected: &[u8]) -> bool {
    value.len() == expected.len()
        && value.iter().zip(expected).all(|(left, right)| {
            let left = if matches!(*left, 0x61..=0x7a) {
                *left - 0x20
            } else {
                *left
            };
            left == u16::from(*right)
        })
}

#[cfg(windows)]
fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    use std::os::windows::ffi::OsStrExt;

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    let uppercase = windows_file_system_uppercase(&encoded).map_err(|err| {
        format!(
            "Failed to normalize Windows artifact identity {}: {err}",
            path.display()
        )
    })?;
    Ok(uppercase.into_iter().flat_map(u16::to_le_bytes).collect())
}

#[cfg(windows)]
fn windows_file_system_uppercase(input: &[u16]) -> io::Result<Vec<u16>> {
    let mut output = Vec::with_capacity(input.len());
    let mut segment_start = 0;
    let mut index = 0;
    while index < input.len() {
        let segment_len = match input[index] {
            0xd800..=0xdbff if matches!(input.get(index + 1), Some(0xdc00..=0xdfff)) => 2,
            0xd800..=0xdfff => {
                append_windows_uppercase_segment(&input[segment_start..index], &mut output)?;
                output.push(input[index]);
                index += 1;
                segment_start = index;
                continue;
            }
            _ => 1,
        };
        index += segment_len;
    }
    append_windows_uppercase_segment(&input[segment_start..], &mut output)?;
    Ok(output)
}

#[cfg(windows)]
fn append_windows_uppercase_segment(input: &[u16], output: &mut Vec<u16>) -> io::Result<()> {
    use std::ptr;
    use windows_sys::Win32::Globalization::{
        LCMapStringEx, LCMAP_UPPERCASE, LOCALE_NAME_INVARIANT,
    };

    if input.is_empty() {
        return Ok(());
    }
    let input_len = i32::try_from(input.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows artifact identity exceeds the NLS API length limit",
        )
    })?;
    // With LCMAP_LINGUISTIC_CASING absent, LCMapStringEx uses Windows file-system
    // casing rules. This produces one stable identity for names Win32 compares
    // case-insensitively while retaining raw UTF-16 for non-Unicode OS strings.
    let required = unsafe {
        LCMapStringEx(
            LOCALE_NAME_INVARIANT,
            LCMAP_UPPERCASE,
            input.as_ptr(),
            input_len,
            ptr::null_mut(),
            0,
            ptr::null(),
            ptr::null(),
            0,
        )
    };
    if required == 0 {
        return Err(io::Error::last_os_error());
    }

    let start = output.len();
    output.resize(start + required as usize, 0);
    let written = unsafe {
        LCMapStringEx(
            LOCALE_NAME_INVARIANT,
            LCMAP_UPPERCASE,
            input.as_ptr(),
            input_len,
            output[start..].as_mut_ptr(),
            required,
            ptr::null(),
            ptr::null(),
            0,
        )
    };
    if written == 0 {
        output.truncate(start);
        return Err(io::Error::last_os_error());
    }
    output.truncate(start + written as usize);
    Ok(())
}

#[cfg(unix)]
fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    use std::os::unix::ffi::OsStrExt;

    Ok(path.as_os_str().as_bytes().to_vec())
}

#[cfg(all(not(unix), not(windows)))]
fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    Ok(path.to_string_lossy().into_owned().into_bytes())
}

struct ArtifactLockSet {
    _locks: Vec<ArtifactLock>,
}

impl ArtifactLockSet {
    fn acquire(output: Option<&Path>, report: Option<&Path>) -> Result<Self, String> {
        let mut identities = [output, report]
            .into_iter()
            .flatten()
            .map(|path| -> Result<(Vec<u8>, PathBuf), String> {
                let identity = artifact_identity_path(path)?;
                let key = artifact_identity_key(&identity)?;
                Ok((key, identity))
            })
            .collect::<Result<Vec<_>, _>>()?;
        identities.sort_by(|(left, _), (right, _)| left.cmp(right));
        identities.dedup_by(|(left, _), (right, _)| left == right);

        let mut locks = Vec::with_capacity(identities.len());
        for (key, identity) in identities {
            locks.push(ArtifactLock::acquire(&identity, &key)?);
        }
        Ok(Self { _locks: locks })
    }
}

struct ArtifactLock {
    _file: File,
}

impl ArtifactLock {
    fn acquire(identity: &Path, identity_key: &[u8]) -> Result<Self, String> {
        let path = artifact_lock_path(identity_key)?;
        let owner = format!(
            "pid={}\ncreated_unix_ms={}\ntoken={}\nidentity={}\n",
            std::process::id(),
            unix_time_millis(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
            identity.display()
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

fn artifact_lock_path(identity_key: &[u8]) -> Result<PathBuf, String> {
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

    let hash = pyo3_bindgen::stable_hash(identity_key);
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
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "artifact lock files must not be Windows reparse points",
        ));
    }
    Ok(file)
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

    // Canonicalize the raw path FIRST: `std::fs::canonicalize` is `realpath`, so it
    // resolves symlink components AND `.`/`..` against the real filesystem. Lexically
    // folding `..` beforehand is UNSOUND across symlinks -- `sym/../x` folds to `x`,
    // dropping the symlink `sym` before it can be resolved, so two spellings of one
    // real file would key differently and defeat the output/report collision guard.
    if let Ok(canonical) = std::fs::canonicalize(&absolute) {
        return Ok(canonical);
    }

    // Canonicalize the nearest existing ancestor so symlinked directories are
    // resolved even when the artifact itself has not been created yet. Walking the raw
    // path keeps any `..` inside the existing prefix resolved by `canonicalize`.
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

    // No existing ancestor at all: fall back to a purely lexical normalization. There
    // is no symlink left to resolve here, so folding `.`/`..` is sound.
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
    artifact: &RustArtifact,
    report: &mut GenerationReport,
    failed: &mut bool,
) {
    match artifact.check(output) {
        Ok(ArtifactStatus::Current) => {}
        Ok(ArtifactStatus::Drifted) => {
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
    TextArtifact::new(report_json)
        .write(path)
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
    #[arg(long, conflicts_with = "ir")]
    /// Include private Python attributes during introspection (live-introspection only;
    /// the --ir path emits exactly the members present in the schema)
    pub include_private: bool,
    #[arg(long = "no-traverse-submodules")]
    /// Do not recursively traverse Python submodules
    pub no_traverse_submodules: bool,
    #[arg(long = "blocklist-name", conflicts_with = "ir")]
    /// Replace the default blocklisted Python attribute names (live-introspection only;
    /// the --ir path emits exactly the members present in the schema)
    pub blocklist_names: Vec<String>,
    #[arg(long = "no-deduplicate-inherited-members", conflicts_with = "ir")]
    /// Disable deduplication of inherited members: re-declare every inherited member on
    /// each subclass (the historical, larger output). By default, inherited members are
    /// shared through `*Methods` supertrait bounds wherever that shrinks the output
    /// (live-introspection only; the --ir path always emits the deduplicated model)
    pub no_deduplicate_inherited_members: bool,
    #[arg(long = "no-inherent-forwarders")]
    /// Omit the inherent `pub fn` forwarders on deduplicated-model newtypes: own and
    /// inherited members are then reached only through the `*Methods` traits (bring the
    /// trait into scope and call `obj.name(py)`). A large size reduction for wide
    /// hierarchies; applies to the --ir path and the deduplicated live-introspection path
    pub no_inherent_forwarders: bool,
    #[arg(long = "lenient-ir", conflicts_with = "module_names")]
    /// Accept RNA-style external IR the strict validator rejects: a required positional
    /// parameter after a defaulted one (lowered unchanged, since a default never reaches
    /// the Rust signature), and flag/open enums (emitted as plain mirror enums with the
    /// flag/open semantics dropped). External-IR path only
    pub lenient_ir: bool,
    #[arg(long = "enum-class-fallback", conflicts_with = "module_names")]
    /// Emit an owning Python object wrapper for any external-IR enum that cannot be
    /// represented as a Rust mirror enum (colliding/unrepresentable member idents, a
    /// dangling alias target, or no members), instead of aborting generation. References
    /// to the enum then lower to the owning newtype and `set[E]` lowers to `Bound<PySet>`
    /// rather than `HashSet<E>`. External-IR path only
    pub enum_class_fallback: bool,
    #[arg(long = "enum-string-backed", conflicts_with = "module_names")]
    /// Treat external-IR mirror enums as string-backed: their Python representation is the
    /// member string (e.g. Blender RNA enum properties like `obj.rotation_mode == 'XYZ'`),
    /// not a Python `enum.Enum` class. Enums then round-trip via their string value instead
    /// of importing a Python enum class that does not exist. External-IR path only
    pub enum_string_backed: bool,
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
    fn windows_artifact_component_rejects_forbidden_characters() {
        let component = "bad<name.rs".encode_utf16().collect::<Vec<_>>();

        assert_eq!(
            validate_windows_artifact_component(&component),
            Err("contains a Win32-forbidden character")
        );
    }

    #[test]
    fn windows_artifact_component_rejects_control_characters() {
        for control in [0, 1, 0x1f] {
            let component = [b'o' as u16, b'k' as u16, control];

            assert_eq!(
                validate_windows_artifact_component(&component),
                Err("contains a control character")
            );
        }
    }

    #[test]
    fn windows_artifact_component_rejects_trailing_dot_or_space() {
        for component in ["bindings.rs.", "bindings.rs "] {
            let component = component.encode_utf16().collect::<Vec<_>>();

            assert_eq!(
                validate_windows_artifact_component(&component),
                Err("ends in a dot or space")
            );
        }
    }

    #[test]
    fn windows_artifact_component_rejects_reserved_device_names() {
        for component in [
            "CON",
            "prn.txt",
            "Aux.tar.gz",
            "NUL.json",
            "COM1.rs",
            "com9",
            "COM¹.rs",
            "com²",
            "COM³.log",
            "LPT1.log",
            "lpt9",
            "LPT¹.rs",
            "lpt²",
            "LPT³.log",
            "CONIN$",
            "conout$.txt",
        ] {
            let component = component.encode_utf16().collect::<Vec<_>>();

            assert_eq!(
                validate_windows_artifact_component(&component),
                Err("uses a reserved DOS device name")
            );
        }

        for component in ["console.rs", "COM0.rs", "COM10.rs", "LPT0", "LPT10"] {
            let component = component.encode_utf16().collect::<Vec<_>>();
            assert_eq!(validate_windows_artifact_component(&component), Ok(()));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_path_validates_missing_parent_components() {
        assert!(validate_windows_artifact_path(Path::new(r"valid\invalid.\bindings.rs")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_path_rejects_non_filesystem_namespaces() {
        for path in [
            r"\\.\NUL",
            r"\\.\pipe\bindings.rs",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1\bindings.rs",
        ] {
            let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
            assert!(
                error.contains("unsupported Windows path namespace"),
                "unexpected error for {path}: {error}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_path_allows_absolute_disk_and_unc_namespaces() {
        for path in [
            r"C:\generated\bindings.rs",
            r"\\?\C:\generated\bindings.rs",
            r"\\server\share\generated\bindings.rs",
            r"\\?\UNC\server\share\generated\bindings.rs",
        ] {
            assert_eq!(
                validate_windows_artifact_path(Path::new(path)),
                Ok(()),
                "unexpected rejection for {path}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_path_rejects_drive_relative_names() {
        let error =
            validate_windows_artifact_path(Path::new(r"C:generated\bindings.rs")).unwrap_err();
        assert!(
            error.contains("drive-relative"),
            "unexpected error: {error}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_path_validates_unc_authority_components() {
        for path in [
            r"\\server.\share\bindings.rs",
            r"\\server\share.\bindings.rs",
        ] {
            let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
            assert!(
                error.contains("UNC") && error.contains("ends in a dot or space"),
                "unexpected error for {path}: {error}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_identity_uses_ordinal_upcase_without_loss() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let sigma = Path::new(r"C:\generated\Σ.rs");
        let final_sigma = Path::new(r"C:\generated\ς.rs");
        assert_eq!(
            artifact_identity_key(sigma).unwrap(),
            artifact_identity_key(final_sigma).unwrap()
        );

        let dotted_capital_i = Path::new("C:\\generated\\İ.rs");
        let decomposed_lower_i = Path::new("C:\\generated\\i\u{307}.rs");
        assert_ne!(
            artifact_identity_key(dotted_capital_i).unwrap(),
            artifact_identity_key(decomposed_lower_i).unwrap()
        );

        let first = PathBuf::from(OsString::from_wide(&[
            b'C' as u16,
            b':' as u16,
            b'\\' as u16,
            0xd800,
            b'.' as u16,
            b'r' as u16,
            b's' as u16,
        ]));
        let second = PathBuf::from(OsString::from_wide(&[
            b'C' as u16,
            b':' as u16,
            b'\\' as u16,
            0xd801,
            b'.' as u16,
            b'r' as u16,
            b's' as u16,
        ]));
        assert_ne!(
            artifact_identity_key(&first).unwrap(),
            artifact_identity_key(&second).unwrap()
        );
    }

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

    #[test]
    fn test_parser_no_inherent_forwarders_and_lenient_ir() {
        // Arrange
        let input = [
            "",
            "--ir",
            "schema.json",
            "--no-inherent-forwarders",
            "--lenient-ir",
        ];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert!(args.no_inherent_forwarders);
        assert!(args.lenient_ir);
    }

    #[test]
    fn test_parser_lenient_ir_conflicts_with_live_modules() {
        // `--lenient-ir` is external-IR-only, so it cannot combine with live `-m` modules
        // (and without `-m` the `--ir`-less form is rejected by `required_unless_present`).
        let input = ["", "-m", "os", "--lenient-ir"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn test_parser_enum_class_fallback() {
        // Arrange
        let input = ["", "--ir", "schema.json", "--enum-class-fallback"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert!(args.enum_class_fallback);
    }

    #[test]
    fn test_parser_enum_class_fallback_conflicts_with_live_modules() {
        // `--enum-class-fallback` is external-IR-only, so it cannot combine with live `-m`
        // modules (the live path already falls back rather than aborting).
        let input = ["", "-m", "os", "--enum-class-fallback"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn test_parser_enum_string_backed() {
        // Arrange
        let input = ["", "--ir", "schema.json", "--enum-string-backed"];

        // Act
        let args = Args::parse_from(input);

        // Assert
        assert!(args.enum_string_backed);
    }

    #[test]
    fn test_parser_enum_string_backed_conflicts_with_live_modules() {
        // `--enum-string-backed` is external-IR-only (RNA enum properties are strings, and
        // the live path introspects real Python enum classes), so it cannot combine with
        // live `-m` modules.
        let input = ["", "-m", "os", "--enum-string-backed"];

        // Act
        let result = Args::try_parse_from(input);

        // Assert
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn artifact_lock_refuses_symlink_files() {
        use std::os::unix::fs::symlink;

        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_lock_symlink_test_{}_{}",
            std::process::id(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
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

    #[cfg(windows)]
    #[test]
    fn artifact_lock_refuses_windows_reparse_points() {
        use std::os::windows::fs::symlink_file;

        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_lock_symlink_test_{}_{}",
            std::process::id(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let target = directory.join("target");
        let lock = directory.join("lock");
        std::fs::write(&target, "must stay unchanged").unwrap();
        if let Err(error) = symlink_file(&target, &lock) {
            let _ = std::fs::remove_dir_all(directory);
            if error.kind() == io::ErrorKind::PermissionDenied {
                return;
            }
            panic!("failed to create Windows symlink fixture: {error}");
        }

        assert!(open_artifact_lock(&lock).is_err());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "must stay unchanged",
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}
