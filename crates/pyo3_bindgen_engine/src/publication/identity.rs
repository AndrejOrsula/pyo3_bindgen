//! Artifact path identity, snapshot validation, and platform file identities.

use std::fs::File;
#[cfg(unix)]
use std::fs::Metadata;
#[cfg(windows)]
use std::mem;
use std::path::{Component, Path, PathBuf};
use std::{env, fs, io};

/// Kind of a planned filesystem artifact.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactPathKind {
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

/// Compatibility-only identity snapshot for one requested artifact path.
///
/// Production publication operations accept only their owning plan/session; the snapshot fields
/// remain private so callers cannot forge or retarget an operation identity.
#[doc(hidden)]
#[derive(Debug)]
pub struct ArtifactPath {
    pub(super) kind: ArtifactPathKind,
    pub(super) argument: &'static str,
    pub(super) absolute: PathBuf,
    pub(super) resolved: PathBuf,
    pub(super) identity_key: Vec<u8>,
    pub(super) snapshot_file_identity: Option<Vec<u8>>,
    /// Held only to pin the snapshotted IR inode against reuse; never read through.
    pub(super) snapshot_pin: Option<File>,
}

/// Current identity used by independent failure-report recovery.
#[doc(hidden)]
#[derive(Debug, PartialEq, Eq)]
pub struct CurrentArtifactIdentity {
    pub resolved: PathBuf,
    pub identity_key: Vec<u8>,
    pub existing_file_identity: Option<Vec<u8>>,
}

impl CurrentArtifactIdentity {
    #[doc(hidden)]
    pub fn from_absolute(absolute: &Path) -> Result<Self, String> {
        let resolved = artifact_identity_path(absolute)?;
        let identity_key = artifact_identity_key(&resolved);
        let existing_file_identity = current_file_identity(&resolved)?;
        Ok(Self {
            resolved,
            identity_key,
            existing_file_identity,
        })
    }
}

impl ArtifactPath {
    #[doc(hidden)]
    pub fn snapshot(
        kind: ArtifactPathKind,
        requested: &Path,
        invocation_directory: &Path,
    ) -> Result<Self, String> {
        Self::snapshot_named(kind, kind.argument(), requested, invocation_directory)
    }

    fn snapshot_named(
        kind: ArtifactPathKind,
        argument: &'static str,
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
                argument,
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
        let identity_key = artifact_identity_key(&resolved);
        let (snapshot_file_identity, snapshot_pin) = if kind.is_ir() {
            snapshot_ir_file(&absolute, &resolved)?
        } else {
            (None, None)
        };
        Ok(Self {
            kind,
            argument,
            absolute,
            resolved,
            identity_key,
            snapshot_file_identity,
            snapshot_pin,
        })
    }

    #[doc(hidden)]
    #[must_use]
    pub fn resolved(&self) -> &Path {
        &self.resolved
    }

    #[doc(hidden)]
    #[must_use]
    pub fn absolute(&self) -> &Path {
        &self.absolute
    }

    #[cfg(test)]
    #[doc(hidden)]
    #[must_use]
    pub const fn was_present_at_snapshot(&self) -> bool {
        self.snapshot_file_identity.is_some()
    }

    #[doc(hidden)]
    pub fn current_identity(&self) -> Result<CurrentArtifactIdentity, String> {
        validate_artifact_path_syntax(self.kind, &self.absolute)?;
        CurrentArtifactIdentity::from_absolute(&self.absolute)
    }

    /// Revalidate raw spelling, canonical path identity, and IR file identity.
    #[doc(hidden)]
    pub fn revalidate(&self) -> Result<(), String> {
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
                self.argument,
                self.absolute.display(),
                self.resolved.display(),
                current_identity.display()
            ));
        }
        self.revalidate_file_identity(&current_identity)
    }

    #[doc(hidden)]
    pub fn revalidate_file_identity(&self, current_path: &Path) -> Result<(), String> {
        if !self.kind.is_ir() {
            return Ok(());
        }
        let current_file_identity = existing_file_identity(current_path)?;
        if self.snapshot_file_identity != current_file_identity {
            return Err(format!(
                "{} path {} changed identity during generation",
                self.argument,
                self.absolute.display()
            ));
        }
        self.require_snapshot_pin()
    }

    /// An identity match proves the snapshotted file only while the snapshot pin keeps its
    /// inode alive; without one, a replacement may reuse the identity, so fail closed.
    pub(super) fn require_snapshot_pin(&self) -> Result<(), String> {
        if self.snapshot_file_identity.is_some() && self.snapshot_pin.is_none() {
            return Err(format!(
                "{} path {} could not be pinned when it was snapshotted",
                self.argument,
                self.absolute.display()
            ));
        }
        Ok(())
    }
}

/// Revalidation uses exact canonical spelling; collision and lock identities use the
/// conservative filesystem key.
#[doc(hidden)]
#[must_use]
pub fn artifact_revalidation_identity_matches(snapshot: &Path, current: &Path) -> bool {
    snapshot == current
}

/// Compatibility-only path set whose identities were frozen together.
///
/// `PublicationPlan` and `PublicationSession` are the production owners of this value.
#[doc(hidden)]
#[derive(Debug)]
pub struct ArtifactPaths {
    pub(super) ir: Option<ArtifactPath>,
    pub(super) output: Option<ArtifactPath>,
    pub(super) report: Option<ArtifactPath>,
    pub(super) analysis: Option<ArtifactPath>,
    pub(super) semantic: Option<ArtifactPath>,
}

impl ArtifactPaths {
    pub(crate) fn snapshot(
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
    ) -> Result<Self, String> {
        Self::snapshot_all(ir, output, report, None, None)
    }

    pub(super) fn snapshot_all(
        ir: Option<&Path>,
        output: Option<&Path>,
        report: Option<&Path>,
        analysis: Option<&Path>,
        semantic: Option<&Path>,
    ) -> Result<Self, String> {
        let invocation_directory =
            env::current_dir().map_err(|err| format!("Failed to resolve artifact paths: {err}"))?;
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
            analysis: analysis
                .map(|path| {
                    ArtifactPath::snapshot_named(
                        ArtifactPathKind::Output,
                        "analysis",
                        path,
                        &invocation_directory,
                    )
                })
                .transpose()?,
            semantic: semantic
                .map(|path| {
                    ArtifactPath::snapshot_named(
                        ArtifactPathKind::Output,
                        "semantic manifest",
                        path,
                        &invocation_directory,
                    )
                })
                .transpose()?,
        };
        paths.validate_distinct()?;
        Ok(paths)
    }

    pub(crate) fn validate_distinct(&self) -> Result<(), String> {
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
        if let Some(analysis) = &self.analysis {
            let other_artifacts = [self.ir.as_ref(), self.output.as_ref(), self.report.as_ref()];
            let other_artifacts = other_artifacts.into_iter().flatten();
            for other in other_artifacts {
                reject_artifact_collision(other, analysis)?;
            }
        }
        if let Some(semantic) = &self.semantic {
            let other_artifacts = [
                self.ir.as_ref(),
                self.output.as_ref(),
                self.report.as_ref(),
                self.analysis.as_ref(),
            ];
            let other_artifacts = other_artifacts.into_iter().flatten();
            for other in other_artifacts {
                reject_artifact_collision(other, semantic)?;
            }
        }
        Ok(())
    }

    /// Re-resolve every path immediately before an externally visible read or delivery.
    pub(crate) fn revalidate(&self) -> Result<(), String> {
        let paths_to_revalidate = [
            self.ir.as_ref(),
            self.output.as_ref(),
            self.report.as_ref(),
            self.analysis.as_ref(),
            self.semantic.as_ref(),
        ];
        let paths_to_revalidate = paths_to_revalidate.into_iter().flatten();
        for path in paths_to_revalidate {
            path.revalidate()?;
        }
        self.validate_distinct()
    }

    /// Revalidate only a distinct, frozen report destination for failure recovery.
    pub(crate) fn revalidate_report_for_recovery(&self) -> Result<(), String> {
        let Some(report) = self.report.as_ref() else {
            return Ok(());
        };
        report.revalidate()?;
        let ir = self
            .ir
            .as_ref()
            .map(ArtifactPath::current_identity)
            .transpose()?;
        let output = self
            .output
            .as_ref()
            .map(ArtifactPath::current_identity)
            .transpose()?;
        let analysis = self
            .analysis
            .as_ref()
            .map(ArtifactPath::current_identity)
            .transpose()?;
        let report_current = report.current_identity()?;
        if let (Some(ir), Some(ir_path)) = (ir.as_ref(), self.ir.as_ref()) {
            reject_current_artifact_collision(ir, &report_current, ir_path, report)?;
        }
        if let (Some(output), Some(output_path)) = (output.as_ref(), self.output.as_ref()) {
            reject_current_artifact_collision(output, &report_current, output_path, report)?;
        }
        if let (Some(analysis), Some(analysis_path)) = (analysis.as_ref(), self.analysis.as_ref()) {
            reject_current_artifact_collision(analysis, &report_current, analysis_path, report)?;
        }
        if let Some(semantic_path) = self.semantic.as_ref() {
            let semantic = semantic_path.current_identity()?;
            reject_current_artifact_collision(&semantic, &report_current, semantic_path, report)?;
        }
        Ok(())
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
            left.argument,
            right.argument,
            left.resolved.display()
        ));
    }
    Ok(())
}

fn reject_current_artifact_collision(
    left: &CurrentArtifactIdentity,
    right: &CurrentArtifactIdentity,
    left_path: &ArtifactPath,
    right_path: &ArtifactPath,
) -> Result<(), String> {
    let same_existing_file = matches!(
        (
            left.existing_file_identity.as_ref(),
            right.existing_file_identity.as_ref(),
        ),
        (Some(left), Some(right)) if left == right
    );
    if left.identity_key == right.identity_key || same_existing_file {
        return Err(format!(
            "{} and {} must refer to different files (both currently resolve to {})",
            left_path.argument,
            right_path.argument,
            right.resolved.display()
        ));
    }
    Ok(())
}

pub(super) fn validate_artifact_path_syntax(
    kind: ArtifactPathKind,
    path: &Path,
) -> Result<(), String> {
    if kind.is_write() {
        return validate_write_artifact_path(path);
    }
    #[cfg(windows)]
    validate_windows_artifact_path(path)?;
    Ok(())
}

fn validate_ir_artifact_file(path: &Path, allow_missing: bool) -> Result<(), String> {
    match fs::metadata(path) {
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

/// Snapshot the IR file's identity together with a handle that pins its inode.
///
/// The handle is opened first and the identity is taken from it, so the recorded identity
/// always names the pinned inode; the path must still resolve to that inode. Any failure
/// leaves no handle: consumers then reopen the path, report a classified failure, or fail
/// closed because the snapshot is unpinned.
fn snapshot_ir_file(
    absolute: &Path,
    resolved: &Path,
) -> Result<(Option<Vec<u8>>, Option<File>), String> {
    let pinned = open_ir_path_nonblocking(absolute).ok().and_then(|file| {
        let is_file = file.metadata().ok()?.is_file();
        let identity = opened_file_identity(&file, absolute).ok()?;
        is_file.then_some((identity, file))
    });
    let path_identity = existing_file_identity(resolved)?;
    match pinned {
        Some((identity, file)) if path_identity.as_ref() == Some(&identity) => {
            Ok((Some(identity), Some(file)))
        }
        _ => Ok((path_identity, None)),
    }
}

/// Open an IR path, following a final symlink, without blocking if it names a FIFO.
pub(super) fn open_ir_path_nonblocking(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        File::open(path)
    }
}

#[cfg(any(unix, windows))]
pub(super) fn current_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    existing_file_identity(path)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn current_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    Err(format!(
        "Failed to inspect artifact identity {}: stable file identity is unsupported on this platform",
        path.display()
    ))
}

#[cfg(unix)]
#[doc(hidden)]
pub fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::metadata(path) {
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
pub(crate) fn opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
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
pub(super) fn unix_file_identity(metadata: &Metadata) -> Vec<u8> {
    use std::os::unix::fs::MetadataExt;

    let mut identity = b"unix-file\0".to_vec();
    identity.extend_from_slice(&metadata.dev().to_le_bytes());
    identity.extend_from_slice(&metadata.ino().to_le_bytes());
    identity
}

#[cfg(windows)]
#[doc(hidden)]
pub fn existing_file_identity(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match open_identity_reference(path) {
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
pub(super) fn open_identity_reference(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

#[cfg(unix)]
pub(super) fn open_identity_reference(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let flags = libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // O_PATH ignores O_RDONLY and needs only path-search access. Other Unix targets
    // use a readable reference where permitted, without changing destination policy.
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
}

#[cfg(any(unix, windows))]
pub(super) fn retained_lock_identity(
    path: &Path,
    references: &mut Vec<File>,
) -> Result<Option<Vec<u8>>, String> {
    let reference = match open_identity_reference(path) {
        Ok(reference) => reference,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            // Replacing a file need not require reading it. Preserve that behavior
            // on platforms without the metadata-only reference used above.
            return existing_file_identity(path);
        }
        Err(error) => {
            return Err(format!(
                "Failed to retain artifact identity {}: {error}",
                path.display()
            ));
        }
    };
    let identity = opened_file_identity(&reference, path)?;
    if existing_file_identity(path)?.as_ref() != Some(&identity) {
        return Err(format!(
            "artifact {} changed identity while acquiring locks",
            path.display()
        ));
    }
    references.push(reference);
    Ok(Some(identity))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn retained_lock_identity(
    path: &Path,
    _references: &mut Vec<File>,
) -> Result<Option<Vec<u8>>, String> {
    existing_file_identity(path)
}

#[cfg(windows)]
pub(crate) fn opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    windows_opened_file_identity(file, path)
}

#[cfg(windows)]
// std has no safe API for stable Win32 volume/file IDs required by publication identity,
// so these direct FFI calls are necessary.
fn windows_opened_file_identity(file: &File, path: &Path) -> Result<Vec<u8>, String> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
        ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
    };

    let handle = file.as_raw_handle() as HANDLE;
    let mut information = FILE_ID_INFO::default();
    if unsafe {
        // SAFETY: `handle` is borrowed from the live `File`, so it remains a
        // valid non-owning handle for this synchronous call. `information` is
        // a properly aligned writable `FILE_ID_INFO` buffer and its exact size
        // is supplied for `FileIdInfo`. The BOOL result is checked before any
        // output fields are read; the call does not transfer handle ownership.
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut information).cast(),
            u32::try_from(size_of::<FILE_ID_INFO>()).expect("Win32 structure sizes fit in u32"),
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

    let mut file_system_name = [0_u16; 261];
    if unsafe {
        // SAFETY: `handle` remains borrowed from the live `File`. The
        // 261-element array is an initialized, aligned writable WCHAR buffer,
        // and its element count is passed as the buffer size. The other output
        // pointers are null with zero sizes, which this API permits. The BOOL
        // result is checked before the array is used.
        GetVolumeInformationByHandleW(
            handle,
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            file_system_name.as_mut_ptr(),
            u32::try_from(file_system_name.len()).expect("the WCHAR buffer length fits in u32"),
        )
    } == 0
    {
        return Err(format!(
            "Failed to inspect 128-bit artifact identity {} ({file_id_error}); refusing an unsafe \
             64-bit fallback because its file system could not be identified: {}",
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
            "Failed to inspect 128-bit artifact identity {} ({file_id_error}); refusing an unsafe \
             64-bit fallback on file system {}",
            path.display(),
            String::from_utf16_lossy(file_system_name)
        ));
    }

    let mut information = unsafe {
        // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a C-compatible structure of
        // integer and `FILETIME` fields, for which the all-zero bit pattern is
        // valid. It is used as a writable output buffer and is not read until
        // the API below reports success.
        mem::zeroed::<BY_HANDLE_FILE_INFORMATION>()
    };
    if unsafe {
        // SAFETY: `handle` remains valid through the borrowed `File`, and
        // `information` is an aligned, writable output structure. The BOOL
        // result is checked before its fields are consumed; this call borrows
        // rather than closes or otherwise takes ownership of the handle.
        GetFileInformationByHandle(handle, &raw mut information)
    } == 0
    {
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
#[doc(hidden)]
#[must_use]
pub fn windows_legacy_file_identity_is_sound(file_system_name: &[u16]) -> bool {
    wide_eq_ignore_ascii_case(file_system_name, b"NTFS")
}

#[cfg(windows)]
#[doc(hidden)]
#[must_use]
pub fn windows_file_id_identity(volume_serial: u64, file_id: &[u8; 16]) -> Vec<u8> {
    let mut identity = b"windows-file-id-128\0".to_vec();
    identity.extend_from_slice(&volume_serial.to_le_bytes());
    identity.extend_from_slice(file_id);
    identity
}

#[cfg(not(any(unix, windows)))]
#[doc(hidden)]
pub fn existing_file_identity(_path: &Path) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn opened_file_identity(_file: &File, path: &Path) -> Result<Vec<u8>, String> {
    Err(format!(
        "Failed to inspect opened artifact identity {}: stable file identity is supported only on Unix and Windows",
        path.display()
    ))
}

fn validate_write_artifact_path(path: &Path) -> Result<(), String> {
    if !has_normal_final_file_spelling(path) {
        return Err(format!(
            "artifact path {} must end in a normal file name, not a separator, dot or dot-dot",
            path.display()
        ));
    }
    #[cfg(windows)]
    validate_windows_artifact_path(path)?;
    match fs::symlink_metadata(path) {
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

/// Conservative case-folded identity used for collision and lock keys.
#[cfg(any(unix, test))]
#[doc(hidden)]
#[must_use]
pub fn conservative_casefold_identity_key(path: &Path) -> Vec<u8> {
    use unicode_normalization::UnicodeNormalization;

    let normalized = path
        .as_os_str()
        .to_string_lossy()
        .nfd()
        .flat_map(char::to_uppercase)
        .nfd()
        .collect::<String>();
    normalized.into_bytes()
}

#[cfg(unix)]
#[doc(hidden)]
#[must_use]
pub fn artifact_identity_key(path: &Path) -> Vec<u8> {
    conservative_casefold_identity_key(path)
}

#[cfg(windows)]
#[doc(hidden)]
#[must_use]
pub fn artifact_identity_key(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
    utf16_uppercase_fold(&encoded)
        .into_iter()
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Ordinal uppercase fold over UTF-16 code units, used for the Windows identity key.
///
/// This is deliberately not a locale mapping and not a normalization. Windows file systems compare
/// names by upcasing each code point through a frozen table, so this applies Unicode uppercase to
/// each scalar value and leaves everything else exactly as it was found. Two properties the callers
/// depend on follow from that, and both are pinned by the tests below:
///
/// - Greek capital sigma and Greek final sigma fold together, because a case-insensitive volume
///   treats them as one name and a collision between them must be refused rather than missed.
/// - `İ` stays distinct from a decomposed `i` followed by a combining dot above, because no
///   normalization runs here. The Unix key in [`conservative_casefold_identity_key`] normalizes and
///   therefore merges that pair, which is why the two platforms cannot share one key.
///
/// Unpaired surrogates are preserved verbatim rather than replaced, so two paths that differ only
/// in an unpaired surrogate keep distinct keys instead of colliding on a replacement character.
///
/// The fold is conservative in one direction only. Unicode full uppercase can expand one scalar
/// into several, so `ß` folds to `SS` where a file system's simple upcase table leaves it alone.
/// That can refuse a pair of names the volume would have accepted as distinct; it cannot miss a
/// collision, which is the direction that matters for a key guarding artifact writes.
///
/// It stays compiled on every target rather than behind `cfg(windows)` so that the tests which pin
/// those properties run in the ordinary local suite. The previous implementation asked the
/// operating system, which meant no local gate could observe its behavior at all.
#[cfg_attr(not(windows), allow(dead_code))]
fn utf16_uppercase_fold(input: &[u16]) -> Vec<u16> {
    let mut output = Vec::with_capacity(input.len());
    let mut buffer = [0_u16; 2];
    for decoded in char::decode_utf16(input.iter().copied()) {
        match decoded {
            Ok(scalar) => {
                for upper in scalar.to_uppercase() {
                    output.extend_from_slice(upper.encode_utf16(&mut buffer));
                }
            }
            Err(unpaired) => output.push(unpaired.unpaired_surrogate()),
        }
    }
    output
}

#[cfg(not(any(unix, windows)))]
#[doc(hidden)]
#[must_use]
pub fn artifact_identity_key(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(windows)]
#[doc(hidden)]
pub fn windows_lexically_normalized_absolute_path(path: &Path) -> Result<PathBuf, String> {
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
    let required = unsafe {
        // SAFETY: `input` is a live, NUL-terminated UTF-16 buffer. This
        // zero-length call supplies the documented null output pointers to
        // obtain the required capacity, so no output buffer is accessed. The
        // returned size is checked before a writable buffer is allocated.
        GetFullPathNameW(input.as_ptr(), 0, ptr::null_mut(), ptr::null_mut())
    };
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
            // SAFETY: `input` remains NUL-terminated and alive, while
            // `normalized` owns `capacity` initialized WCHAR slots and stays
            // mutable for the synchronous call. `lpFilePart` is the API's
            // optional null output. The return value is checked before the
            // buffer is truncated or converted.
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
        capacity = written;
    }
}

#[cfg(windows)]
#[doc(hidden)]
pub fn validate_windows_artifact_path(path: &Path) -> Result<(), String> {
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
                        validate_windows_artifact_component(&value_units).map_err(|reason| {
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
                    "artifact path {} uses relative component {:?} in a verbatim Windows namespace",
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
#[doc(hidden)]
pub fn validate_windows_artifact_component(component: &[u16]) -> Result<(), &'static str> {
    validate_windows_component_syntax(component)?;
    let stem = component
        .split(|unit| *unit == 0x2e)
        .next()
        .unwrap_or(component);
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

/// Resolve existing path prefixes one component at a time and retain safe lexical suffixes.
#[doc(hidden)]
pub fn artifact_identity_path(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        env::current_dir()
            .map_err(|err| format!("Failed to resolve artifact paths: {err}"))?
            .join(path)
    };
    #[cfg(windows)]
    let absolute = windows_lexically_normalized_absolute_path(&absolute)?;

    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(name) => {
                let candidate = normalized.join(name);
                match fs::canonicalize(&candidate) {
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

#[cfg(test)]
mod identity_fold_tests {
    use super::utf16_uppercase_fold;

    fn fold(text: &str) -> Vec<u16> {
        utf16_uppercase_fold(&text.encode_utf16().collect::<Vec<_>>())
    }

    #[test]
    fn greek_final_sigma_folds_onto_capital_sigma() {
        assert_eq!(fold("\u{3a3}.rs"), fold("\u{3c2}.rs"));
        assert_eq!(fold("\u{3c3}.rs"), fold("\u{3c2}.rs"));
    }

    #[test]
    fn dotted_capital_i_stays_distinct_from_a_decomposed_lowercase_i() {
        assert_ne!(fold("\u{130}.rs"), fold("i\u{307}.rs"));
    }

    #[test]
    fn ascii_and_non_basic_plane_case_pairs_fold_together() {
        assert_eq!(fold("bindings.rs"), fold("BINDINGS.RS"));
        // Deseret small letter long I and its capital, which need surrogate pairs.
        assert_eq!(fold("\u{10428}.rs"), fold("\u{10400}.rs"));
    }

    #[test]
    fn unpaired_surrogates_survive_verbatim_and_stay_distinct() {
        let leading = [0xd800, u16::from(b'.'), u16::from(b'r'), u16::from(b's')];
        let other_leading = [0xd801, u16::from(b'.'), u16::from(b'r'), u16::from(b's')];
        let trailing = [0xdc00, u16::from(b'.'), u16::from(b'r'), u16::from(b's')];
        let folded_suffix = [u16::from(b'.'), u16::from(b'R'), u16::from(b'S')];

        assert_eq!(
            utf16_uppercase_fold(&leading),
            [&[0xd800][..], &folded_suffix[..]].concat(),
            "an unpaired leading surrogate must pass through while the rest still folds"
        );
        assert_eq!(
            utf16_uppercase_fold(&trailing),
            [&[0xdc00][..], &folded_suffix[..]].concat()
        );
        assert_ne!(
            utf16_uppercase_fold(&leading),
            utf16_uppercase_fold(&other_leading)
        );
    }

    #[test]
    fn a_surrogate_pair_is_decoded_rather_than_folded_as_two_halves() {
        // U+10428 is a lowercase letter whose two code units are meaningless on their own.
        let pair = "\u{10428}".encode_utf16().collect::<Vec<_>>();
        assert_eq!(pair.len(), 2);
        assert_eq!(
            utf16_uppercase_fold(&pair),
            "\u{10400}".encode_utf16().collect::<Vec<_>>()
        );
        // Folding each half alone must not produce the same units, or the pair was never decoded.
        let halves = [
            utf16_uppercase_fold(&pair[..1]),
            utf16_uppercase_fold(&pair[1..]),
        ]
        .concat();
        assert_eq!(halves, pair);
    }

    #[test]
    fn folding_is_idempotent_and_preserves_the_empty_input() {
        assert_eq!(utf16_uppercase_fold(&[]), Vec::<u16>::new());
        let once = fold("Straße/Σ/i\u{307}.rs");
        assert_eq!(utf16_uppercase_fold(&once), once);
    }
}
