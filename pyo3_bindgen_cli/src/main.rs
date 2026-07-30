//! CLI tool for automatic generation of Rust FFI bindings to Python modules.

use clap::Parser;
use pyo3_bindgen::{
    ArtifactStatus, DiagnosticSeverity, GenerationReport, OutputMetadata, RustArtifact,
    TextArtifact,
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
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
    let requested_output = args.output_target()?;
    if args.check && requested_output.is_none() {
        return Err("--check requires --output or --output-dir".to_owned());
    }
    let artifact_paths = ArtifactPaths::snapshot(
        args.ir.as_deref(),
        requested_output.as_deref(),
        args.report.as_deref(),
    )?;
    let _artifact_locks = ArtifactLockSet::acquire(
        artifact_paths.output.as_ref(),
        artifact_paths.report.as_ref(),
    )?;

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
    if let Some(ir_path) = artifact_paths.ir.as_ref() {
        revalidate_ir_artifacts_for_read(&artifact_paths, ir_path)?;
        let mut ir_file = open_ir_artifact_file(ir_path).map_err(|err| {
            let message = format!(
                "Failed to read IR file {}: {err}",
                ir_path.absolute().display()
            );
            failure_with_ir_read_report(&artifact_paths, message)
        })?;
        revalidate_ir_artifacts_for_read(&artifact_paths, ir_path)?;
        let ir_path = ir_path.absolute();
        let mut json = String::new();
        ir_file.read_to_string(&mut json).map_err(|err| {
            let message = format!("Failed to read IR file {}: {err}", ir_path.display());
            failure_with_ir_read_report(&artifact_paths, message)
        })?;
        let schema: pyo3_bindgen::SchemaIr = serde_json::from_str(&json).map_err(|err| {
            let message = format!("Failed to parse IR file {}: {err}", ir_path.display());
            failure_with_report(&artifact_paths, "ir_parse_failed", None, message)
        })?;
        codegen = match codegen.modules_from_ir(schema) {
            Ok(codegen) => codegen,
            Err(err) => {
                let message = format!(
                    "Failed to build bindings from IR file {}:\n{err}",
                    ir_path.display()
                );
                return Err(failure_with_report(
                    &artifact_paths,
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
                        &artifact_paths,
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
                &artifact_paths,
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
            if let Err(report_error) = write_report(&artifact_paths, &report) {
                return Err(format!("{message}\nAdditionally, {report_error}"));
            }
            return Err(message);
        }
    };
    let output_target = artifact_paths.output.as_ref().map(ArtifactPath::resolved);
    let delivered_output = || {
        OutputMetadata::from_path_bytes(
            output_target.map(|_| "file").unwrap_or("stdout"),
            output_target,
            artifact.bytes(),
        )
    };

    let mut failed = false;
    apply_warning_policy(&args, &mut report, &mut failed);

    if args.check {
        artifact_paths.revalidate()?;
        check_output(output_target.unwrap(), &artifact, &mut report, &mut failed);
        if !failed {
            report.outputs.push(delivered_output());
        }
    }

    if !args.check && !failed {
        artifact_paths.revalidate()?;
        // Write the bindings to a file if the `--output` argument is provided
        let write_result: Result<(), String> = if let Some(output) = output_target {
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
                let path = output_target.map(|output| output.display().to_string());
                report.push_error("output_write_failed", path, message.clone());
                if let Err(report_error) = write_report(&artifact_paths, &report) {
                    return Err(format!("{message}\nAdditionally, {report_error}"));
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

    if let Err(report_error) = write_report(&artifact_paths, &report) {
        return Err(match primary_error {
            Some(primary_error) => {
                format!("{primary_error}\nAdditionally, {report_error}")
            }
            None => report_error,
        });
    }

    if let Some(primary_error) = primary_error {
        return Err(primary_error);
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum ArtifactPathKind {
    Ir,
    Output,
    Report,
}

impl ArtifactPathKind {
    fn argument(self) -> &'static str {
        match self {
            Self::Ir => "--ir",
            Self::Output => "--output/--output-dir",
            Self::Report => "--report",
        }
    }

    fn is_write(self) -> bool {
        matches!(self, Self::Output | Self::Report)
    }

    fn is_ir(self) -> bool {
        matches!(self, Self::Ir)
    }
}

struct ArtifactPath {
    kind: ArtifactPathKind,
    absolute: PathBuf,
    resolved: PathBuf,
    identity_key: Vec<u8>,
    snapshot_file_identity: Option<Vec<u8>>,
}

impl ArtifactPath {
    fn snapshot(
        kind: ArtifactPathKind,
        requested: &Path,
        invocation_directory: &Path,
    ) -> Result<Self, String> {
        let absolute = if requested.is_absolute() {
            requested.to_owned()
        } else {
            invocation_directory.join(requested)
        };
        if !absolute.is_absolute() {
            return Err(format!(
                "{} path {} could not be resolved to an absolute path",
                kind.argument(),
                requested.display()
            ));
        }
        validate_artifact_path_syntax(kind, &absolute)?;
        if kind.is_ir() {
            validate_ir_artifact_file(&absolute, true)?;
        }
        let resolved = artifact_identity_path(&absolute)?;
        if kind.is_ir() {
            validate_ir_artifact_file(&resolved, true)?;
        }
        let identity_key = artifact_identity_key(&resolved)?;
        let snapshot_file_identity = if kind.is_ir() {
            existing_file_identity(&resolved)?
        } else {
            None
        };
        Ok(Self {
            kind,
            absolute,
            resolved,
            identity_key,
            snapshot_file_identity,
        })
    }

    fn resolved(&self) -> &Path {
        &self.resolved
    }

    fn absolute(&self) -> &Path {
        &self.absolute
    }

    fn revalidate(&self) -> Result<(), String> {
        validate_artifact_path_syntax(self.kind, &self.absolute)?;
        if self.kind.is_ir() {
            validate_ir_artifact_file(&self.absolute, false)?;
        }
        let current_identity = artifact_identity_path(&self.absolute)?;
        if self.kind.is_ir() {
            validate_ir_artifact_file(&current_identity, false)?;
        }
        if !artifact_revalidation_identity_matches(&self.resolved, &current_identity) {
            return Err(format!(
                "{} path {} changed identity during generation (was {}, now {})",
                self.kind.argument(),
                self.absolute.display(),
                self.resolved.display(),
                current_identity.display()
            ));
        }
        self.revalidate_file_identity(&current_identity)?;
        Ok(())
    }

    fn revalidate_identity_only(&self) -> Result<(), String> {
        validate_artifact_path_syntax(self.kind, &self.absolute)?;
        let current_identity = artifact_identity_path(&self.absolute)?;
        if !artifact_revalidation_identity_matches(&self.resolved, &current_identity) {
            return Err(format!(
                "{} path {} changed identity during generation (was {}, now {})",
                self.kind.argument(),
                self.absolute.display(),
                self.resolved.display(),
                current_identity.display()
            ));
        }
        // This reduced check exists only while delivering an IR-read failure report.
        // The read already failed closed. Permit a same-path file replacement so a
        // distinct report can still be written; `validate_distinct` below rejects any
        // replacement that aliases the report or output.
        Ok(())
    }

    fn revalidate_file_identity(&self, current_path: &Path) -> Result<(), String> {
        if !self.kind.is_ir() {
            return Ok(());
        }
        let current_file_identity = existing_file_identity(current_path)?;
        if self.snapshot_file_identity != current_file_identity {
            return Err(format!(
                "{} path {} changed identity during generation",
                self.kind.argument(),
                self.absolute.display()
            ));
        }
        Ok(())
    }
}

fn artifact_revalidation_identity_matches(snapshot: &Path, current: &Path) -> bool {
    // Collision rejection and cross-process locks deliberately use a broader,
    // case-folded key. Revalidation instead proves that delivery will use the exact
    // path frozen before generation. This matters on Unix byte-string paths and on
    // Windows volumes/directories configured for case-sensitive names.
    snapshot == current
}

fn validate_artifact_path_syntax(kind: ArtifactPathKind, path: &Path) -> Result<(), String> {
    if kind.is_write() {
        return validate_write_artifact_path(path);
    }
    // Validate the raw spelling before any filesystem lookup. In particular, this
    // prevents `--ir` from opening Windows device and named-pipe namespaces.
    #[cfg(windows)]
    validate_windows_artifact_path(path)?;
    Ok(())
}

fn validate_ir_artifact_file(path: &Path, allow_missing: bool) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(format!(
            "--ir path {} does not resolve to a regular file",
            path.display()
        )),
        Err(err)
            if allow_missing
                && matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
        {
            Ok(())
        }
        Err(err) => Err(format!(
            "Failed to inspect --ir path {}: {err}",
            path.display()
        )),
    }
}

fn open_ir_artifact_file(path: &ArtifactPath) -> io::Result<File> {
    let file = File::open(path.absolute())?;
    if file.metadata()?.is_file() {
        let opened_file_identity =
            opened_file_identity(&file, path.absolute()).map_err(io::Error::other)?;
        if path.snapshot_file_identity.as_ref() == Some(&opened_file_identity) {
            Ok(file)
        } else {
            Err(io::Error::other(format!(
                "{} path {} changed identity during generation",
                path.kind.argument(),
                path.absolute().display()
            )))
        }
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the opened --ir artifact is not a regular file",
        ))
    }
}

struct ArtifactPaths {
    ir: Option<ArtifactPath>,
    output: Option<ArtifactPath>,
    report: Option<ArtifactPath>,
}

impl ArtifactPaths {
    fn snapshot(
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
    ) -> Result<Self, String> {
        let invocation_directory = std::env::current_dir()
            .map_err(|err| format!("Failed to resolve artifact paths: {err}"))?;
        let paths = Self {
            ir: ir
                .map(|path| {
                    ArtifactPath::snapshot(ArtifactPathKind::Ir, path, &invocation_directory)
                })
                .transpose()?,
            output: output
                .map(|path| {
                    ArtifactPath::snapshot(ArtifactPathKind::Output, path, &invocation_directory)
                })
                .transpose()?,
            report: report
                .map(|path| {
                    ArtifactPath::snapshot(ArtifactPathKind::Report, path, &invocation_directory)
                })
                .transpose()?,
        };
        paths.validate_distinct()?;
        Ok(paths)
    }

    fn validate_distinct(&self) -> Result<(), String> {
        if let (Some(output), Some(report)) = (&self.output, &self.report) {
            reject_artifact_collision(output, report)?;
        }
        if let Some(ir) = &self.ir {
            if let Some(output) = &self.output {
                reject_artifact_collision(ir, output)?;
            }
            if let Some(report) = &self.report {
                reject_artifact_collision(ir, report)?;
            }
        }
        Ok(())
    }

    /// Re-resolve every path immediately before any externally visible read or delivery.
    ///
    /// Checking the whole set catches path changes observable at revalidation and prevents
    /// a later report from knowingly aliasing an output already delivered. Locks coordinate
    /// cooperating CLI processes; callers must keep parent directories trusted and stable
    /// against uncooperative concurrent renames until the operation completes.
    fn revalidate(&self) -> Result<(), String> {
        for path in [self.ir.as_ref(), self.output.as_ref(), self.report.as_ref()]
            .into_iter()
            .flatten()
        {
            path.revalidate()?;
        }
        self.validate_distinct()
    }

    fn revalidate_ir_read_failure_report(&self) -> Result<(), String> {
        for path in [self.ir.as_ref(), self.output.as_ref(), self.report.as_ref()]
            .into_iter()
            .flatten()
        {
            if path.kind.is_ir() {
                path.revalidate_identity_only()?;
            } else {
                path.revalidate()?;
            }
        }
        self.validate_distinct()
    }
}

fn reject_artifact_collision(left: &ArtifactPath, right: &ArtifactPath) -> Result<(), String> {
    let same_existing_file = match (
        existing_file_identity(left.resolved())?,
        existing_file_identity(right.resolved())?,
    ) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    };
    if left.identity_key == right.identity_key || same_existing_file {
        return Err(format!(
            "{} and {} must refer to different files (both resolve to {})",
            left.kind.argument(),
            right.kind.argument(),
            left.resolved.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(unix_file_identity(&metadata))),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(format!(
            "Failed to inspect artifact identity {}: {err}",
            path.display()
        )),
    }
}

#[cfg(unix)]
fn opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    file.metadata()
        .map(|metadata| unix_file_identity(&metadata))
        .map_err(|err| {
            format!(
                "Failed to inspect opened artifact identity {}: {err}",
                path.display()
            )
        })
}

#[cfg(unix)]
fn unix_file_identity(metadata: &std::fs::Metadata) -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;

    let mut identity = b"unix-file\0".to_vec();
    identity.extend_from_slice(&metadata.dev().to_le_bytes());
    identity.extend_from_slice(&metadata.ino().to_le_bytes());
    identity
}

#[cfg(windows)]
fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let file = match OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(err) => {
            return Err(format!(
                "Failed to open artifact identity {}: {err}",
                path.display()
            ));
        }
    };
    windows_opened_file_identity(&file, path).map(Some)
}

#[cfg(windows)]
fn opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    windows_opened_file_identity(file, path)
}

#[cfg(windows)]
fn windows_opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
        ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetVolumeInformationByHandleW, BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
    };

    let handle = file.as_raw_handle() as HANDLE;
    let mut information = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            &mut information as *mut FILE_ID_INFO as _,
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        return Ok(windows_file_id_identity(
            information.VolumeSerialNumber,
            &information.FileId.Identifier,
        ));
    }

    let file_id_error = io::Error::last_os_error();
    let file_id_unsupported = file_id_error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_CALL_NOT_IMPLEMENTED
                | ERROR_INVALID_FUNCTION
                | ERROR_INVALID_LEVEL
                | ERROR_INVALID_PARAMETER
                | ERROR_NOT_SUPPORTED
        )
    });
    if !file_id_unsupported {
        return Err(format!(
            "Failed to inspect artifact identity {}: {}",
            path.display(),
            file_id_error
        ));
    }

    // FileIdInfo was added in Windows 8 / Server 2012. Older NTFS systems expose
    // only the 64-bit BY_HANDLE_FILE_INFORMATION identifier, which is unique on
    // NTFS. Never use that fallback blindly: Microsoft explicitly documents that
    // its truncated identifier is not guaranteed unique on ReFS. Fail closed for
    // other file systems (and for SMB, where volume queries are unsupported).
    let mut file_system_name = [0_u16; 261];
    if unsafe {
        GetVolumeInformationByHandleW(
            handle,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            file_system_name.as_mut_ptr(),
            file_system_name.len() as u32,
        )
    } == 0
    {
        return Err(format!(
            "Failed to inspect 128-bit artifact identity {} ({file_id_error}); \
             refusing an unsafe 64-bit fallback because its file system could not be identified: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    let file_system_name = &file_system_name[..file_system_name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(file_system_name.len())];
    if !windows_legacy_file_identity_is_sound(file_system_name) {
        return Err(format!(
            "Failed to inspect 128-bit artifact identity {} ({file_id_error}); \
             refusing an unsafe 64-bit fallback on file system {}",
            path.display(),
            String::from_utf16_lossy(file_system_name)
        ));
    }

    let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    if unsafe { GetFileInformationByHandle(handle, &mut information) } == 0 {
        return Err(format!(
            "Failed to inspect legacy NTFS artifact identity {} after 128-bit identity was \
             unavailable ({file_id_error}): {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    let mut identity = b"windows-file-id-ntfs-64\0".to_vec();
    identity.extend_from_slice(&information.dwVolumeSerialNumber.to_le_bytes());
    identity.extend_from_slice(&information.nFileIndexHigh.to_le_bytes());
    identity.extend_from_slice(&information.nFileIndexLow.to_le_bytes());
    Ok(identity)
}

#[cfg(windows)]
fn windows_legacy_file_identity_is_sound(file_system_name: &[u16]) -> bool {
    wide_eq_ignore_ascii_case(file_system_name, b"NTFS")
}

#[cfg(windows)]
fn windows_file_id_identity(volume_serial: u64, file_id: &[u8; 16]) -> Vec<u8> {
    let mut identity = b"windows-file-id-128\0".to_vec();
    identity.extend_from_slice(&volume_serial.to_le_bytes());
    identity.extend_from_slice(file_id);
    identity
}

#[cfg(not(any(unix, windows)))]
fn existing_file_identity(_path: &Path) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

#[cfg(not(any(unix, windows)))]
fn opened_file_identity(_file: &File, path: &Path) -> Result<Vec<u8>, String> {
    Err(format!(
        "Failed to inspect opened artifact identity {}: stable file identity is supported only on \
         Unix and Windows",
        path.display()
    ))
}

fn validate_write_artifact_path(path: &Path) -> Result<(), String> {
    if !has_normal_final_file_spelling(path) {
        return Err(format!(
            "artifact path {} must end in a normal file name, not a separator, `.` or `..`",
            path.display()
        ));
    }
    #[cfg(windows)]
    validate_windows_artifact_path(path)?;

    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "artifact path {} must not be a symbolic link destination",
            path.display()
        )),
        Ok(metadata) if !metadata.file_type().is_file() => Err(format!(
            "artifact path {} exists but is not a regular file",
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

fn has_normal_final_file_spelling(path: &Path) -> bool {
    matches!(path.components().next_back(), Some(Component::Normal(_)))
        && raw_final_component_is_normal(path)
}

#[cfg(unix)]
fn raw_final_component_is_normal(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let final_component = path
        .as_os_str()
        .as_bytes()
        .rsplit(|byte| *byte == b'/')
        .next()
        .unwrap_or_default();
    !matches!(final_component, b"" | b"." | b"..")
}

#[cfg(windows)]
fn raw_final_component_is_normal(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    let final_component = encoded
        .rsplit(|unit| matches!(*unit, 0x2f | 0x5c))
        .next()
        .unwrap_or_default();
    !matches!(final_component, [] | [0x2e] | [0x2e, 0x2e])
}

#[cfg(not(any(unix, windows)))]
fn raw_final_component_is_normal(path: &Path) -> bool {
    let path = path.to_string_lossy();
    let final_component = path.rsplit(['/', '\\']).next().unwrap_or_default();
    !matches!(final_component, "" | "." | "..")
}

#[cfg(windows)]
fn validate_windows_artifact_path(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Prefix;

    let verbatim = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim()
    );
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
            component @ (Component::CurDir | Component::ParentDir) if verbatim => {
                return Err(format!(
                    "artifact path {} uses relative component {:?} in a verbatim Windows \
                     namespace; `.` and `..` are not supported with `\\\\?\\` paths",
                    path.display(),
                    component.as_os_str()
                ));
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
    // Win32 trims ordinary spaces immediately before the extension when deciding
    // whether the basename is a DOS device. `NUL .txt` therefore aliases `NUL` even
    // though the full component itself does not end in a space.
    let stem = stem
        .iter()
        .rposition(|unit| *unit != 0x20)
        .map_or(&[][..], |last| &stem[..=last]);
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
    // The Windows Object Manager strips leading ASCII spaces when resolving
    // ordinary Win32 path components, making them aliases of the trimmed name.
    if component.first() == Some(&0x20) {
        return Err("starts with a space");
    }
    if component.iter().any(|unit| *unit <= 0x1f) {
        return Err("contains a control character");
    }
    if component
        .iter()
        .any(|unit| matches!(*unit, 0x2f | 0x3c | 0x3e | 0x3a | 0x22 | 0x7c | 0x3f | 0x2a))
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
    Ok(conservative_casefold_identity_key(path))
}

#[cfg(any(unix, test))]
fn conservative_casefold_identity_key(path: &Path) -> Vec<u8> {
    use unicode_normalization::UnicodeNormalization;

    // Filesystem semantics belong to the mounted volume, not the host OS: Linux can write
    // to case-insensitive CIFS/vfat/ext4-casefold volumes, while macOS can use a
    // case-sensitive volume. Missing final components have no file identity to query, so
    // conservatively reject case/normalization variants everywhere on Unix. A
    // case-sensitive volume can therefore reject an otherwise-valid pair, but a report
    // must never overwrite an IR input or generated output on a case-insensitive volume.
    let normalized = path
        .as_os_str()
        .to_string_lossy()
        .nfd()
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .nfd()
        .collect::<String>();
    normalized.into_bytes()
}

#[cfg(all(not(unix), not(windows)))]
fn artifact_identity_key(path: &Path) -> Result<Vec<u8>, String> {
    Ok(path.to_string_lossy().into_owned().into_bytes())
}

struct ArtifactLockSet {
    _locks: Vec<ArtifactLock>,
}

impl ArtifactLockSet {
    fn acquire(
        output: Option<&ArtifactPath>,
        report: Option<&ArtifactPath>,
    ) -> Result<Self, String> {
        let mut identities = Vec::new();
        for path in [output, report].into_iter().flatten() {
            identities.extend(
                artifact_lock_keys(path)?
                    .into_iter()
                    .map(|key| (key, path.resolved().to_owned())),
            );
        }
        identities.sort_by(|(left, _), (right, _)| left.cmp(right));
        identities.dedup_by(|(left, _), (right, _)| left == right);

        let mut locks = Vec::with_capacity(identities.len());
        for (key, identity) in identities {
            locks.push(ArtifactLock::acquire(&identity, &key)?);
        }
        Ok(Self { _locks: locks })
    }
}

fn artifact_lock_keys(path: &ArtifactPath) -> Result<Vec<Vec<u8>>, String> {
    fn tagged_key(tag: &[u8], parts: &[&[u8]]) -> Vec<u8> {
        let mut key = tag.to_vec();
        for part in parts {
            key.extend_from_slice(&(part.len() as u64).to_le_bytes());
            key.extend_from_slice(part);
        }
        key
    }

    let mut keys = vec![tagged_key(b"path\0", &[&path.identity_key])];
    if let Some(file_identity) = existing_file_identity(path.resolved())? {
        keys.push(tagged_key(b"file\0", &[&file_identity]));
    }
    if let (Some(parent), Some(file_name)) = (path.resolved().parent(), path.resolved().file_name())
    {
        if let Some(parent_identity) = existing_file_identity(parent)? {
            let final_component_key = artifact_identity_key(Path::new(file_name))?;
            keys.push(tagged_key(
                b"directory-entry\0",
                &[&parent_identity, &final_component_key],
            ));
        }
    }
    Ok(keys)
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
    let directory = artifact_lock_directory()?;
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

    // `stable_hash` includes its algorithm tag (`fnv1a64:<hex>`). A colon creates
    // an NTFS alternate data stream on Windows and is rejected by filesystems that
    // do not support streams. Preserve the tagged hash while making every byte a
    // portable filename character.
    let hash = pyo3_bindgen::stable_hash(identity_key);
    let file_hash = hash
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    Ok(directory.join(format!("{file_hash}.lock")))
}

#[cfg(unix)]
fn artifact_lock_directory() -> Result<PathBuf, String> {
    // Do not use `std::env::temp_dir()`: two cooperating writers can select different
    // TMPDIR values and silently acquire disjoint locks for the same artifacts.
    // `/tmp` is the stable host-wide temporary namespace on supported Unix targets;
    // the user-specific suffix plus mode/ownership checks below protect the shared
    // parent from cross-account lock-file planting.
    Ok(PathBuf::from(format!(
        "/tmp/pyo3-bindgen-artifact-locks-{}",
        unsafe { libc::geteuid() }
    )))
}

#[cfg(windows)]
fn artifact_lock_directory() -> Result<PathBuf, String> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr, slice};
    use windows_sys::Win32::{
        Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK},
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
    };

    struct ComInitialization {
        must_uninitialize: bool,
    }

    impl ComInitialization {
        fn initialize() -> Result<Self, String> {
            // SAFETY: COM initialization is scoped to this thread. A successful
            // call is balanced by `Drop`; a changed apartment mode is already
            // initialized and must not be balanced by this caller.
            let status = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            match status {
                S_OK | S_FALSE => Ok(Self {
                    must_uninitialize: true,
                }),
                RPC_E_CHANGED_MODE => Ok(Self {
                    must_uninitialize: false,
                }),
                _ => Err(format!(
                    "Failed to initialize COM for LocalAppData lookup (HRESULT {:#010x})",
                    status as u32
                )),
            }
        }
    }

    impl Drop for ComInitialization {
        fn drop(&mut self) {
            if self.must_uninitialize {
                // SAFETY: this balances this thread's successful `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
        }
    }

    let _com = ComInitialization::initialize()?;
    let mut raw_path = ptr::null_mut();
    // SAFETY: `raw_path` is a valid out-pointer. On success the shell returns a
    // NUL-terminated allocation owned by COM; it is released below on every path.
    let status =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut raw_path) };
    let result = if status != S_OK {
        Err(format!(
            "Failed to resolve the per-user LocalAppData lock root (HRESULT {:#010x})",
            status as u32
        ))
    } else if raw_path.is_null() {
        Err("Windows returned an empty LocalAppData lock root".to_owned())
    } else {
        // SAFETY: successful `SHGetKnownFolderPath` returns a readable,
        // NUL-terminated UTF-16 string at `raw_path`.
        let len = unsafe {
            let mut len = 0usize;
            while *raw_path.add(len) != 0 {
                len += 1;
            }
            len
        };
        // SAFETY: `len` was obtained by scanning the same allocation to its NUL.
        let path = unsafe { slice::from_raw_parts(raw_path, len) };
        Ok(PathBuf::from(OsString::from_wide(path))
            .join("pyo3-bindgen")
            .join("artifact-locks"))
    };
    // SAFETY: COM owns `raw_path` when non-null, and `CoTaskMemFree` accepts null.
    unsafe { CoTaskMemFree(raw_path.cast()) };
    result
}

#[cfg(not(any(unix, windows)))]
fn artifact_lock_directory() -> Result<PathBuf, String> {
    Err("artifact locking is supported only on Unix and Windows".to_owned())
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

#[cfg(windows)]
fn secure_lock_directory(directory: &Path) -> Result<(), String> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let metadata = std::fs::symlink_metadata(directory).map_err(|err| {
        format!(
            "Failed to inspect artifact lock directory {}: {err}",
            directory.display()
        )
    })?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!(
            "artifact lock directory {} must not be a Windows reparse point",
            directory.display()
        ));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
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
    use std::fs::OpenOptions;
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
    use std::fs::OpenOptions;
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
fn open_artifact_lock(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "artifact locking is supported only on Unix and Windows",
    ))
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

#[cfg(windows)]
fn windows_lexically_normalized_absolute_path(path: &Path) -> Result<PathBuf, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr;
    use windows_sys::Win32::Storage::FileSystem::GetFullPathNameW;

    let mut input = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if input.contains(&0) {
        return Err(format!(
            "Failed to normalize Windows artifact path {}: path contains a NUL character",
            path.display()
        ));
    }
    input.push(0);

    let required = unsafe { GetFullPathNameW(input.as_ptr(), 0, ptr::null_mut(), ptr::null_mut()) };
    if required == 0 {
        return Err(format!(
            "Failed to normalize Windows artifact path {}: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }

    let mut capacity = required;
    loop {
        let mut normalized = vec![0_u16; capacity as usize];
        let written = unsafe {
            GetFullPathNameW(
                input.as_ptr(),
                capacity,
                normalized.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        if written == 0 {
            return Err(format!(
                "Failed to normalize Windows artifact path {}: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        if written < capacity {
            normalized.truncate(written as usize);
            return Ok(PathBuf::from(OsString::from_wide(&normalized)));
        }
        // On an undersized buffer, the API returns the required size including
        // the trailing NUL. Repeating also tolerates a concurrently changed
        // process current directory, although callers provide absolute paths.
        capacity = written;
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
    #[cfg(windows)]
    let absolute = windows_lexically_normalized_absolute_path(&absolute)?;

    // Resolve one component at a time. On Unix, existing prefixes are canonicalized
    // before a later `..` is applied, preserving symlink semantics. Win32 instead
    // consumes ordinary `.` and `..` components lexically before traversing reparse
    // points, so GetFullPathNameW above removes them first. Missing components remain
    // lexical, allowing `missing/../existing` to recover and resume canonicalization.
    // Canonicalizing only the nearest existing ancestor is insufficient: its unresolved
    // suffix can contain both `..` and another symlink.
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(name) => {
                let candidate = normalized.join(name);
                match std::fs::canonicalize(&candidate) {
                    Ok(canonical) => normalized = canonical,
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        ) =>
                    {
                        normalized = candidate;
                    }
                    Err(err) => {
                        return Err(format!(
                            "Failed to resolve artifact path {}: {err}",
                            candidate.display()
                        ));
                    }
                }
            }
            component @ (Component::Prefix(_) | Component::RootDir) => {
                normalized.push(component.as_os_str());
            }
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
    artifact_paths: &ArtifactPaths,
    code: impl Into<String>,
    path: Option<String>,
    message: &str,
) -> Result<(), String> {
    if artifact_paths.report.is_some() {
        let mut report = GenerationReport::empty();
        report.push_error(code, path, message.to_owned());
        write_report(artifact_paths, &report)?;
    }
    Ok(())
}

fn failure_with_report(
    artifact_paths: &ArtifactPaths,
    code: impl Into<String>,
    path: Option<String>,
    message: String,
) -> String {
    match write_failure_report(artifact_paths, code, path, &message) {
        Ok(()) => message,
        Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
    }
}

fn failure_with_ir_read_report(artifact_paths: &ArtifactPaths, message: String) -> String {
    let mut report = GenerationReport::empty();
    report.push_error("ir_read_failed", None, message.clone());
    match write_report_inner(artifact_paths, &report, false) {
        Ok(()) => message,
        Err(report_error) => format!("{message}\nAdditionally, {report_error}"),
    }
}

fn revalidate_ir_artifacts_for_read(
    artifact_paths: &ArtifactPaths,
    ir_path: &ArtifactPath,
) -> Result<(), String> {
    artifact_paths.revalidate().map_err(|err| {
        failure_with_ir_read_report(
            artifact_paths,
            format!(
                "Failed to read IR file {}: {err}",
                ir_path.absolute().display()
            ),
        )
    })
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

fn write_report(artifact_paths: &ArtifactPaths, report: &GenerationReport) -> Result<(), String> {
    write_report_inner(artifact_paths, report, true)
}

fn write_report_inner(
    artifact_paths: &ArtifactPaths,
    report: &GenerationReport,
    require_regular_ir: bool,
) -> Result<(), String> {
    let Some(path) = artifact_paths.report.as_ref() else {
        return Ok(());
    };
    let report_json = serde_json::to_string_pretty(report)
        .map_err(|err| format!("Failed to serialize generation report: {err}"))?;
    if require_regular_ir {
        artifact_paths.revalidate()?;
    } else {
        artifact_paths.revalidate_ir_read_failure_report()?;
    }
    let path = path.resolved();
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
    /// Disable deduplication of inherited members: redeclare every inherited member on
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

    fn artifact_test_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_{name}_{}_{}",
            std::process::id(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[cfg(not(windows))]
    fn replace_existing_test_file(staged: &Path, destination: &Path) {
        std::fs::rename(staged, destination).unwrap();
    }

    #[cfg(windows)]
    fn replace_existing_test_file(staged: &Path, destination: &Path) {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

        let wide_path = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect::<Vec<_>>()
        };
        let staged = wide_path(staged);
        let destination = wide_path(destination);
        // SAFETY: both paths are NUL-terminated and live for the duration of the call.
        assert_ne!(
            unsafe {
                ReplaceFileW(
                    destination.as_ptr(),
                    staged.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            0,
            "failed to atomically replace test file: {}",
            io::Error::last_os_error()
        );
    }

    #[test]
    fn ir_snapshot_rejects_atomic_same_path_file_replacement() {
        let directory = artifact_test_directory("ir_atomic_replacement");
        let ir_path = directory.join("schema.json");
        let replacement = directory.join("replacement.json");
        std::fs::write(&ir_path, "original").unwrap();
        std::fs::write(&replacement, "replacement").unwrap();
        let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();

        replace_existing_test_file(&replacement, &ir_path);
        assert_eq!(std::fs::read_to_string(&ir_path).unwrap(), "replacement");

        let error = snapshot
            .revalidate()
            .expect_err("revalidation must reject a replacement inode at the same pathname");
        assert!(
            error.contains("changed identity during generation"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ir_open_rejects_atomic_replacement_after_path_revalidation_and_writes_report() {
        let directory = artifact_test_directory("ir_replacement_after_revalidation");
        let ir_path = directory.join("schema.json");
        let replacement = directory.join("replacement.json");
        let report_path = directory.join("report.json");
        std::fs::write(&ir_path, "original").unwrap();
        std::fs::write(&replacement, "replacement").unwrap();
        let artifact_paths =
            ArtifactPaths::snapshot(Some(&ir_path), None, Some(&report_path)).unwrap();
        let ir_path = artifact_paths.ir.as_ref().unwrap();
        ir_path.revalidate().unwrap();

        replace_existing_test_file(&replacement, ir_path.absolute());
        let open_error = open_ir_artifact_file(ir_path)
            .expect_err("the opened replacement must not pass the snapshot identity check");
        assert!(
            open_error
                .to_string()
                .contains("changed identity during generation"),
            "unexpected error: {open_error}"
        );

        let message = format!(
            "Failed to read IR file {}: {open_error}",
            ir_path.absolute().display()
        );
        let error = failure_with_ir_read_report(&artifact_paths, message.clone());
        assert_eq!(
            error, message,
            "a distinct requested report must be delivered without an additional error"
        );
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
        assert!(
            report["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|diagnostic| diagnostic["code"] == "ir_read_failed"),
            "unexpected report: {report}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ir_snapshot_rejects_file_created_after_missing_snapshot() {
        let directory = artifact_test_directory("ir_created_after_snapshot");
        let ir_path = directory.join("schema.json");
        let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
        assert!(snapshot.snapshot_file_identity.is_none());

        std::fs::write(&ir_path, "{}").unwrap();
        let error = snapshot
            .revalidate()
            .expect_err("an IR missing at snapshot must not be accepted if it appears later");
        assert!(
            error.contains("changed identity during generation"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn artifact_revalidation_uses_exact_path_not_collision_key() {
        let lower = PathBuf::from("parent").join("target").join("bindings.rs");
        let upper = PathBuf::from("parent").join("TARGET").join("bindings.rs");

        assert!(
            !artifact_revalidation_identity_matches(&lower, &upper),
            "case-distinct resolved paths must not revalidate as the frozen destination",
        );
        #[cfg(any(unix, windows))]
        assert_eq!(
            artifact_identity_key(&lower).unwrap(),
            artifact_identity_key(&upper).unwrap(),
            "the broader collision/lock key must exercise the distinction",
        );
    }

    #[test]
    fn windows_artifact_component_rejects_forbidden_characters() {
        for component in ["bad<name.rs", "bad/name.rs"] {
            let component = component.encode_utf16().collect::<Vec<_>>();

            assert_eq!(
                validate_windows_artifact_component(&component),
                Err("contains a Win32-forbidden character")
            );
        }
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
    fn windows_artifact_component_rejects_leading_space() {
        for component in [" bindings.rs", " NUL.txt"] {
            let component = component.encode_utf16().collect::<Vec<_>>();

            assert_eq!(
                validate_windows_artifact_component(&component),
                Err("starts with a space")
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
            "NUL .txt",
            "COM1.rs",
            "COM1 .rs",
            "com9",
            "COM¹.rs",
            "com²",
            "COM³.log",
            "LPT1.log",
            "lpt9",
            "LPT¹.rs",
            "LPT¹ .json",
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
    fn ir_snapshot_rejects_non_filesystem_namespace_before_lookup() {
        let requested = Path::new(r"\\.\NUL");
        let invocation_directory = std::env::current_dir().unwrap();
        let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, requested, &invocation_directory)
            .err()
            .expect("the device namespace must be rejected");

        assert!(
            error.contains("unsupported Windows path namespace"),
            "unexpected error: {error}"
        );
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
    fn windows_verbatim_paths_reject_relative_components() {
        for path in [
            r"\\?\C:\generated\.\bindings.rs",
            r"\\?\C:\generated\..\bindings.rs",
            r"\\?\UNC\server\share\generated\.\bindings.rs",
            r"\\?\UNC\server\share\generated\..\bindings.rs",
        ] {
            let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
            assert!(
                error.contains("relative component") && error.contains("verbatim"),
                "unexpected error for {path}: {error}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_ordinary_paths_keep_relative_component_and_separator_semantics() {
        for path in [
            r"C:\generated\.\bindings.rs",
            r"C:\generated\..\bindings.rs",
            r"\\server\share\generated\.\bindings.rs",
            r"\\server\share\generated\..\bindings.rs",
            r"C:\generated/bindings.rs",
            r"\\server\share/generated/bindings.rs",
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
    fn windows_verbatim_paths_reject_forward_slashes() {
        for path in [
            r"\\?\C:\generated/bindings.rs",
            r"\\?\UNC\server\share\generated/bindings.rs",
        ] {
            let error = validate_windows_artifact_path(Path::new(path)).unwrap_err();
            assert!(
                error.contains("Win32-forbidden character"),
                "unexpected error for {path}: {error}"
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

    #[cfg(windows)]
    #[test]
    fn windows_file_identity_preserves_the_full_128_bit_file_id() {
        let lower_half = 0x0123_4567_89ab_cdef_u64.to_le_bytes();
        let mut first = [0_u8; 16];
        first[..8].copy_from_slice(&lower_half);
        let mut second = first;
        second[15] = 1;

        assert_ne!(
            windows_file_id_identity(7, &first),
            windows_file_id_identity(7, &second),
            "ReFS file IDs that share their legacy 64-bit prefix must remain distinct"
        );
        assert_ne!(
            windows_file_id_identity(7, &first),
            windows_file_id_identity(8, &first),
            "the full 64-bit volume serial is part of the identity"
        );
        assert!(windows_legacy_file_identity_is_sound(
            &"NTFS".encode_utf16().collect::<Vec<_>>()
        ));
        assert!(
            !windows_legacy_file_identity_is_sound(&"ReFS".encode_utf16().collect::<Vec<_>>()),
            "the legacy 64-bit fallback must never be used for ReFS"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_full_path_lexically_collapses_parent_components() {
        let directory = artifact_test_directory("windows_full_path_parent");
        let nested = directory.join("nested");
        std::fs::create_dir_all(&nested).unwrap();

        let normalized =
            windows_lexically_normalized_absolute_path(&nested.join("..").join("bindings.rs"))
                .unwrap();
        assert_eq!(normalized, directory.join("bindings.rs"));

        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[test]
    fn windows_artifact_identity_folds_parent_before_following_reparse_points() {
        use std::os::windows::fs::symlink_dir;

        let directory = artifact_test_directory("windows_reparse_parent_identity");
        let work = directory.join("work");
        let deep = directory.join("target").join("deep");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        let link = work.join("link");
        if let Err(error) = symlink_dir(&deep, &link) {
            let _ = std::fs::remove_dir_all(directory);
            if error.kind() == io::ErrorKind::PermissionDenied {
                return;
            }
            panic!("failed to create Windows directory symlink fixture: {error}");
        }

        let through_reparse = artifact_identity_path(&link.join("..").join("bindings.rs")).unwrap();
        let lexical_target = artifact_identity_path(&work.join("bindings.rs")).unwrap();
        assert_eq!(
            through_reparse, lexical_target,
            "ordinary Win32 `..` must be consumed before the reparse point is traversed"
        );

        let _ = std::fs::remove_dir_all(directory);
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

    #[test]
    fn ir_snapshot_rejects_directories_and_revalidation_rechecks_file_type() {
        let directory = artifact_test_directory("ir_regular_file_test");
        let ir_path = directory.join("schema.json");

        let directory_error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &directory, &directory)
            .err()
            .expect("a directory must not be accepted as IR");
        assert!(
            directory_error.contains("does not resolve to a regular file"),
            "unexpected error: {directory_error}"
        );

        std::fs::write(&ir_path, "{}").unwrap();
        let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &ir_path, &directory).unwrap();
        std::fs::remove_file(&ir_path).unwrap();
        std::fs::create_dir(&ir_path).unwrap();

        let revalidation_error = snapshot
            .revalidate()
            .expect_err("revalidation must reject a non-file replacement");
        assert!(
            revalidation_error.contains("does not resolve to a regular file"),
            "unexpected error: {revalidation_error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn ir_snapshot_allows_file_symlinks_but_rejects_fifos_without_opening() {
        use std::{
            ffi::CString,
            os::unix::{ffi::OsStrExt, fs::symlink},
        };

        let directory = artifact_test_directory("ir_input_kind_test");
        let target = directory.join("schema.json");
        let alias = directory.join("schema-alias.json");
        let fifo = directory.join("schema.fifo");
        std::fs::write(&target, "{}").unwrap();
        symlink(&target, &alias).unwrap();

        let snapshot = ArtifactPath::snapshot(ArtifactPathKind::Ir, &alias, &directory).unwrap();
        assert_eq!(snapshot.resolved(), target.canonicalize().unwrap());
        snapshot.revalidate().unwrap();

        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo_c` is a NUL-terminated path and the mode is valid.
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let error = ArtifactPath::snapshot(ArtifactPathKind::Ir, &fifo, &directory)
            .err()
            .expect("a FIFO must not be accepted as IR");
        assert!(
            error.contains("does not resolve to a regular file"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn ir_revalidation_rejects_invalid_raw_traversal_with_unchanged_canonical_identity() {
        use std::os::unix::fs::symlink;

        let directory = artifact_test_directory("ir_raw_traversal_revalidation");
        let request = directory.join("request");
        let target = directory.join("target");
        let deep = target.join("deep");
        let link = request.join("link");
        std::fs::create_dir_all(&request).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(target.join("file"), "not a directory").unwrap();
        std::fs::write(target.join("schema.json"), "{}").unwrap();
        symlink(&deep, &link).unwrap();

        let requested_ir = link.join("..").join("schema.json");
        let snapshot =
            ArtifactPath::snapshot(ArtifactPathKind::Ir, &requested_ir, &directory).unwrap();
        let original_identity = snapshot.resolved().to_owned();

        std::fs::remove_file(&link).unwrap();
        symlink(target.join("file"), &link).unwrap();
        assert_eq!(
            artifact_identity_path(&requested_ir).unwrap(),
            original_identity,
            "canonical identity alone cannot expose the invalid raw traversal"
        );

        let error = snapshot
            .revalidate()
            .expect_err("raw traversal through a regular file must be rejected");
        assert!(
            error.contains("Failed to inspect --ir path"),
            "unexpected error: {error}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(unix)]
    #[test]
    fn post_open_ir_revalidation_failure_writes_requested_report() {
        use std::os::unix::fs::symlink;

        let directory = artifact_test_directory("ir_post_open_revalidation_report");
        let request = directory.join("request");
        let target = directory.join("target");
        let deep = target.join("deep");
        let link = request.join("link");
        let report = directory.join("report.json");
        std::fs::create_dir_all(&request).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(target.join("file"), "not a directory").unwrap();
        std::fs::write(target.join("schema.json"), "{}").unwrap();
        symlink(&deep, &link).unwrap();

        let requested_ir = link.join("..").join("schema.json");
        let artifact_paths =
            ArtifactPaths::snapshot(Some(&requested_ir), None, Some(&report)).unwrap();
        let ir_path = artifact_paths.ir.as_ref().unwrap();
        let _opened = open_ir_artifact_file(ir_path).unwrap();

        // Model the path changing after the raw file was opened but before the
        // whole artifact set is revalidated. Canonical identity remains unchanged,
        // while actual OS traversal through a regular file now fails with ENOTDIR.
        std::fs::remove_file(&link).unwrap();
        symlink(target.join("file"), &link).unwrap();
        let error = revalidate_ir_artifacts_for_read(&artifact_paths, ir_path)
            .expect_err("post-open raw-path failure must abort the IR read");
        assert!(
            error.contains("Failed to read IR file") && error.contains("Failed to inspect --ir"),
            "unexpected error: {error}"
        );
        let report = std::fs::read_to_string(&report)
            .expect("the requested IR failure report must be written");
        assert!(
            report.contains("\"code\": \"ir_read_failed\"")
                && report.contains("Failed to read IR file"),
            "unexpected failure report: {report}"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn artifact_lock_filename_is_portable() {
        let path = artifact_lock_path(b"artifact identity").unwrap();
        let file_name = path.file_name().unwrap().to_string_lossy();
        assert!(!file_name.contains(':'));
        assert!(file_name.ends_with(".lock"));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn artifact_lock_keys_share_existing_file_identity_across_hardlinks() {
        let directory = std::env::temp_dir().join(format!(
            "pyo3_bindgen_hardlink_lock_test_{}_{}",
            std::process::id(),
            LOCK_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let first = directory.join("first.rs");
        let second = directory.join("second.rs");
        std::fs::write(&first, "same inode").unwrap();
        std::fs::hard_link(&first, &second).unwrap();
        let first = ArtifactPath::snapshot(ArtifactPathKind::Output, &first, &directory).unwrap();
        let second = ArtifactPath::snapshot(ArtifactPathKind::Output, &second, &directory).unwrap();

        let first_keys = artifact_lock_keys(&first).unwrap();
        let second_keys = artifact_lock_keys(&second).unwrap();
        assert!(
            first_keys
                .iter()
                .any(|first| second_keys.iter().any(|second| first == second)),
            "hardlink aliases must share at least one cross-process lock key"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn unix_artifact_identity_conservatively_folds_case_and_unicode_normalization() {
        assert_eq!(
            conservative_casefold_identity_key(Path::new("/generated/Bindings.rs")),
            conservative_casefold_identity_key(Path::new("/generated/bindings.rs"))
        );
        assert_eq!(
            conservative_casefold_identity_key(Path::new("/generated/\u{e9}.rs")),
            conservative_casefold_identity_key(Path::new("/generated/e\u{301}.rs"))
        );
        assert_eq!(
            conservative_casefold_identity_key(Path::new("/generated/\u{3a3}.rs")),
            conservative_casefold_identity_key(Path::new("/generated/\u{3c2}.rs"))
        );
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
